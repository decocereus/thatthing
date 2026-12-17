//! First-run setup: drafting a profile from local sources, turning the profile's projects into
//! spaces with a plan note, and importing bookmarks and notes.

use super::APP_EDITOR;
use crate::import;
use crate::state::{ApiError, ApiResult, DaemonState};
use axum::{
    Json,
    extract::{Path as AxPath, State},
    http::StatusCode,
};
use std::time::Duration;
use thatthing_core::{
    SourceText, assemble_profile_draft, build_profile_draft_prompt, discover_profile_sources,
    load_profile, parse_agent_profile_draft, project_suggestions_from_profile,
    read_profile_sources, render_profile_draft, slugify,
};
use thatthing_index::{SaveItem, SaveStatus, Saver, SpaceError};
use thatthing_protocol::{
    ApplyImportGroupsRequest, ApplyImportGroupsResponse, CaptureRequest, CaptureType,
    CreateProjectsRequest, CreateProjectsResponse, CreatedProject, DaemonEventKind,
    HarnessAuthState, HarnessId, ImportJob, ImportRequest, ImportSourcesResponse,
    ProfileDraftRequest, ProfileDraftResponse, ProfileDraftSection, ProfileSourcesResponse,
    ProjectSuggestionsResponse,
};

const DRAFT_TIMEOUT: Duration = Duration::from_secs(60);
const LOCAL_DRAFTER: &str = "local";
const LOCAL_DRAFTER_NAME: &str = "That Thing (on this Mac)";

fn join_error(e: tokio::task::JoinError) -> ApiError {
    ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, e.to_string())
}

pub(crate) async fn api_profile_sources(
    State(st): State<DaemonState>,
) -> ApiResult<ProfileSourcesResponse> {
    let home = st.harness_home()?;
    let paths = st.store.paths().clone();
    let sources = tokio::task::spawn_blocking(move || discover_profile_sources(&home, &paths))
        .await
        .map_err(join_error)?;
    Ok(Json(ProfileSourcesResponse { sources }))
}

