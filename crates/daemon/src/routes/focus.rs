//! Local HTTP routes for the Focus & Accountability layer (`/api/focus/*`).

use crate::focus::FocusStore;
use crate::state::{ApiCaller, ApiError, ApiResult, DaemonState};
use axum::{
    Extension, Json,
    body::Bytes,
    extract::{Path, Query, State},
    http::StatusCode,
};
use serde::Deserialize;
use thatthing_core::{
    focus_hooks_status, install_focus_hooks, load_focus_config, parse_focus_hook_harnesses,
    remove_focus_hooks, save_focus_config,
};
use thatthing_index::GenericDecisionsClient;
use thatthing_protocol::{
    DaemonEventKind, FocusConfig, FocusDiagnosticsResponse, FocusFeedbackRequest,
    FocusHookTargetStatus, FocusHooksChangeRequest, FocusLogRequest, FocusModeRequest, FocusPass,
    FocusPassRequest, FocusStatusResponse, FocusSyncRequest, FocusTurnRequest, FocusTurnResponse,
};

#[derive(Deserialize)]
pub(crate) struct DiagnosticsParams {
    limit: Option<usize>,
}

fn current_bin_and_vault(st: &DaemonState) -> Result<(String, String), ApiError> {
    let bin = std::env::current_exe()
        .map_err(|e| ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    Ok((
        bin.to_string_lossy().to_string(),
        st.store.paths().root.to_string_lossy().to_string(),
    ))
}

fn hooks_for_state(st: &DaemonState) -> Result<Vec<FocusHookTargetStatus>, ApiError> {
    let home = st.harness_home()?;
    let (bin, vault) = current_bin_and_vault(st)?;
    Ok(focus_hooks_status(&home, &bin, &vault))
}

fn active_decisions_provider(st: &DaemonState) -> String {
    st.store
        .load_config()
        .ok()
        .and_then(|c| GenericDecisionsClient::from_config(&c))
        .map(|c| c.provider_name().to_string())
        .unwrap_or_else(|| "local".to_string())
}

pub(crate) async fn api_focus_turn(
    State(st): State<DaemonState>,
    Extension(caller): Extension<ApiCaller>,
    Json(mut req): Json<FocusTurnRequest>,
) -> ApiResult<FocusTurnResponse> {
    if req
        .device_name
        .as_deref()
        .is_none_or(|s| s.trim().is_empty())
    {
        req.device_name = caller.remote_client.clone();
    }
    let (cfg, _) = load_focus_config(st.store.paths())?;
    let (resp, should_eval_async) = st.focus.record_turn(&cfg, &req)?;

    if resp.directive.is_some() || resp.decision.starts_with("shadow:") {
        st.events.emit(DaemonEventKind::FocusChanged, None);
    }

    if should_eval_async
        && let Ok(vault_cfg) = st.store.load_config()
        && let Some(client) = GenericDecisionsClient::from_config(&vault_cfg)
    {
        let focus = st.focus.clone();
        let session_id = req.session_id.clone();
        let repo = req.canonical_repo_id.clone();
        let observed = req.observed_at_ms;
        tokio::spawn(async move {
            focus
                .run_async_decision_eval(client, session_id, repo, observed)
                .await;
        });
    }

    Ok(Json(resp))
}

pub(crate) async fn api_focus_status(
    State(st): State<DaemonState>,
) -> ApiResult<FocusStatusResponse> {
    let _ = st.focus.ingest_synced_events();
    let (cfg, configured) = load_focus_config(st.store.paths())?;
    let now_ms = FocusStore::now_ms();
    let (day_key, commitments, active_passes, interventions_today) =
        st.focus.status_snapshot(&cfg, now_ms)?;
    let hooks = hooks_for_state(&st)?;
    Ok(Json(FocusStatusResponse {
        configured,
        sync_enabled: cfg.sync_enabled,
        mode: cfg.mode,
        delivery: cfg.delivery,
        day_key,
        commitments,
        active_passes,
        interventions_today,
        max_interventions_per_day: cfg.max_interventions_per_day,
        decisions_provider: active_decisions_provider(&st),
        hooks,
    }))
}

pub(crate) async fn api_focus_get_config(State(st): State<DaemonState>) -> ApiResult<FocusConfig> {
    let (cfg, _) = load_focus_config(st.store.paths())?;
    Ok(Json(cfg))
}

pub(crate) async fn api_focus_put_config(
    State(st): State<DaemonState>,
    Json(cfg): Json<FocusConfig>,
) -> ApiResult<FocusConfig> {
    save_focus_config(st.store.paths(), &cfg)?;
    st.events.emit(DaemonEventKind::FocusChanged, None);
    Ok(Json(cfg))
}

pub(crate) async fn api_focus_mode(
    State(st): State<DaemonState>,
    Json(req): Json<FocusModeRequest>,
) -> ApiResult<FocusStatusResponse> {
    let (mut cfg, _) = load_focus_config(st.store.paths())?;
    cfg.mode = req.mode;
    if let Some(delivery) = req.delivery {
        cfg.delivery = delivery;
    }
    save_focus_config(st.store.paths(), &cfg)?;
    st.events.emit(DaemonEventKind::FocusChanged, None);
    api_focus_status(State(st)).await
}

pub(crate) async fn api_focus_set_sync(
    State(st): State<DaemonState>,
    Json(req): Json<FocusSyncRequest>,
) -> ApiResult<FocusStatusResponse> {
    let (mut cfg, _) = load_focus_config(st.store.paths())?;
    let was_enabled = cfg.sync_enabled;
    cfg.sync_enabled = req.enabled;
    save_focus_config(st.store.paths(), &cfg)?;
    if req.enabled {
        if !was_enabled {
            let _ = st
                .focus
                .export_today_to_sync_log(&cfg, FocusStore::now_ms());
        }
        let _ = st.focus.ingest_synced_events();
    }
    st.events.emit(DaemonEventKind::FocusChanged, None);
    api_focus_status(State(st)).await
}

pub(crate) async fn api_focus_log(
    State(st): State<DaemonState>,
    Json(req): Json<FocusLogRequest>,
) -> ApiResult<FocusStatusResponse> {
    let (cfg, _) = load_focus_config(st.store.paths())?;
    st.focus
        .log_commitment(&cfg, &req, FocusStore::now_ms())
        .map_err(|e| ApiError::new(StatusCode::BAD_REQUEST, format!("{e:#}")))?;
    st.events.emit(DaemonEventKind::FocusChanged, None);
    api_focus_status(State(st)).await
}

pub(crate) async fn api_focus_create_pass(
    State(st): State<DaemonState>,
    Json(req): Json<FocusPassRequest>,
) -> ApiResult<FocusPass> {
    let (cfg, _) = load_focus_config(st.store.paths())?;
    let pass = st.focus.create_pass(&cfg, &req, FocusStore::now_ms())?;
    st.events.emit(DaemonEventKind::FocusChanged, None);
    Ok(Json(pass))
}

pub(crate) async fn api_focus_revoke_pass(
    State(st): State<DaemonState>,
    Path(id): Path<String>,
) -> ApiResult<serde_json::Value> {
    let (cfg, _) = load_focus_config(st.store.paths())?;
    let revoked = st.focus.revoke_pass(&cfg, &id, FocusStore::now_ms())?;
    if revoked {
        st.events.emit(DaemonEventKind::FocusChanged, None);
    }
    Ok(Json(serde_json::json!({ "revoked": revoked })))
}

pub(crate) async fn api_focus_feedback(
    State(st): State<DaemonState>,
    Json(req): Json<FocusFeedbackRequest>,
) -> ApiResult<serde_json::Value> {
    let (cfg, _) = load_focus_config(st.store.paths())?;
    let updated = st
        .focus
        .record_feedback(&cfg, &req.intervention_id, req.verdict)?;
    if updated {
        st.events.emit(DaemonEventKind::FocusChanged, None);
    }
    Ok(Json(serde_json::json!({ "updated": updated })))
}

pub(crate) async fn api_focus_diagnostics(
    State(st): State<DaemonState>,
    Query(params): Query<DiagnosticsParams>,
) -> ApiResult<FocusDiagnosticsResponse> {
    let _ = st.focus.ingest_synced_events();
    let (cfg, _) = load_focus_config(st.store.paths())?;
    let limit = params.limit.unwrap_or(40);
    Ok(Json(st.focus.diagnostics(
        &cfg,
        FocusStore::now_ms(),
        limit,
    )?))
}

pub(crate) async fn api_focus_hooks_status(
    State(st): State<DaemonState>,
) -> ApiResult<Vec<FocusHookTargetStatus>> {
    Ok(Json(hooks_for_state(&st)?))
}

fn parse_hooks_body(body: &Bytes) -> Result<Vec<thatthing_protocol::HarnessId>, ApiError> {
    let req: FocusHooksChangeRequest = if body.iter().all(u8::is_ascii_whitespace) {
        FocusHooksChangeRequest {
            harnesses: Vec::new(),
        }
    } else {
        serde_json::from_slice(body)
            .map_err(|e| ApiError::new(StatusCode::BAD_REQUEST, format!("invalid body: {e}")))?
    };
    parse_focus_hook_harnesses(&req.harnesses)
        .map_err(|e| ApiError::new(StatusCode::BAD_REQUEST, format!("{e:#}")))
}

pub(crate) async fn api_focus_hooks_install(
    State(st): State<DaemonState>,
    body: Bytes,
) -> ApiResult<Vec<FocusHookTargetStatus>> {
    let harnesses = parse_hooks_body(&body)?;
    let home = st.harness_home()?;
    let (bin, vault) = current_bin_and_vault(&st)?;
    let status = install_focus_hooks(&home, &bin, &vault, &harnesses);
    st.events.emit(DaemonEventKind::FocusChanged, None);
    Ok(Json(status))
}

pub(crate) async fn api_focus_hooks_remove(
    State(st): State<DaemonState>,
    body: Bytes,
) -> ApiResult<Vec<FocusHookTargetStatus>> {
    let harnesses = parse_hooks_body(&body)?;
    let home = st.harness_home()?;
    let (bin, vault) = current_bin_and_vault(&st)?;
    let status = remove_focus_hooks(&home, &bin, &vault, &harnesses);
    st.events.emit(DaemonEventKind::FocusChanged, None);
    Ok(Json(status))
}
