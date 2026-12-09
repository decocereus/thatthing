//! Automatic sub-groups for crowded Areas (`POST /api/spaces/{slug}/auto-group` and the
//! throttled background pass after Decisions).

use crate::state::{ApiError, ApiResult, DaemonState};
use anyhow::Result;
use axum::{
    Json,
    extract::{Path as AxPath, State},
    http::StatusCode,
};
use engram_index::{
    UngroupedVector, build_group_naming_prompt, clamp_min_cluster_size, cluster_ungrouped,
    default_similarity_floor, group_name_collides, sanitize_generated_group_name,
    suggest_local_group_name,
};
use engram_protocol::{
    AutoGroupCreated, AutoGroupRequest, AutoGroupResponse, DaemonEventKind, HarnessAuthState,
    HarnessStatus, SpaceDef,
};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Shortest gap between two background passes over the same space.
pub(crate) const AUTO_GROUP_COOLDOWN: Duration = Duration::from_secs(300);
/// Ungrouped, embedded captures a space needs before a background pass runs.
pub(crate) const AUTO_GROUP_TRIGGER_MIN: usize = 6;
/// Longest a harness may take to name one group before local naming takes over.
const NAMING_TIMEOUT: Duration = Duration::from_secs(45);

/// Which spaces are being grouped now, and when each was last grouped.
#[derive(Default)]
pub(crate) struct AutoGroupGate {
    last_run: HashMap<String, Instant>,
    in_flight: HashSet<String>,
}

/// Exclusive right to group one space. Dropping it lets the next pass in.
pub(crate) struct AutoGroupClaim {
    gate: Arc<std::sync::Mutex<AutoGroupGate>>,
    space: String,
}

impl AutoGroupClaim {
    /// Start the cooldown for this space now.
    fn mark_ran(&self) {
        lock_gate(&self.gate)
            .last_run
            .insert(self.space.clone(), Instant::now());
    }
}

impl Drop for AutoGroupClaim {
    fn drop(&mut self) {
        lock_gate(&self.gate).in_flight.remove(&self.space);
    }
}

fn lock_gate(gate: &std::sync::Mutex<AutoGroupGate>) -> std::sync::MutexGuard<'_, AutoGroupGate> {
    gate.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

impl DaemonState {
    /// Claim `space` for one grouping pass. `None` while another pass runs, or (when
    /// `respect_cooldown`) within [`AUTO_GROUP_COOLDOWN`] of the last one.
    pub(crate) fn claim_auto_group(
        &self,
        space: &str,
        respect_cooldown: bool,
    ) -> Option<AutoGroupClaim> {
        let mut gate = lock_gate(&self.auto_group_gate);
        if gate.in_flight.contains(space) {
            return None;
        }
        if respect_cooldown
            && gate
                .last_run
                .get(space)
                .is_some_and(|t| t.elapsed() < AUTO_GROUP_COOLDOWN)
        {
            return None;
        }
        gate.in_flight.insert(space.to_string());
        Some(AutoGroupClaim {
            gate: self.auto_group_gate.clone(),
            space: space.to_string(),
        })
    }

    /// Group `space` in the background when it has at least [`AUTO_GROUP_TRIGGER_MIN`] ungrouped,
    /// embedded captures. At most one pass per space at a time and one per cooldown. Never for
    /// `inbox`, and never without an embedder.
    pub(crate) fn spawn_auto_group_if_ready(&self, space: String) {
        if space == "inbox" || space.trim().is_empty() {
            return;
        }
        let Some(engine) = self.semantic() else {
            return;
        };
        let Some(claim) = self.claim_auto_group(&space, true) else {
            return;
        };
        let state = self.clone();
        tokio::spawn(async move {
            let store = state.store.clone();
            let (slug, model) = (space.clone(), engine.model_id().to_string());
            let ready = tokio::task::spawn_blocking(move || -> Result<bool> {
                Ok(
                    store.read(|idx| idx.ungrouped_embedded_count(&slug, &model))?
                        >= AUTO_GROUP_TRIGGER_MIN,
                )
            })
            .await;
            if !matches!(ready, Ok(Ok(true))) {
                return;
            }
            let Ok(cfg) = state.store.load_config() else {
                return;
            };
            let Some(def) = cfg.spaces.iter().find(|s| s.slug == space).cloned() else {
                return;
            };
            claim.mark_ran();
            // Background auto-grouping always names locally so it never spends the user's paid
            // BYOS harness subscription silently without explicit user action.
            let bg_req = AutoGroupRequest {
                harness: Some("local".into()),
                ..Default::default()
            };
            match run_auto_group(&state, &def, &bg_req).await {
                Ok(rep) if rep.captures_assigned > 0 => tracing::info!(
                    "auto-grouped {} capture(s) in {space} into {} new group(s)",
                    rep.captures_assigned,
                    rep.groups_created.len()
                ),
                Ok(_) => {}
                Err(e) => tracing::debug!("auto-grouping {space} failed: {}", e.message),
            }
            drop(claim);
        });
    }
}