/// The agent to draft with: the one asked for, else the default signed-in agent, else any
/// signed-in agent. `None` means draft locally. Same choice as auto-group naming.
async fn drafting_agent(st: &DaemonState, requested: Option<&str>) -> Option<(String, String)> {
    if let Some(id) = requested {
        if id.eq_ignore_ascii_case(LOCAL_DRAFTER) {
            return None;
        }
        return Some((
            id.to_string(),
            HarnessId::parse(id).display_name().to_string(),
        ));
    }
    let statuses = st.agent_bridge.status().await;
    let ready = |h: &&thatthing_protocol::HarnessStatus| {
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
        .map(|h| (h.id.clone(), h.name.clone()))
}

async fn draft_with_agent(
    st: &DaemonState,
    id: &str,
    name: &str,
    sources: &[SourceText],
) -> Result<Vec<ProfileDraftSection>, String> {
    let prompt = build_profile_draft_prompt(sources);
    let labels: Vec<String> = sources.iter().map(|s| s.label.clone()).collect();
    match tokio::time::timeout(
        DRAFT_TIMEOUT,
        st.agent_bridge.generate_short_text(&prompt, Some(id)),
    )
    .await
    {
        Err(_) => Err(format!(
            "{name} did not answer within {} seconds",
            DRAFT_TIMEOUT.as_secs()
        )),
        Ok(Err(e)) => Err(format!("{name} could not draft the profile: {e:#}")),
        Ok(Ok(raw)) => parse_agent_profile_draft(&raw, &labels)
            .ok_or_else(|| format!("{name} did not return a usable draft")),
    }
}

/// Drafts a profile from the chosen sources. Never writes the profile.
pub(crate) async fn api_profile_draft(
    State(st): State<DaemonState>,
    Json(req): Json<ProfileDraftRequest>,
) -> ApiResult<ProfileDraftResponse> {
    let home = st.harness_home()?;
    let paths = st.store.paths().clone();
    let ids = req.sources.clone();
    let sources = tokio::task::spawn_blocking(move || read_profile_sources(&home, &paths, &ids))
        .await
        .map_err(join_error)?;
    let requested = req
        .harness
        .as_deref()
        .map(str::trim)
        .filter(|h| !h.is_empty());

    let mut fallback_reason = None;
    if !sources.is_empty()
        && let Some((id, name)) = drafting_agent(&st, requested).await
    {
        match draft_with_agent(&st, &id, &name, &sources).await {
            Ok(sections) => {
                return Ok(Json(ProfileDraftResponse {
                    content: render_profile_draft(&sections),
                    drafted_by: id,
                    drafted_by_name: name,
                    sections,
                    fallback_reason: None,
                }));
            }
            Err(reason) => {
                tracing::info!("drafting the profile locally: {reason}");
                fallback_reason = Some(reason);
            }
        }
    }
    let sections = assemble_profile_draft(&sources);
    Ok(Json(ProfileDraftResponse {
        content: render_profile_draft(&sections),
        drafted_by: LOCAL_DRAFTER.to_string(),
        drafted_by_name: LOCAL_DRAFTER_NAME.to_string(),
        sections,
        fallback_reason,
    }))
}

pub(crate) async fn api_project_suggestions(
    State(st): State<DaemonState>,
) -> ApiResult<ProjectSuggestionsResponse> {
    let paths = st.store.paths().clone();
    let content = tokio::task::spawn_blocking(move || load_profile(&paths))
        .await
        .map_err(join_error)?
        .map(|snap| snap.content)
        .unwrap_or_default();
    Ok(Json(ProjectSuggestionsResponse {
        projects: project_suggestions_from_profile(&content),
    }))
}

fn plan_body(goal: &str) -> String {
    if goal.is_empty() {
        "## Next steps\n- ".to_string()
    } else {
        format!("Goal: {goal}\n\n## Next steps\n- ")
    }
}

/// `GET /api/projects`: the projects already set up, meaning spaces with a
/// `project/<slug>/plan` note, so a step reopened later still knows them.
pub(crate) async fn api_list_projects(
    State(st): State<DaemonState>,
) -> ApiResult<CreateProjectsResponse> {
    let cfg = st.store.load_config()?;
    let created = st.store.read(|idx| {
        let mut out = Vec::new();
        for space in &cfg.spaces {
            let plan_key = format!("project/{}/plan", space.slug);
            if let Some(id) = idx.id_for_key(&plan_key)? {
                out.push(CreatedProject {
                    name: space.name.clone(),
                    slug: space.slug.clone(),
                    space: space.slug.clone(),
                    plan_key,
                    plan_capture_id: id,
                    space_created: false,
                });
            }
        }
        Ok(out)
    })?;
    Ok(Json(CreateProjectsResponse { created }))
}

/// Creates a space for each project (when missing) and its plan note under the key
/// `project/<slug>/plan`. Running it again finds both instead of adding copies.
pub(crate) async fn api_create_projects(
    State(st): State<DaemonState>,
    Json(req): Json<CreateProjectsRequest>,
) -> ApiResult<CreateProjectsResponse> {
    let mut projects = Vec::new();
    for p in &req.projects {
        let name = p.name.trim();
        if name.is_empty() {
            continue;
        }
        let slug = slugify(name);
        if slug.is_empty() {
            return Err(ApiError::new(
                StatusCode::BAD_REQUEST,
                format!("Project name `{name}` needs letters or digits"),
            ));
        }
        projects.push((name.to_string(), p.goal.trim().to_string(), slug));
    }

    let _config = st.config_lock.lock().await;
    let mut created = Vec::new();
    let mut spaces_changed = false;
    for (name, goal, slug) in projects {
        let exists = st
            .store
            .load_config()?
            .spaces
            .iter()
            .any(|s| s.slug == slug);
        let space_created = if exists {
            false
        } else {
            let store = st.store.clone();
            let (n, g) = (name.clone(), goal.clone());
            match tokio::task::spawn_blocking(move || store.create_space(&n, None, &g))
                .await
                .map_err(join_error)?
            {
                Ok(_) => true,
                Err(SpaceError::Conflict(_)) => false,
                Err(e) => return Err(e.into()),
            }
        };
        spaces_changed |= space_created;

        let plan_key = format!("project/{slug}/plan");
        let note = CaptureRequest {
            content: plan_body(&goal),
            intent: if goal.is_empty() {
                format!("Plan for {name}")
            } else {
                goal.clone()
            },
            title: Some(format!("{name} plan")),
            space: Some(slug.clone()),
            capture_type: Some(CaptureType::Note),
            skip_enrich: true,
            key: Some(plan_key.clone()),
            ..Default::default()
        };
        let cfg = st.store.load_config()?;
        let allows = |_: &str| true;
        let saver = Saver {
            editor: APP_EDITOR,
            allows: &allows,
        };
        let out = st
            .store
            .save_batch(
                &cfg,
                vec![SaveItem {
                    req: note,
                    ..Default::default()
                }],
                Vec::new(),
                saver,
            )
            .await?;
        let saved =
            out.items.into_iter().next().ok_or_else(|| {
                ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, "plan not saved")
            })?;
        let id = saved.item.frontmatter.id.clone();
        match saved.status {
            SaveStatus::Created => {
                st.emit(DaemonEventKind::CaptureCreated, Some(id.clone()));
                st.queue_embedding(id.clone());
            }
            SaveStatus::Updated => {
                st.emit(DaemonEventKind::CaptureUpdated, Some(id.clone()));
                st.queue_embedding(id.clone());
            }
            _ => {}
        }
        created.push(CreatedProject {
            name,
            space: slug.clone(),
            slug,
            plan_key,
            plan_capture_id: id,
            space_created,
        });
    }
    if spaces_changed {
        st.emit(DaemonEventKind::SpacesChanged, None);
    }
    Ok(Json(CreateProjectsResponse { created }))
}

