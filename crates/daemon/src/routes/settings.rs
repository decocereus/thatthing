//! Quick Capture's live area guess and the Settings API (`/api/config/*`).

use crate::state::{ApiError, ApiResult, DaemonState, lock_vault_config};
use axum::{Json, extract::State, http::StatusCode};
use engram_core::{extract_url_from_content, load_or_init_config, save_config};
use engram_index::{ClassifyInput, LocalClassifier, build_decision_engine, initial_capture_type};
use engram_protocol::{
    AgentBridgeConfig, AgentBridgeSettingsPatch, CaptureRequest, ClassifyPreviewRequest,
    ClassifyPreviewResponse, DecisionsConfig, DecisionsSettingsPatch, EngramConfig,
    SettingsResponse, SyncSettingsSummary, VideoModelDownloadState, VideoTranscriptionConfig,
    VideoTranscriptionSettingsPatch,
};

// ----------------------------------------------------------------------------
// POST /api/classify/preview
// ----------------------------------------------------------------------------

fn space_name(cfg: &EngramConfig, slug: &str) -> String {
    cfg.spaces
        .iter()
        .find(|s| s.slug == slug)
        .map(|s| s.name.clone())
        .unwrap_or_else(|| slug.to_string())
}

/// Cap preview input bytes so huge pastes stay fast on every keystroke.
const MAX_PREVIEW_BYTES: usize = 16 * 1024;