/// The harness that names groups: `None` when `"local"` is explicitly requested, `requested`
/// when another harness is given, else the default harness when signed in, else the first
/// signed-in harness that can answer. `None` means local names.
async fn naming_harness(st: &DaemonState, requested: Option<&str>) -> Option<String> {
    if let Some(id) = requested {
        if id.eq_ignore_ascii_case("local") {
            return None;
        }
        return Some(id.to_string());
    }
    let statuses = st.agent_bridge.status().await;
    let ready = |h: &&HarnessStatus| {
        h.installed
            && h.supports_ask
            && h.binary_path.is_some()
            && h.auth_state == HarnessAuthState::Authenticated
    };
    let default = st.agent_bridge.config().default_harness;
    statuses
        .iter()
        .filter(ready)
        .find(|h| default.as_deref() == Some(h.id.as_str()))
        .or_else(|| statuses.iter().find(ready))
        .map(|h| h.id.clone())
}

/// Cluster `space`'s ungrouped captures, name each cluster, and (unless `dry_run`) file them.
pub(crate) async fn run_auto_group(
    st: &DaemonState,
    space: &SpaceDef,
    req: &AutoGroupRequest,
) -> Result<AutoGroupResponse, ApiError> {
    let mut response = AutoGroupResponse {
        space: space.slug.clone(),
        dry_run: req.dry_run,
        groups_created: Vec::new(),
        captures_assigned: 0,
    };
    let Some(engine) = st.semantic() else {
        return Ok(response);
    };
    let (slug, model, floor) = (
        space.slug.clone(),
        engine.model_id().to_string(),
        default_similarity_floor(engine.auto_link_floor()),
    );
    let min_size = clamp_min_cluster_size(req.min_cluster_size);
    let store = st.store.clone();
    let (clusters, mut taken) = tokio::task::spawn_blocking(
        move || -> Result<(Vec<Vec<UngroupedVector>>, Vec<String>)> {
            store.read(|idx| {
                let items = idx.ungrouped_embedded_captures(&slug, &model)?;
                let existing = idx
                    .distinct_groups_by_space()?
                    .remove(&slug)
                    .unwrap_or_default();
                Ok((cluster_ungrouped(items, floor, min_size), existing))
            })
        },
    )
    .await
    .map_err(|e| ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))??;
    if clusters.is_empty() {
        return Ok(response);
    }

    let requested = req
        .harness
        .as_deref()
        .map(str::trim)
        .filter(|h| !h.is_empty());
    let mut harness = naming_harness(st, requested).await;
    let mut named = Vec::new();
    for cluster in &clusters {
        let mut name = None;
        if let Some(id) = harness.clone() {
            let prompt = build_group_naming_prompt(&space.name, &taken, cluster);
            match tokio::time::timeout(
                NAMING_TIMEOUT,
                st.agent_bridge.generate_short_text(&prompt, Some(&id)),
            )
            .await
            {
                Ok(Ok(raw)) => name = sanitize_generated_group_name(&raw, &taken).map(|n| (n, id)),
                Ok(Err(e)) => {
                    tracing::debug!("{id} could not name a group, naming locally: {e:#}");
                    harness = None;
                }
                Err(_) => {
                    tracing::debug!("{id} took too long to name a group, naming locally");
                    harness = None;
                }
            }
        }
        let name = name.or_else(|| {
            suggest_local_group_name(cluster, &space.slug, &taken).map(|n| (n, "local".to_string()))
        });
        let Some((group, named_by)) = name else {
            continue;
        };
        taken.push(group.clone());
        named.push(AutoGroupCreated {
            group,
            capture_ids: cluster.iter().map(|c| c.id.clone()).collect(),
            named_by,
        });
    }

    if req.dry_run {
        response.groups_created = named;
        return Ok(response);
    }

    let slug = space.slug.clone();
    let store = st.store.clone();
    let assigned = tokio::task::spawn_blocking(move || -> Result<Vec<AutoGroupCreated>> {
        let mut fresh_taken = store
            .read(|idx| idx.distinct_groups_by_space())?
            .remove(&slug)
            .unwrap_or_default();
        let mut out = Vec::new();
        for mut created in named {
            // Re-check against groups created while naming was in flight.
            if group_name_collides(&created.group, &fresh_taken) {
                continue;
            }
            // Pre-check that at least `min_size` captures are still eligible before mutating any,
            // so mid-flight edits cannot leave a 1-capture orphan group.
            let eligible_count = created
                .capture_ids
                .iter()
                .filter(|id| {
                    store.read_capture(id).ok().flatten().is_some_and(|item| {
                        let fm = &item.frontmatter;
                        fm.space == slug
                            && fm.status != "archived"
                            && fm.group.as_deref().is_none_or(|g| g.trim().is_empty())
                    })
                })
                .count();
            if eligible_count < min_size {
                continue;
            }
            let mut ids = Vec::new();
            for id in &created.capture_ids {
                let mut changed = false;
                match store.update_capture(id, |item| {
                    let fm = &mut item.frontmatter;
                    if fm.space == slug
                        && fm.status != "archived"
                        && fm.group.as_deref().is_none_or(|g| g.trim().is_empty())
                    {
                        fm.group = Some(created.group.clone());
                        changed = true;
                    }
                    Ok(changed)
                }) {
                    Ok(_) => {
                        if changed {
                            ids.push(id.clone());
                        }
                    }
                    Err(e) => {
                        tracing::warn!("auto-group could not update capture {id}: {e:#}");
                    }
                }
            }
            if !ids.is_empty() {
                fresh_taken.push(created.group.clone());
                created.capture_ids = ids;
                out.push(created);
            }
        }
        Ok(out)
    })
    .await
    .map_err(|e| ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))??;

    for created in &assigned {
        for id in &created.capture_ids {
            st.emit(DaemonEventKind::CaptureUpdated, Some(id.clone()));
            st.queue_embedding(id.clone());
        }
    }
    response.captures_assigned = assigned.iter().map(|c| c.capture_ids.len()).sum();
    response.groups_created = assigned;
    Ok(response)
}