pub(crate) async fn api_import_sources(
    State(st): State<DaemonState>,
) -> ApiResult<ImportSourcesResponse> {
    let home = st.harness_home()?;
    let sources = tokio::task::spawn_blocking(move || import::import_sources(&home))
        .await
        .map_err(join_error)?;
    Ok(Json(ImportSourcesResponse {
        sources,
        max_batch: import::MAX_IMPORT_BATCH,
    }))
}

pub(crate) async fn api_start_import(
    State(st): State<DaemonState>,
    Json(req): Json<ImportRequest>,
) -> ApiResult<ImportJob> {
    import::validate_request(&req.sources, req.folder.as_deref())
        .map_err(|m| ApiError::new(StatusCode::BAD_REQUEST, m))?;
    let home = st.harness_home()?;
    Ok(Json(import::start_import(
        &st,
        home,
        req.sources,
        req.folder,
        import::MAX_IMPORT_BATCH,
    )))
}

pub(crate) async fn api_import_job(
    State(st): State<DaemonState>,
    AxPath(id): AxPath<String>,
) -> ApiResult<ImportJob> {
    import::job(&st, &id)
        .map(Json)
        .ok_or_else(|| ApiError::not_found("import"))
}

pub(crate) async fn api_apply_import_groups(
    State(st): State<DaemonState>,
    Json(req): Json<ApplyImportGroupsRequest>,
) -> ApiResult<ApplyImportGroupsResponse> {
    let updated = tokio::task::spawn_blocking({
        let st = st.clone();
        move || import::apply_groups(&st, &req.groups)
    })
    .await
    .map_err(join_error)??;
    Ok(Json(ApplyImportGroupsResponse { updated }))
}

#[cfg(test)]
mod tests {
    use crate::build_app;
    use crate::tests::{send_json, test_state};
    use axum::http::StatusCode;
    use tempfile::TempDir;
    use thatthing_core::{VaultPaths, init_vault};

    #[tokio::test]
    async fn profile_routes_list_sources_and_draft_locally_without_writing() {
        let tmp = TempDir::new().unwrap();
        let cfg = init_vault(tmp.path()).unwrap();
        let paths = VaultPaths::from_root(&cfg.vault_dir);
        let state = test_state(paths.root.clone(), None);
        let home = paths.root.join(".test-home");
        std::fs::create_dir_all(home.join(".claude")).unwrap();
        std::fs::write(
            home.join(".claude/CLAUDE.md"),
            "- I'm a backend engineer based in Pune.\n- Always answer with code first.\n\
<!-- thatthing:rules:start -->\n- Before answering questions about me, call brain_profile_get.\n<!-- thatthing:rules:end -->\n",
        )
        .unwrap();
        let app = build_app(state);

        let (code, body) = send_json(&app, "GET", "/api/v1/profile/sources", None).await;
        assert_eq!(code, StatusCode::OK, "{body}");
        let claude = body["sources"]
            .as_array()
            .unwrap()
            .iter()
            .find(|s| s["id"] == "claude-md")
            .unwrap()
            .clone();
        assert_eq!(claude["detail"], "2 lines");
        assert_eq!(claude["available"], true);

        let (code, draft) = send_json(
            &app,
            "POST",
            "/api/profile/draft",
            Some(serde_json::json!({"sources": ["claude-md"], "harness": "local"})),
        )
        .await;
        assert_eq!(code, StatusCode::OK, "{draft}");
        assert_eq!(draft["drafted_by"], "local");
        assert_eq!(draft["drafted_by_name"], "That Thing (on this Mac)");
        assert!(draft.get("fallback_reason").is_none());
        assert_eq!(draft["sections"].as_array().unwrap().len(), 5);
        assert_eq!(
            draft["sections"][0]["lines"][0],
            serde_json::json!({"text": "I'm a backend engineer based in Pune.", "source": "CLAUDE.md"})
        );
        let content = draft["content"].as_str().unwrap();
        assert!(content.starts_with("# About Me\n\n- I'm a backend engineer"));
        assert!(content.contains("## Communication\n- Always answer with code first."));
        assert!(!content.contains("brain_profile_get"));
        assert!(
            !paths.profile_file.exists(),
            "drafting never writes the profile"
        );

        let (code, draft) = send_json(
            &app,
            "POST",
            "/api/profile/draft",
            Some(serde_json::json!({"sources": ["claude-md"], "harness": "claude"})),
        )
        .await;
        assert_eq!(code, StatusCode::OK, "{draft}");
        assert_eq!(draft["drafted_by"], "local");
        assert!(
            draft["fallback_reason"]
                .as_str()
                .unwrap()
                .contains("Claude")
        );
    }