fn preview_slice(s: &str, max_bytes: usize) -> &str {
    if s.len() <= max_bytes {
        return s;
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

/// `POST /api/classify/preview`: where the capture being typed would land, from the offline
/// classifier and the space's existing groups. No network, and nothing is written.
pub(crate) async fn api_classify_preview(
    State(st): State<DaemonState>,
    Json(req): Json<ClassifyPreviewRequest>,
) -> ApiResult<ClassifyPreviewResponse> {
    let cfg = st.store.load_config()?;
    let content = preview_slice(&req.content, MAX_PREVIEW_BYTES);
    let intent = preview_slice(&req.intent, MAX_PREVIEW_BYTES);
    let title = req
        .title
        .as_deref()
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .map(|t| preview_slice(t, 1024).to_string());
    let url = req
        .source_url
        .as_deref()
        .map(str::trim)
        .filter(|u| !u.is_empty())
        .map(str::to_string)
        .or_else(|| extract_url_from_content(content));
    let ocr_text = req
        .ocr_text
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .map(str::to_string);
    if content.trim().is_empty()
        && intent.trim().is_empty()
        && title.is_none()
        && url.is_none()
        && ocr_text.is_none()
    {
        return Ok(Json(ClassifyPreviewResponse {
            space_name: space_name(&cfg, "inbox"),
            space: "inbox".into(),
            confidence: 0.0,
            group: None,
            tags: Vec::new(),
            reason: None,
        }));
    }

    let probe = CaptureRequest {
        content: content.to_string(),
        intent: intent.to_string(),
        source_url: url.clone(),
        capture_type: req.capture_type.clone(),
        ocr_text,
        ..Default::default()
    };
    let normalized_content = engram_index::classification_content(&probe);
    let capture_type = initial_capture_type(&probe, url.as_deref());
    let cls =
        LocalClassifier::new(cfg.decisions.confidence_threshold).classify_sync(&ClassifyInput {
            content: normalized_content.clone(),
            intent: intent.to_string(),
            title: title.clone(),
            source_url: url,
            capture_type,
            spaces: cfg.spaces.clone(),
        });

    let text = format!(
        "{intent} {} {normalized_content}",
        title.as_deref().unwrap_or("")
    );
    let group = if cls.space == "inbox" {
        None
    } else {
        let groups = st
            .store
            .read(|idx| idx.distinct_groups_by_space())?
            .remove(&cls.space)
            .unwrap_or_default();
        engram_index::match_existing_group(&groups, &text)
    };

    // Match `write_capture`: tags come from `intent` hashtags (never `#include` in pasted content),
    // while `LocalClassifier` recognizes explicit `#space` routing in either `intent` or `content`.
    let (_, intent_tags) = engram_core::split_intent_hashtags(intent);
    let (_, all_hashtags) = engram_core::split_intent_hashtags(&text);
    let explicit_space_tag = all_hashtags.iter().any(|t| t == &cls.space);
    let mut tags: Vec<String> = Vec::new();
    for tag in intent_tags.into_iter().chain(cls.tags.iter().cloned()) {
        if tag != cls.space && !tags.contains(&tag) {
            tags.push(tag);
        }
    }

    let name = space_name(&cfg, &cls.space);
    let reason = match (&group, cls.space.as_str()) {
        (Some(g), _) => Some(format!("mentions the {g} group in {name}")),
        (None, "inbox") => None,
        (None, slug) if explicit_space_tag => Some(format!("#{slug}")),
        (None, _) => Some(format!("matches {name}")),
    };
    Ok(Json(ClassifyPreviewResponse {
        space: cls.space,
        space_name: name,
        confidence: cls.confidence,
        group,
        tags,
        reason,
    }))
}

// ----------------------------------------------------------------------------
// GET /api/config/settings, PATCH /api/config/decisions, PATCH /api/config/agent-bridge
// ----------------------------------------------------------------------------

const DECISIONS_PROVIDERS: &[&str] = &[
    "",
    "auto",
    "gemini-decisions",
    "gemini",
    "jev",
    "custom",
    "local",
];
const VIDEO_ASR_PROVIDERS: &[&str] = &["", "auto", "cohere-mlx", "whisper-cli"];
const MAX_ENV_NAME_CHARS: usize = 64;
const MAX_MODEL_CHARS: usize = 200;
const MAX_MODEL_PATH_CHARS: usize = 1024;
const ASK_TIMEOUT_RANGE: std::ops::RangeInclusive<u64> = 5..=600;
const PROBE_TIMEOUT_RANGE: std::ops::RangeInclusive<u64> = 1..=30;

fn bad_request(msg: impl Into<String>) -> ApiError {
    ApiError::new(StatusCode::BAD_REQUEST, msg)
}

/// `Some(None)` / `Some(Some(""))` clear a field; `Some(Some(v))` sets the trimmed value.
fn patched_text(value: Option<Option<String>>) -> Option<Option<String>> {
    value.map(|v| v.map(|s| s.trim().to_string()).filter(|s| !s.is_empty()))
}

/// An endpoint safe to show: credentials, query and fragment removed. `None` if it is not a URL.
fn displayable_endpoint(raw: &str) -> Option<String> {
    let mut url = url::Url::parse(raw.trim()).ok()?;
    let _ = url.set_username("");
    let _ = url.set_password(None);
    url.set_query(None);
    url.set_fragment(None);
    Some(url.to_string())
}

fn valid_env_name(name: &str) -> bool {
    let mut chars = name.chars();
    name.len() <= MAX_ENV_NAME_CHARS
        && chars
            .next()
            .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

fn check_threshold(what: &str, value: f32) -> Result<f32, ApiError> {
    if value.is_finite() && (0.0..=1.0).contains(&value) {
        Ok(value)
    } else {
        Err(bad_request(format!("{what} must be a number from 0 to 1")))
    }
}

/// Apply a Decisions patch to a copy of `current`, or say what is wrong with it. Error messages
/// never repeat the submitted values, which may be pasted secrets.
fn apply_decisions_patch(
    current: &DecisionsConfig,
    patch: DecisionsSettingsPatch,
) -> Result<DecisionsConfig, ApiError> {
    let mut next = current.clone();
    if let Some(provider) = patch.provider {
        let provider = provider.trim().to_ascii_lowercase();
        if !DECISIONS_PROVIDERS.contains(&provider.as_str()) {
            return Err(bad_request(
                "unknown Decisions provider; use auto, local, gemini-decisions, jev or custom",
            ));
        }
        next.provider = if provider.is_empty() {
            "auto".into()
        } else {
            provider
        };
    }
    if let Some(endpoint) = patched_text(patch.endpoint) {
        if let Some(raw) = &endpoint {
            engram_index::validate_endpoint(raw).map_err(|e| bad_request(e.to_string()))?;
        }
        next.endpoint = endpoint;
    }
    if let Some(model) = patched_text(patch.model) {
        if let Some(m) = &model {
            if m.chars().count() > MAX_MODEL_CHARS || m.chars().any(char::is_control) {
                return Err(bad_request("model must be a short model name"));
            }
            if engram_core::secrets::looks_like_secret_value(m) {
                return Err(bad_request(
                    "model looks like an API key; put the key in an environment variable",
                ));
            }
        }
        next.model = model;
    }
    if let Some(env) = patched_text(patch.api_key_env) {
        if let Some(name) = &env
            && (!valid_env_name(name) || engram_core::secrets::looks_like_secret_value(name))
        {
            return Err(bad_request(
                "api_key_env must be the name of an environment variable (like GEMINI_API_KEY), not the key itself",
            ));
        }
        next.api_key_env = env;
    }
    if let Some(t) = patch.confidence_threshold {
        next.confidence_threshold = check_threshold("confidence_threshold", t)?;
    }
    if let Some(t) = patch.link_threshold {
        next.link_threshold = check_threshold("link_threshold", t)?;
    }
    if next.provider == "custom" && next.endpoint.is_none() {
        return Err(bad_request("the custom provider needs an endpoint"));
    }
    Ok(next)
}

/// Apply an agent-bridge patch to a copy of `current`, or say what is wrong with it.
fn apply_agent_bridge_patch(
    current: &AgentBridgeConfig,
    patch: AgentBridgeSettingsPatch,
) -> Result<AgentBridgeConfig, ApiError> {
    let mut next = current.clone();
    if let Some(harness) = patched_text(patch.default_harness) {
        if let Some(id) = &harness
            && !engram_agent_bridge::HARNESSES.iter().any(|h| h.id == id)
        {
            let known: Vec<&str> = engram_agent_bridge::HARNESSES
                .iter()
                .map(|h| h.id)
                .collect();
            return Err(bad_request(format!(
                "unknown harness; use one of {}",
                known.join(", ")
            )));
        }
        next.default_harness = harness;
    }
    if let Some(url) = patched_text(patch.t3_code_mcp_url) {
        if let Some(raw) = &url {
            engram_agent_bridge::validate_mcp_url(raw).map_err(|e| bad_request(e.to_string()))?;
        }
        next.t3_code_mcp_url = url;
    }
    if let Some(secs) = patch.ask_timeout_secs {
        if !ASK_TIMEOUT_RANGE.contains(&secs) {
            return Err(bad_request("ask_timeout_secs must be from 5 to 600"));
        }
        next.ask_timeout_secs = secs;
    }
    if let Some(secs) = patch.probe_timeout_secs {
        if !PROBE_TIMEOUT_RANGE.contains(&secs) {
            return Err(bad_request("probe_timeout_secs must be from 1 to 30"));
        }
        next.probe_timeout_secs = secs;
    }
    Ok(next)
}

/// Apply a video transcription patch to a copy of `current`, or say what is wrong with it.
fn apply_video_transcription_patch(
    current: &VideoTranscriptionConfig,
    patch: VideoTranscriptionSettingsPatch,
) -> Result<VideoTranscriptionConfig, ApiError> {
    let mut next = current.clone();
    if let Some(enabled) = patch.enabled {
        next.enabled = enabled;
    }
    if let Some(provider) = patch.provider {
        let provider = provider.trim().to_ascii_lowercase();
        if !VIDEO_ASR_PROVIDERS.contains(&provider.as_str()) {
            return Err(bad_request(
                "unknown video transcription provider; use auto, cohere-mlx, or whisper-cli",
            ));
        }
        next.provider = if provider.is_empty() {
            "auto".into()
        } else {
            provider
        };
    }
    if let Some(model_path) = patched_text(patch.model_path) {
        if let Some(p) = &model_path {
            if p.chars().count() > MAX_MODEL_PATH_CHARS || p.chars().any(char::is_control) {
                return Err(bad_request("model_path must be a valid local path"));
            }
            if engram_core::secrets::looks_like_secret_value(p) {
                return Err(bad_request(
                    "model_path must be a local file or directory path",
                ));
            }
        }
        next.model_path = model_path;
    }
    Ok(next)
}

/// Settings as the app shows them. Holds no tokens or keys.
async fn settings_response(st: &DaemonState, cfg: &EngramConfig) -> SettingsResponse {
    let token_in_keychain = match cfg.sync.vault_id.clone() {
        Some(vault) => {
            let (secrets, device) = (st.secrets.clone(), cfg.device_id.clone());
            tokio::task::spawn_blocking(move || {
                secrets.has_sync_token(&vault, &device).unwrap_or(false)
            })
            .await
            .unwrap_or(false)
        }
        None => false,
    };
    let asr_cfg = cfg.video_transcription.clone();
    let video_tools = st.video_tools.clone();
    let dl_state = st.video_download_state();
    let video_transcription_status = tokio::task::spawn_blocking(move || {
        engram_mcp::video::detect_local_asr_status(&asr_cfg, &video_tools, dl_state)
    })
    .await
    .unwrap_or_default();
    let mut decisions = cfg.decisions.clone();
    decisions.endpoint = decisions.endpoint.as_deref().and_then(displayable_endpoint);
    let mut agent_bridge = cfg.agent_bridge.clone();
    agent_bridge.t3_code_mcp_url = agent_bridge
        .t3_code_mcp_url
        .as_deref()
        .and_then(displayable_endpoint);
    SettingsResponse {
        decisions,
        active_decisions_provider: st.decisions().provider_name().to_string(),
        agent_bridge,
        sync: SyncSettingsSummary {
            enabled: cfg.sync.enabled,
            server_url: cfg
                .sync
                .server_url
                .as_deref()
                .and_then(displayable_endpoint),
            vault_id: cfg.sync.vault_id.clone(),
            token_in_keychain,
        },
        video_transcription: cfg.video_transcription.clone(),
        video_transcription_status,
    }
}

/// `GET /api/config/settings`.
pub(crate) async fn api_get_settings(State(st): State<DaemonState>) -> ApiResult<SettingsResponse> {
    let cfg = st.store.load_config()?;
    Ok(Json(settings_response(&st, &cfg).await))
}

/// `PATCH /api/config/decisions`: validate, save `engram.toml`, and switch the running Decisions
/// engine at once.
pub(crate) async fn api_patch_decisions(
    State(st): State<DaemonState>,
    Json(patch): Json<DecisionsSettingsPatch>,
) -> ApiResult<SettingsResponse> {
    let cfg = {
        let _config = st.config_lock.lock().await;
        let _file_lock = lock_vault_config(&st.vault_root).await?;
        let (paths, mut cfg) = load_or_init_config(&st.vault_root)?;
        cfg.decisions = apply_decisions_patch(&cfg.decisions, patch)?;
        save_config(&paths, &cfg)?;
        st.set_decisions(build_decision_engine(&cfg));
        cfg
    };
    Ok(Json(settings_response(&st, &cfg).await))
}

/// `PATCH /api/config/agent-bridge`: validate, save `engram.toml`, and hand the new settings to
/// the running agent bridge.
pub(crate) async fn api_patch_agent_bridge(
    State(st): State<DaemonState>,
    Json(patch): Json<AgentBridgeSettingsPatch>,
) -> ApiResult<SettingsResponse> {
    let cfg = {
        let _config = st.config_lock.lock().await;
        let _file_lock = lock_vault_config(&st.vault_root).await?;
        let (paths, mut cfg) = load_or_init_config(&st.vault_root)?;
        cfg.agent_bridge = apply_agent_bridge_patch(&cfg.agent_bridge, patch)?;
        save_config(&paths, &cfg)?;
        st.agent_bridge.set_config(cfg.agent_bridge.clone());
        cfg
    };
    Ok(Json(settings_response(&st, &cfg).await))
}

/// `PATCH /api/config/video-transcription`: toggle or configure opt-in local video speech-to-text.
/// Never downloads any model automatically.
pub(crate) async fn api_patch_video_transcription(
    State(st): State<DaemonState>,
    Json(patch): Json<VideoTranscriptionSettingsPatch>,
) -> ApiResult<SettingsResponse> {
    let cfg = {
        let _config = st.config_lock.lock().await;
        let _file_lock = lock_vault_config(&st.vault_root).await?;
        let (paths, mut cfg) = load_or_init_config(&st.vault_root)?;
        cfg.video_transcription = apply_video_transcription_patch(&cfg.video_transcription, patch)?;
        save_config(&paths, &cfg)?;
        cfg
    };
    Ok(Json(settings_response(&st, &cfg).await))
}

/// `POST /api/config/video-transcription/download`: explicitly triggered only after user
/// confirmation in Settings. Reuses Cohere Transcribe 2 if already present on disk, otherwise
/// installs `mlx-audio>=0.6.10` if needed and downloads `mlx-community/cohere-transcribe-2.0-8bit`
/// into the shared HuggingFace cache, then enables local video transcription.
pub(crate) async fn api_download_video_model(
    State(st): State<DaemonState>,
) -> ApiResult<SettingsResponse> {
    let cfg = st.store.load_config()?;

    // If Cohere runtime + model are already on disk, enable immediately without spawning a download.
    let probe_cfg = cfg.video_transcription.clone();
    let probe_tools = st.video_tools.clone();
    let probe = tokio::task::spawn_blocking(move || {
        engram_mcp::video::detect_local_asr_status(
            &probe_cfg,
            &probe_tools,
            VideoModelDownloadState::idle(),
        )
    })
    .await
    .unwrap_or_default();
    if probe.cohere_model_present && probe.cohere_runtime_ready {
        let updated = {
            let _config = st.config_lock.lock().await;
            let _file_lock = lock_vault_config(&st.vault_root).await?;
            let (paths, mut cfg) = load_or_init_config(&st.vault_root)?;
            cfg.video_transcription.enabled = true;
            save_config(&paths, &cfg)?;
            cfg
        };
        st.finish_video_download(VideoModelDownloadState {
            status: "done".into(),
            stage: Some("Reusing Cohere Transcribe 2 already on this Mac".into()),
            error: None,
        });
        return Ok(Json(settings_response(&st, &updated).await));
    }

    let cancel_rx = {
        let mut tracker = st.video_download.lock().unwrap_or_else(|p| p.into_inner());
        if tracker.state.status == "downloading" {
            None
        } else {
            let (tx, rx) = tokio::sync::watch::channel(false);
            tracker.state = VideoModelDownloadState {
                status: "downloading".into(),
                stage: Some("Preparing Cohere Transcribe 2 setup…".into()),
                error: None,
            };
            tracker.cancel_tx = Some(tx);
            Some(rx)
        }
    };
    let Some(cancel_rx) = cancel_rx else {
        return Ok(Json(settings_response(&st, &cfg).await));
    };

    let bg = st.clone();
    tokio::spawn(async move {
        let stage_state = bg.clone();
        let res = engram_mcp::video::download_cohere_model(
            &bg.video_tools,
            cancel_rx.clone(),
            move |stage| {
                stage_state.set_video_download_stage(stage);
            },
        )
        .await;
        match res {
            Ok(_) => {
                let _config = bg.config_lock.lock().await;
                if let Ok(_file_lock) = lock_vault_config(&bg.vault_root).await
                    && let Ok((paths, mut cfg)) = load_or_init_config(&bg.vault_root)
                {
                    cfg.video_transcription.enabled = true;
                    let _ = save_config(&paths, &cfg);
                }
                bg.finish_video_download(VideoModelDownloadState {
                    status: "done".into(),
                    stage: Some("Cohere Transcribe 2 is ready".into()),
                    error: None,
                });
            }
            Err(e) => {
                if *cancel_rx.borrow() {
                    bg.finish_video_download(VideoModelDownloadState::idle());
                } else {
                    bg.finish_video_download(VideoModelDownloadState {
                        status: "failed".into(),
                        stage: None,
                        error: Some(e.to_string()),
                    });
                }
            }
        }
    });

    Ok(Json(settings_response(&st, &cfg).await))
}

/// `POST /api/config/video-transcription/cancel-download`: cancel an active model download.
pub(crate) async fn api_cancel_video_model_download(
    State(st): State<DaemonState>,
) -> ApiResult<SettingsResponse> {
    st.cancel_video_download();
    let cfg = st.store.load_config()?;
    Ok(Json(settings_response(&st, &cfg).await))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::{send, send_json, test_app_with_state};
    use engram_core::VaultPaths;
    use engram_index::{BrainIndex, match_existing_group};
    use std::time::Duration;

    #[test]
    fn group_matching_prefers_the_deepest_named_group() {
        let groups: Vec<String> = ["storytelling", "storytelling/hooks", "b-roll", "ai"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        assert_eq!(
            match_existing_group(&groups, "great Hooks in this one").as_deref(),
            Some("storytelling/hooks")
        );
        assert_eq!(
            match_existing_group(&groups, "storytelling basics").as_deref(),
            Some("storytelling")
        );
        assert_eq!(
            match_existing_group(&groups, "need more b roll shots").as_deref(),
            Some("b-roll")
        );
        assert_eq!(
            match_existing_group(&groups, "hookshot"),
            None,
            "whole words only"
        );
        assert_eq!(
            match_existing_group(&groups, "ai tools"),
            None,
            "two-letter leaves are too loose"
        );
        assert_eq!(match_existing_group(&groups, ""), None);
    }

    #[tokio::test]
    async fn classify_preview_guesses_space_group_and_tags_without_writing() {
        let (_tmp, app, paths, _state) = test_app_with_state();
        let req = CaptureRequest {
            content: "Three cold open hooks".into(),
            ..Default::default()
        };
        let mut item =
            engram_core::write_capture(&paths, &req, "video-editing".into(), vec![], 0.9).unwrap();
        item.frontmatter.group = Some("storytelling/hooks".into());
        engram_core::save_capture_item(&paths, &item).unwrap();
        BrainIndex::open(&paths.index_db)
            .unwrap()
            .upsert_capture(&item)
            .unwrap();

        let db_stamp = || {
            let meta = std::fs::metadata(&paths.index_db).unwrap();
            (meta.len(), meta.modified().unwrap())
        };
        let captures_before = std::fs::read_dir(&paths.captures_dir).unwrap().count();
        let db_before = db_stamp();

        let started = std::time::Instant::now();
        let (code, guess) = send_json(
            &app,
            "POST",
            "/api/classify/preview",
            Some(serde_json::json!({
                "content": "video editing pacing tips: better hooks and cuts for retention #include",
                "intent": "editing inspo #shorts"
            })),
        )
        .await;
        assert_eq!(code, StatusCode::OK, "{guess}");
        assert_eq!(guess["space"], "video-editing");
        assert_eq!(guess["space_name"], "Video Editing");
        assert!(guess["confidence"].as_f64().unwrap() > 0.5, "{guess}");
        assert_eq!(guess["group"], "storytelling/hooks");
        assert_eq!(guess["tags"][0], "shorts");
        assert!(
            guess["tags"]
                .as_array()
                .unwrap()
                .iter()
                .any(|t| t == "inspiration"),
            "{guess}"
        );
        assert!(
            !guess["tags"]
                .as_array()
                .unwrap()
                .iter()
                .any(|t| t == "include"),
            "content hashtags should not leak into tags: {guess}"
        );
        assert!(
            guess["reason"]
                .as_str()
                .unwrap()
                .contains("storytelling/hooks")
        );
        assert!(
            started.elapsed() < Duration::from_millis(500),
            "preview took {:?}",
            started.elapsed()
        );

        let (_, guess) = send_json(
            &app,
            "POST",
            "/api/classify/preview",
            Some(serde_json::json!({"content": "random thought #agency"})),
        )
        .await;
        assert_eq!(guess["space"], "agency");
        assert_eq!(guess["confidence"], 1.0);
        assert_eq!(guess["reason"], "#agency");
        assert!(guess["tags"].as_array().unwrap().is_empty(), "{guess}");

        for body in [
            serde_json::json!({"content": ""}),
            serde_json::json!({"content": "   ", "intent": " "}),
            serde_json::json!({}),
        ] {
            let (code, guess) = send_json(&app, "POST", "/api/classify/preview", Some(body)).await;
            assert_eq!(code, StatusCode::OK);
            assert_eq!(guess["space"], "inbox");
            assert_eq!(guess["confidence"], 0.0);
            assert_eq!(guess["tags"], serde_json::json!([]));
            assert!(guess["group"].is_null() && guess["reason"].is_null());
        }

        assert_eq!(
            std::fs::read_dir(&paths.captures_dir).unwrap().count(),
            captures_before,
            "no capture written"
        );
        assert_eq!(db_stamp(), db_before, "index untouched");
        let (_, listed) = send_json(&app, "GET", "/api/captures", None).await;
        assert_eq!(listed.as_array().unwrap().len(), 1);
        let (code, _, _) = send(&app, "POST", "/api/classify/preview", None).await;
        assert!(code.is_client_error());

        let (code, saved) = send_json(
            &app,
            "POST",
            "/api/capture",
            Some(serde_json::json!({
                "content": "video editing pacing tips: better hooks and cuts for retention",
                "intent": "editing inspo #shorts",
                "skip_enrich": true
            })),
        )
        .await;
        assert_eq!(code, StatusCode::OK, "{saved}");
        assert_eq!(saved["frontmatter"]["space"], "video-editing");
        assert_eq!(saved["frontmatter"]["group"], "storytelling/hooks");

        for g in ["screenshot", "text-in-image"] {
            let req = CaptureRequest {
                content: format!("Saved {g}"),
                ..Default::default()
            };
            let mut item =
                engram_core::write_capture(&paths, &req, "video-editing".into(), vec![], 0.9)
                    .unwrap();
            item.frontmatter.group = Some(g.into());
            engram_core::save_capture_item(&paths, &item).unwrap();
            BrainIndex::open(&paths.index_db)
                .unwrap()
                .upsert_capture(&item)
                .unwrap();
        }

        let heading_ocr = format!(
            "## Text in Image\n{} video editing hooks",
            "filler ".repeat(2_400)
        );
        let cleaned_title = engram_core::clean_ocr_text(&heading_ocr)
            .and_then(|s| s.lines().next().map(str::to_string));
        let (code, ocr_guess) = send_json(
            &app,
            "POST",
            "/api/classify/preview",
            Some(serde_json::json!({
                "content": "Screenshot",
                "intent": "",
                "title": cleaned_title,
                "capture_type": "screenshot",
                "ocr_text": heading_ocr
            })),
        )
        .await;
        assert_eq!(code, StatusCode::OK, "{ocr_guess}");
        assert_eq!(ocr_guess["space"], "video-editing");
        assert_eq!(
            ocr_guess["group"], "storytelling/hooks",
            "preview shares clean_ocr_text limit & heading strip: {ocr_guess}"
        );

        let (code, ocr_saved) = send_json(
            &app,
            "POST",
            "/api/capture",
            Some(serde_json::json!({
                "content": "Screenshot",
                "intent": "",
                "title": cleaned_title,
                "capture_type": "screenshot",
                "ocr_text": heading_ocr,
                "skip_enrich": true
            })),
        )
        .await;
        assert_eq!(code, StatusCode::OK, "{ocr_saved}");
        assert_eq!(ocr_saved["frontmatter"]["space"], "video-editing");
        assert_eq!(ocr_saved["frontmatter"]["group"], "storytelling/hooks");

        let (code, img_guess) = send_json(
            &app,
            "POST",
            "/api/classify/preview",
            Some(serde_json::json!({
                "content": "Screenshot",
                "intent": "#video-editing",
                "capture_type": "screenshot"
            })),
        )
        .await;
        assert_eq!(code, StatusCode::OK, "{img_guess}");
        assert_eq!(img_guess["space"], "video-editing");
        assert_eq!(img_guess["group"], "screenshot");
        let (code, img_saved) = send_json(
            &app,
            "POST",
            "/api/capture",
            Some(serde_json::json!({
                "content": "Screenshot",
                "intent": "#video-editing",
                "capture_type": "screenshot",
                "skip_enrich": true
            })),
        )
        .await;
        assert_eq!(code, StatusCode::OK, "{img_saved}");
        assert_eq!(img_saved["frontmatter"]["space"], img_guess["space"]);
        assert_eq!(img_saved["frontmatter"]["group"], img_guess["group"]);
    }

    fn config_text(paths: &VaultPaths) -> String {
        std::fs::read_to_string(&paths.config_file).unwrap()
    }

    #[tokio::test]
    async fn settings_read_and_patch_decisions_with_hot_reload() {
        let (_tmp, app, paths, _state) = test_app_with_state();
        let (_, mut cfg) = load_or_init_config(&paths.root).unwrap();
        cfg.mcp_http_token = Some("mcp-secret-token".into());
        cfg.sync.vault_id = Some("v1".into());
        cfg.sync.auth_token = Some("eng_plaintext_token".into());
        cfg.sync.key_salt_b64 = Some("c2FsdHNhbHQ=".into());
        cfg.sync.server_url = Some("https://sync.example.com".into());
        cfg.decisions.endpoint = Some("https://user:hunter2@decide.example.com/v1?key=abc".into());
        save_config(&paths, &cfg).unwrap();

        let (code, bytes, _) = send(&app, "GET", "/api/config/settings", None).await;
        assert_eq!(code, StatusCode::OK);
        let raw = String::from_utf8(bytes).unwrap();
        for secret in [
            "mcp-secret-token",
            "eng_plaintext_token",
            "c2FsdHNhbHQ=",
            "hunter2",
            "key=abc",
            "auth_token",
            "key_salt",
        ] {
            assert!(!raw.contains(secret), "{secret} leaked: {raw}");
        }
        let settings: serde_json::Value = serde_json::from_str(&raw).unwrap();
        assert_eq!(settings["active_decisions_provider"], "local");
        assert_eq!(
            settings["decisions"]["endpoint"],
            "https://decide.example.com/v1"
        );
        assert_eq!(settings["sync"]["vault_id"], "v1");
        assert_eq!(settings["sync"]["token_in_keychain"], false);
        assert_eq!(settings["agent_bridge"]["ask_timeout_secs"], 120);

        let (code, updated) = send_json(
            &app,
            "PATCH",
            "/api/config/decisions",
            Some(serde_json::json!({
                "provider": "Custom", "endpoint": "http://127.0.0.1:9/v1/decide", "model": "my-router",
                "api_key_env": "MY_ROUTER_KEY", "confidence_threshold": 0.8, "link_threshold": 0.6
            })),
        )
        .await;
        assert_eq!(code, StatusCode::OK, "{updated}");
        assert_eq!(updated["decisions"]["provider"], "custom");
        assert_eq!(updated["decisions"]["api_key_env"], "MY_ROUTER_KEY");
        assert_eq!(updated["active_decisions_provider"], "custom", "{updated}");
        let (_, status) = send_json(&app, "GET", "/api/status", None).await;
        assert_eq!(
            status["decisions_provider"],
            updated["active_decisions_provider"]
        );
        let toml = config_text(&paths);
        assert!(
            toml.contains("provider = \"custom\"") && toml.contains("MY_ROUTER_KEY"),
            "{toml}"
        );
        assert!(
            toml.contains("mcp-secret-token"),
            "unrelated settings are kept"
        );

        let before = config_text(&paths);
        for (body, needle) in [
            (
                serde_json::json!({"provider": "openai"}),
                "unknown Decisions provider",
            ),
            (
                serde_json::json!({"endpoint": "https://user:pw@example.com/x"}),
                "credentials",
            ),
            (
                serde_json::json!({"endpoint": "https://example.com/x?key=sk-123"}),
                "query string",
            ),
            (
                serde_json::json!({"endpoint": "ftp://example.com"}),
                "http or https",
            ),
            (
                serde_json::json!({"api_key_env": "sk-live-1234567890abcdef"}),
                "name of an environment variable",
            ),
            (
                serde_json::json!({"api_key_env": "MY KEY"}),
                "name of an environment variable",
            ),
            (
                serde_json::json!({"api_key_env": "A".repeat(65)}),
                "name of an environment variable",
            ),
            (
                serde_json::json!({"model": "sk-live-1234567890abcdef"}),
                "looks like an API key",
            ),
            (
                serde_json::json!({"confidence_threshold": 1.5}),
                "from 0 to 1",
            ),
            (serde_json::json!({"link_threshold": -0.1}), "from 0 to 1"),
            (
                serde_json::json!({"endpoint": null}),
                "custom provider needs an endpoint",
            ),
            (
                serde_json::json!({"endpoint": ""}),
                "custom provider needs an endpoint",
            ),
        ] {
            let (code, bytes, _) =
                send(&app, "PATCH", "/api/config/decisions", Some(body.clone())).await;
            let raw = String::from_utf8(bytes).unwrap();
            assert_eq!(code, StatusCode::BAD_REQUEST, "{body} -> {raw}");
            assert!(raw.contains(needle), "{body} -> {raw}");
            assert!(
                !raw.contains("sk-live") && !raw.contains("pw@"),
                "errors never echo secrets: {raw}"
            );
        }
        let (code, _, _) = send(
            &app,
            "PATCH",
            "/api/config/decisions",
            Some(serde_json::json!({"api_key": "sk-x"})),
        )
        .await;
        assert!(code.is_client_error(), "unknown fields are refused");
        assert_eq!(config_text(&paths), before);

        let (code, updated) = send_json(
            &app,
            "PATCH",
            "/api/config/decisions",
            Some(serde_json::json!({
                "provider": "local", "endpoint": "", "model": null, "api_key_env": ""
            })),
        )
        .await;
        assert_eq!(code, StatusCode::OK, "{updated}");
        assert_eq!(updated["active_decisions_provider"], "local");
        assert!(
            updated["decisions"].get("endpoint").is_none()
                && updated["decisions"].get("model").is_none()
        );
        let (_, status) = send_json(&app, "GET", "/api/status", None).await;
        assert_eq!(status["decisions_provider"], "local");
        assert!(!config_text(&paths).contains("MY_ROUTER_KEY"));
    }

    #[tokio::test]
    async fn settings_patch_agent_bridge_validates_and_applies_live() {
        let (_tmp, app, paths, state) = test_app_with_state();
        let (code, updated) = send_json(
            &app,
            "PATCH",
            "/api/config/agent-bridge",
            Some(serde_json::json!({
                "default_harness": "codex", "t3_code_mcp_url": "http://127.0.0.1:3773/mcp",
                "ask_timeout_secs": 90, "probe_timeout_secs": 3
            })),
        )
        .await;
        assert_eq!(code, StatusCode::OK, "{updated}");
        assert_eq!(updated["agent_bridge"]["default_harness"], "codex");
        assert_eq!(updated["agent_bridge"]["ask_timeout_secs"], 90);
        let live = state.agent_bridge.config();
        assert_eq!(live.default_harness.as_deref(), Some("codex"));
        assert_eq!(
            live.t3_code_mcp_url.as_deref(),
            Some("http://127.0.0.1:3773/mcp")
        );
        assert_eq!(live.probe_timeout_secs, 3);
        assert!(config_text(&paths).contains("ask_timeout_secs = 90"));

        let before = config_text(&paths);
        for (body, needle) in [
            (
                serde_json::json!({"t3_code_mcp_url": "http://u:secretpw@127.0.0.1:3773/mcp"}),
                "credentials",
            ),
            (
                serde_json::json!({"t3_code_mcp_url": "not a url"}),
                "invalid MCP URL",
            ),
            (
                serde_json::json!({"default_harness": "chatgpt"}),
                "unknown harness",
            ),
            (serde_json::json!({"ask_timeout_secs": 4}), "from 5 to 600"),
            (
                serde_json::json!({"ask_timeout_secs": 601}),
                "from 5 to 600",
            ),
            (serde_json::json!({"probe_timeout_secs": 0}), "from 1 to 30"),
            (
                serde_json::json!({"probe_timeout_secs": 31}),
                "from 1 to 30",
            ),
        ] {
            let (code, bytes, _) = send(
                &app,
                "PATCH",
                "/api/config/agent-bridge",
                Some(body.clone()),
            )
            .await;
            let raw = String::from_utf8(bytes).unwrap();
            assert_eq!(code, StatusCode::BAD_REQUEST, "{body} -> {raw}");
            assert!(
                raw.contains(needle) && !raw.contains("secretpw"),
                "{body} -> {raw}"
            );
        }
        assert_eq!(config_text(&paths), before);

        let (code, cleared) = send_json(
            &app,
            "PATCH",
            "/api/config/agent-bridge",
            Some(serde_json::json!({
                "default_harness": null, "t3_code_mcp_url": ""
            })),
        )
        .await;
        assert_eq!(code, StatusCode::OK, "{cleared}");
        assert!(cleared["agent_bridge"].get("default_harness").is_none());
        assert_eq!(state.agent_bridge.config().t3_code_mcp_url, None);
        assert_eq!(
            state.agent_bridge.config().ask_timeout_secs,
            90,
            "untouched fields stay"
        );
    }

    #[tokio::test]
    async fn concurrent_settings_patches_do_not_clobber_each_other() {
        let (_tmp, app, paths, _state) = test_app_with_state();
        let mut tasks = Vec::new();
        for i in 0..8u64 {
            let app = app.clone();
            tasks.push(tokio::spawn(async move {
                if i % 2 == 0 {
                    send_json(
                        &app,
                        "PATCH",
                        "/api/config/agent-bridge",
                        Some(serde_json::json!({"ask_timeout_secs": 100 + i})),
                    )
                    .await
                    .0
                } else {
                    send_json(
                        &app,
                        "PATCH",
                        "/api/config/decisions",
                        Some(serde_json::json!({"link_threshold": 0.5})),
                    )
                    .await
                    .0
                }
            }));
        }
        for t in tasks {
            assert_eq!(t.await.unwrap(), StatusCode::OK);
        }
        let (_, cfg) = load_or_init_config(&paths.root).unwrap();
        assert_eq!(cfg.decisions.link_threshold, 0.5);
        assert!((100..108).contains(&cfg.agent_bridge.ask_timeout_secs));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn settings_video_transcription_patch_and_reuse_existing_model() {
        use std::os::unix::fs::PermissionsExt;

        let tmp = tempfile::TempDir::new().unwrap();
        let bin_dir = tempfile::TempDir::new().unwrap();
        let hf_hub = tempfile::TempDir::new().unwrap();

        let snap = hf_hub
            .path()
            .join("models--mlx-community--cohere-transcribe-2.0-8bit/snapshots/rev1");
        std::fs::create_dir_all(&snap).unwrap();
        std::fs::write(snap.join("config.json"), b"{}").unwrap();
        std::fs::write(snap.join("model.safetensors"), vec![0u8; 1024]).unwrap();

        let cli = bin_dir.path().join("mlx_audio.stt.generate");
        std::fs::write(&cli, "#!/bin/sh\nexit 0\n").unwrap();
        std::fs::set_permissions(&cli, std::fs::Permissions::from_mode(0o755)).unwrap();
        let ff = bin_dir.path().join("ffmpeg");
        std::fs::write(&ff, "#!/bin/sh\nexit 0\n").unwrap();
        std::fs::set_permissions(&ff, std::fs::Permissions::from_mode(0o755)).unwrap();

        let state = DaemonState::new(tmp.path().to_path_buf(), None).with_video_tools(
            engram_mcp::video::VideoToolConfig {
                bin_dirs: Some(vec![bin_dir.path().to_path_buf()]),
                skip_dns_check: true,
                skip_youtube_network: true,
                asr_search_roots: Some(engram_mcp::video::AsrSearchRoots {
                    hf_hub_dirs: vec![hf_hub.path().to_path_buf()],
                    hex_models_dirs: vec![],
                    whisper_model_dirs: vec![],
                }),
            },
        );
        let app = crate::build_app(state);

        // Initial GET reports detected Cohere model on disk and opt-in disabled by default.
        let (code, got) = send_json(&app, "GET", "/api/config/settings", None).await;
        assert_eq!(code, StatusCode::OK, "{got}");
        assert_eq!(got["video_transcription"]["enabled"], false);
        assert_eq!(got["video_transcription"]["provider"], "auto");
        assert_eq!(got["video_transcription_status"]["ready"], true);
        assert_eq!(
            got["video_transcription_status"]["cohere_model_present"],
            true
        );
        assert_eq!(
            got["video_transcription_status"]["active_engine"],
            "cohere-mlx"
        );

        // PATCH validates & saves provider + enabled.
        let (code, updated) = send_json(
            &app,
            "PATCH",
            "/api/config/video-transcription",
            Some(serde_json::json!({"enabled": true, "provider": "cohere-mlx"})),
        )
        .await;
        assert_eq!(code, StatusCode::OK, "{updated}");
        assert_eq!(updated["video_transcription"]["enabled"], true);
        assert_eq!(updated["video_transcription"]["provider"], "cohere-mlx");

        // Invalid provider rejected with 400.
        let (code, _, _) = send(
            &app,
            "PATCH",
            "/api/config/video-transcription",
            Some(serde_json::json!({"provider": "bogus"})),
        )
        .await;
        assert_eq!(code, StatusCode::BAD_REQUEST);

        // Calling download when model is already cached reuses immediately and enables without re-downloading.
        let (code, _) = send_json(
            &app,
            "PATCH",
            "/api/config/video-transcription",
            Some(serde_json::json!({"enabled": false})),
        )
        .await;
        assert_eq!(code, StatusCode::OK);

        let (code, dl) = send_json(
            &app,
            "POST",
            "/api/config/video-transcription/download",
            None,
        )
        .await;
        assert_eq!(code, StatusCode::OK, "{dl}");
        assert_eq!(dl["video_transcription"]["enabled"], true);
        assert_eq!(
            dl["video_transcription_status"]["download"]["status"],
            "done"
        );
    }
}