/// `POST /api/spaces/{slug}/auto-group`: cluster the space's ungrouped captures into new
/// sub-groups. 400 for `inbox` or an unknown harness, 404 for an unknown space, 409 while another
/// pass is grouping the same space.
pub(crate) async fn api_auto_group(
    State(st): State<DaemonState>,
    AxPath(slug): AxPath<String>,
    body: Option<Json<AutoGroupRequest>>,
) -> ApiResult<AutoGroupResponse> {
    let req = body.map(|Json(r)| r).unwrap_or_default();
    if slug == "inbox" {
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            "the inbox is not grouped",
        ));
    }
    if let Some(id) = req
        .harness
        .as_deref()
        .map(str::trim)
        .filter(|h| !h.is_empty())
        && !id.eq_ignore_ascii_case("local")
        && !engram_agent_bridge::HARNESSES
            .iter()
            .any(|h| h.id == id && h.supports_ask)
    {
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            "unknown harness, or one that cannot answer questions",
        ));
    }
    let cfg = st.store.load_config()?;
    let space = cfg
        .spaces
        .iter()
        .find(|s| s.slug == slug)
        .cloned()
        .ok_or_else(|| ApiError::not_found("space"))?;
    if req.dry_run {
        return Ok(Json(run_auto_group(&st, &space, &req).await?));
    }
    let claim = st.claim_auto_group(&slug, false).ok_or_else(|| {
        ApiError::new(StatusCode::CONFLICT, "this space is already being grouped")
    })?;
    claim.mark_ran();
    let result = run_auto_group(&st, &space, &req).await;
    drop(claim);
    Ok(Json(result?))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::build_app;
    use crate::tests::{send_json, test_app_with_state};
    use engram_agent_bridge::{AgentBridge, AskBackend, AskFailure, AskInvocation, BridgeOptions};
    use engram_core::{VaultPaths, init_vault, read_capture_by_id};
    use engram_index::{BrainIndex, SemanticEngine, update_capture};
    use engram_protocol::{AskEvent, CaptureRequest, HarnessProtocol};
    use tempfile::TempDir;
    use tokio::sync::mpsc;

    struct TopicEmbedder;
    const TOPICS: &[&[&str]] = &[
        &["hook", "retention"],
        &["pricing", "billing"],
        &["sourdough", "bread"],
    ];

    #[async_trait::async_trait]
    impl engram_index::Embedder for TopicEmbedder {
        fn model_id(&self) -> &str {
            "test-topics"
        }
        fn dim(&self) -> usize {
            TOPICS.len() + 1
        }
        fn semantic_floor(&self) -> f32 {
            0.35
        }
        fn semantic_margin(&self) -> f32 {
            0.12
        }
        async fn embed(&self, text: &str) -> Result<Vec<f32>> {
            let lower = text.to_lowercase();
            let mut v: Vec<f32> = TOPICS
                .iter()
                .map(|ws| ws.iter().filter(|w| lower.contains(*w)).count() as f32)
                .collect();
            v.push(0.2);
            let norm = v.iter().map(|x| x * x).sum::<f32>().sqrt();
            Ok(v.into_iter().map(|x| x / norm).collect())
        }
    }

    struct FixedNamer(&'static str);

    #[async_trait::async_trait]
    impl AskBackend for FixedNamer {
        async fn run(
            &self,
            _inv: &AskInvocation,
            tx: &mpsc::Sender<AskEvent>,
        ) -> Result<String, AskFailure> {
            let _ = tx
                .send(AskEvent::Delta {
                    text: self.0.into(),
                })
                .await;
            Ok(self.0.into())
        }
    }

    fn add(paths: &VaultPaths, space: &str, title: &str, intent: &str) -> String {
        let req = CaptureRequest {
            content: title.into(),
            title: Some(title.into()),
            intent: intent.into(),
            ..Default::default()
        };
        let item = engram_core::write_capture(paths, &req, space.into(), vec![], 0.9).unwrap();
        BrainIndex::open(&paths.index_db)
            .unwrap()
            .upsert_capture(&item)
            .unwrap();
        item.frontmatter.id
    }

    async fn embed_all(state: &DaemonState, paths: &VaultPaths, ids: &[String]) {
        let engine = state.semantic().unwrap();
        for id in ids {
            assert!(engine.embed_capture(&paths.index_db, id).await.unwrap());
        }
    }

    fn group_of(paths: &VaultPaths, id: &str) -> Option<String> {
        read_capture_by_id(paths, id)
            .unwrap()
            .unwrap()
            .frontmatter
            .group
    }

    async fn crowded_space(
        state: &DaemonState,
        paths: &VaultPaths,
    ) -> (Vec<String>, Vec<String>, String) {
        let hooks: Vec<String> = [
            "Cold open hook that lifts retention",
            "Retention hook in the first second",
            "Hook ideas for retention graphs",
            "Retention curve after a strong hook",
            "Pattern interrupt hook for retention",
        ]
        .iter()
        .map(|t| add(paths, "video-editing", t, "hook retention study"))
        .collect();
        let pricing: Vec<String> = [
            "Pricing page teardown",
            "Billing tiers for editors",
            "Pricing for retainers",
            "Billing cadence",
        ]
        .iter()
        .map(|t| add(paths, "video-editing", t, "pricing billing"))
        .collect();
        let bread = add(paths, "video-editing", "Sourdough bread starter", "");
        let all: Vec<String> = hooks
            .iter()
            .chain(&pricing)
            .chain([&bread])
            .cloned()
            .collect();
        embed_all(state, paths, &all).await;
        (hooks, pricing, bread)
    }

    #[tokio::test]
    async fn auto_group_dry_run_then_assigns_with_local_names() {
        let (_tmp, app, paths, state) = test_app_with_state();
        assert!(
            state
                .semantic
                .set(Arc::new(SemanticEngine::new(Arc::new(TopicEmbedder))))
                .is_ok()
        );
        let (hooks, pricing, bread) = crowded_space(&state, &paths).await;
        let grouped = hooks[0].clone();
        let idx = BrainIndex::open(&paths.index_db).unwrap();
        update_capture(&paths, &idx, &grouped, |item| {
            item.frontmatter.group = Some("openers".into());
            Ok(true)
        })
        .unwrap();
        state
            .semantic()
            .unwrap()
            .embed_capture(&paths.index_db, &grouped)
            .await
            .unwrap();

        let (code, dry) = send_json(
            &app,
            "POST",
            "/api/spaces/video-editing/auto-group",
            Some(serde_json::json!({"dry_run": true})),
        )
        .await;
        assert_eq!(code, StatusCode::OK, "{dry}");
        assert_eq!(dry["dry_run"], true);
        assert_eq!(dry["captures_assigned"], 0);
        let groups = dry["groups_created"].as_array().unwrap();
        assert_eq!(groups.len(), 2, "{dry}");
        assert_eq!(groups[0]["named_by"], "local");
        assert_eq!(
            groups[0]["capture_ids"].as_array().unwrap().len(),
            4,
            "{dry}"
        );
        assert!(
            !groups[0]["capture_ids"]
                .as_array()
                .unwrap()
                .iter()
                .any(|id| id == grouped.as_str())
        );
        assert!(
            groups[0]["group"].as_str().unwrap().contains("retention")
                || groups[0]["group"].as_str().unwrap().contains("hook"),
            "{dry}"
        );
        assert!(
            groups[1]["group"].as_str().unwrap().contains("pricing")
                || groups[1]["group"].as_str().unwrap().contains("billing"),
            "{dry}"
        );
        assert!(
            hooks[1..]
                .iter()
                .chain(&pricing)
                .all(|id| group_of(&paths, id).is_none()),
            "dry run writes nothing"
        );

        let (mut events, _) = state.events.subscribe_with_revision();
        let (code, done) = send_json(
            &app,
            "POST",
            "/api/spaces/video-editing/auto-group",
            Some(serde_json::json!({})),
        )
        .await;
        assert_eq!(code, StatusCode::OK, "{done}");
        assert_eq!(done["captures_assigned"], 8, "{done}");
        assert_eq!(
            done["groups_created"], dry["groups_created"],
            "the real run matches the dry run"
        );
        let hook_group = done["groups_created"][0]["group"]
            .as_str()
            .unwrap()
            .to_string();
        assert!(
            hooks[1..]
                .iter()
                .all(|id| group_of(&paths, id).as_deref() == Some(hook_group.as_str()))
        );
        assert_eq!(
            group_of(&paths, &grouped).as_deref(),
            Some("openers"),
            "existing group kept"
        );
        assert_eq!(
            group_of(&paths, &bread),
            None,
            "a lone capture stays ungrouped"
        );
        let mut updated = HashSet::new();
        while let Ok(ev) = events.try_recv() {
            if ev.kind == DaemonEventKind::CaptureUpdated {
                updated.insert(ev.id.unwrap());
            }
        }
        assert_eq!(updated.len(), 8);

        let (_, again) = send_json(
            &app,
            "POST",
            "/api/spaces/video-editing/auto-group",
            Some(serde_json::json!({})),
        )
        .await;
        assert_eq!(again["groups_created"], serde_json::json!([]));
    }

    #[tokio::test]
    async fn auto_group_names_with_the_users_harness_and_falls_back_locally() {
        let tmp = TempDir::new().unwrap();
        let cfg = init_vault(tmp.path()).unwrap();
        let paths = VaultPaths::from_root(&cfg.vault_dir);
        let bin = tmp.path().join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        let claude = bin.join("claude");
        std::fs::write(
            &claude,
            "#!/bin/sh\nif [ \"$1\" = auth ]; then echo '{\"loggedIn\": true}'; exit 0; fi\necho 2.0.0\n",
        )
        .unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&claude, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let mut opts = BridgeOptions::new(Default::default(), &paths.root);
        opts.search_dirs = Some(vec![bin]);
        let bridge = AgentBridge::new(opts).with_backend(
            HarnessProtocol::ClaudeCli,
            Arc::new(FixedNamer("Name: \"Cold Opens\"\nThese all open strong.")),
        );
        let state =
            crate::tests::test_state(paths.root.clone(), None).with_agent_bridge(Arc::new(bridge));
        assert!(
            state
                .semantic
                .set(Arc::new(SemanticEngine::new(Arc::new(TopicEmbedder))))
                .is_ok()
        );
        let app = build_app(state.clone());
        let (hooks, _pricing, _bread) = crowded_space(&state, &paths).await;

        let (code, rep) = send_json(
            &app,
            "POST",
            "/api/spaces/video-editing/auto-group",
            Some(serde_json::json!({"harness": "claude"})),
        )
        .await;
        assert_eq!(code, StatusCode::OK, "{rep}");
        let groups = rep["groups_created"].as_array().unwrap();
        assert_eq!(groups[0]["group"], "cold-opens", "{rep}");
        assert_eq!(groups[0]["named_by"], "claude");
        assert_eq!(groups[1]["named_by"], "local", "{rep}");
        assert!(
            hooks
                .iter()
                .all(|id| group_of(&paths, id).as_deref() == Some("cold-opens"))
        );

        let (code, _) = send_json(
            &app,
            "POST",
            "/api/spaces/video-editing/auto-group",
            Some(serde_json::json!({"harness": "chatgpt"})),
        )
        .await;
        assert_eq!(code, StatusCode::BAD_REQUEST);
    }

    #[tokio::test]
    async fn auto_group_rejects_inbox_unknown_spaces_and_needs_an_embedder() {
        let (_tmp, app, paths, _state) = test_app_with_state();
        let (code, _) = send_json(
            &app,
            "POST",
            "/api/spaces/inbox/auto-group",
            Some(serde_json::json!({})),
        )
        .await;
        assert_eq!(code, StatusCode::BAD_REQUEST);
        let (code, _) = send_json(
            &app,
            "POST",
            "/api/spaces/nope/auto-group",
            Some(serde_json::json!({})),
        )
        .await;
        assert_eq!(code, StatusCode::NOT_FOUND);
        for i in 0..4 {
            add(&paths, "reading", &format!("Pricing essay {i}"), "pricing");
        }
        let (code, rep) = send_json(&app, "POST", "/api/spaces/reading/auto-group", None).await;
        assert_eq!(code, StatusCode::OK, "{rep}");
        assert_eq!(
            rep,
            serde_json::json!({"space": "reading", "dry_run": false, "groups_created": [], "captures_assigned": 0})
        );
    }

    #[tokio::test]
    async fn background_auto_group_waits_for_a_crowd_and_respects_the_cooldown() {
        let (_tmp, _app, paths, state) = test_app_with_state();
        assert!(
            state
                .semantic
                .set(Arc::new(SemanticEngine::new(Arc::new(TopicEmbedder))))
                .is_ok()
        );
        let few: Vec<String> = (0..3)
            .map(|i| add(&paths, "video-editing", &format!("Hook retention {i}"), ""))
            .collect();
        embed_all(&state, &paths, &few).await;
        state.spawn_auto_group_if_ready("video-editing".into());
        crate::tests::eventually("the gate to reopen", || async {
            state.claim_auto_group("video-editing", true).map(drop)
        })
        .await;
        assert!(
            few.iter().all(|id| group_of(&paths, id).is_none()),
            "too few captures to group"
        );

        let more: Vec<String> = (3..7)
            .map(|i| add(&paths, "video-editing", &format!("Hook retention {i}"), ""))
            .collect();
        embed_all(&state, &paths, &more).await;
        state.spawn_auto_group_if_ready("inbox".into());
        state.spawn_auto_group_if_ready("video-editing".into());
        let grouped = crate::tests::eventually("background grouping", || async {
            let all: Vec<Option<String>> = few
                .iter()
                .chain(&more)
                .map(|id| group_of(&paths, id))
                .collect();
            all.iter().all(Option::is_some).then_some(all)
        })
        .await;
        assert!(grouped.iter().all(|g| g == &grouped[0]));

        let late: Vec<String> = (0..6)
            .map(|i| add(&paths, "video-editing", &format!("Pricing billing {i}"), ""))
            .collect();
        embed_all(&state, &paths, &late).await;
        crate::tests::eventually("the pass to finish", || async {
            state.claim_auto_group("video-editing", false).map(drop)
        })
        .await;
        assert!(
            state.claim_auto_group("video-editing", true).is_none(),
            "cooldown holds"
        );
        state.spawn_auto_group_if_ready("video-editing".into());
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert!(late.iter().all(|id| group_of(&paths, id).is_none()));
    }

    #[test]
    fn claims_exclude_overlapping_passes() {
        let tmp = TempDir::new().unwrap();
        let state = crate::tests::test_state(tmp.path().to_path_buf(), None);
        let first = state.claim_auto_group("reading", false).unwrap();
        assert!(
            state.claim_auto_group("reading", false).is_none(),
            "one pass per space"
        );
        assert!(
            state.claim_auto_group("building", true).is_some(),
            "other spaces are independent"
        );
        first.mark_ran();
        drop(first);
        assert!(
            state.claim_auto_group("reading", true).is_none(),
            "cooldown"
        );
        assert!(
            state.claim_auto_group("reading", false).is_some(),
            "manual runs skip the cooldown"
        );
    }
}