    #[tokio::test]
    async fn projects_come_from_the_profile_and_are_created_once() {
        let tmp = TempDir::new().unwrap();
        let cfg = init_vault(tmp.path()).unwrap();
        let paths = VaultPaths::from_root(&cfg.vault_dir);
        let state = test_state(paths.root.clone(), None);
        std::fs::write(
            &paths.profile_file,
            "# About Me\n\n## Focus & Projects\n- Tidepool: ship the iOS beta\n- Ledger - budgeting for freelancers\n",
        )
        .unwrap();
        let app = build_app(state.clone());

        let (code, body) = send_json(&app, "GET", "/api/projects/suggestions", None).await;
        assert_eq!(code, StatusCode::OK, "{body}");
        assert_eq!(
            body["projects"],
            serde_json::json!([
                {"name": "Tidepool", "goal": "ship the iOS beta", "source": "Profile"},
                {"name": "Ledger", "goal": "budgeting for freelancers", "source": "Profile"}
            ])
        );

        let req = serde_json::json!({"projects": [
            {"name": "Tidepool", "goal": "ship the iOS beta"},
            {"name": "Reading"},
            {"name": "  "}
        ]});
        let (code, first) = send_json(&app, "POST", "/api/v1/projects", Some(req.clone())).await;
        assert_eq!(code, StatusCode::OK, "{first}");
        let created = first["created"].as_array().unwrap();
        assert_eq!(created.len(), 2);
        assert_eq!(created[0]["slug"], "tidepool");
        assert_eq!(created[0]["plan_key"], "project/tidepool/plan");
        assert_eq!(created[0]["space_created"], true);
        assert_eq!(created[1]["slug"], "reading");
        assert_eq!(
            created[1]["space_created"], false,
            "reading is a default space"
        );

        let cfg = state.store.load_config().unwrap();
        let space = cfg.spaces.iter().find(|s| s.slug == "tidepool").unwrap();
        assert_eq!(space.description, "ship the iOS beta");
        let plan_id = created[0]["plan_capture_id"].as_str().unwrap();
        let plan = state.store.read_capture(plan_id).unwrap().unwrap();
        assert_eq!(plan.frontmatter.title, "Tidepool plan");
        assert_eq!(plan.frontmatter.intent, "ship the iOS beta");
        assert_eq!(plan.frontmatter.space, "tidepool");
        assert_eq!(
            plan.frontmatter.key.as_deref(),
            Some("project/tidepool/plan")
        );
        assert!(
            plan.body
                .starts_with("Goal: ship the iOS beta\n\n## Next steps")
        );
        let reading = state
            .store
            .read_capture(created[1]["plan_capture_id"].as_str().unwrap())
            .unwrap()
            .unwrap();
        assert_eq!(reading.frontmatter.intent, "Plan for Reading");

        let count_before = state.store.read(|idx| idx.count()).unwrap();
        let (code, second) = send_json(&app, "POST", "/api/projects", Some(req)).await;
        assert_eq!(code, StatusCode::OK, "{second}");
        assert_eq!(second["created"][0]["plan_capture_id"], plan_id);
        assert_eq!(second["created"][0]["space_created"], false);
        assert_eq!(state.store.read(|idx| idx.count()).unwrap(), count_before);
        let spaces = state.store.load_config().unwrap().spaces;
        assert_eq!(spaces.iter().filter(|s| s.slug == "tidepool").count(), 1);

        let (code, listed) = send_json(&app, "GET", "/api/projects", None).await;
        assert_eq!(code, StatusCode::OK, "{listed}");
        let slugs: Vec<&str> = listed["created"]
            .as_array()
            .unwrap()
            .iter()
            .map(|p| p["slug"].as_str().unwrap())
            .collect();
        assert_eq!(
            slugs,
            ["reading", "tidepool"],
            "config order, plan notes only"
        );
        assert!(
            listed["created"]
                .as_array()
                .unwrap()
                .iter()
                .any(|p| p["plan_capture_id"] == plan_id)
        );

        let (code, _) = send_json(
            &app,
            "POST",
            "/api/projects",
            Some(serde_json::json!({"projects": [{"name": "???"}]})),
        )
        .await;
        assert_eq!(code, StatusCode::BAD_REQUEST);
    }
}
