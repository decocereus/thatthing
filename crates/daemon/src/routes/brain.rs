//! Brain graph, explicit links, related captures, and activity telemetry routes.

use super::{cursor_error, paginated_response, resolve_capture_on};
use crate::state::{ApiError, ApiResult, DaemonState, is_loopback_peer};
use axum::{
    Json,
    extract::{Path as AxPath, Query, State},
    http::StatusCode,
    response::Response,
};
use engram_index::{BrainGraphOptions, BrainRoot, MAX_BRAIN_POINTS, resolve_link_target};
use engram_protocol::{
    AccessReportResponse, BrainGraph, CaptureItem, CaptureLink, DaemonEventKind, LinkSource,
    LinkTargetKind, RelatedHit,
};
use serde::Deserialize;

#[derive(Deserialize)]
pub(crate) struct GraphParams {
    #[serde(default)]
    root: String,
    #[serde(default = "default_true")]
    include_captures: bool,
    #[serde(default = "default_max_points")]
    max_points: usize,
}
fn default_true() -> bool {
    true
}
fn default_max_points() -> usize {
    500
}

pub(crate) async fn api_brain_graph(
    State(st): State<DaemonState>,
    Query(p): Query<GraphParams>,
) -> ApiResult<BrainGraph> {
    let root = BrainRoot::parse(&p.root)
        .map_err(|e| ApiError::new(StatusCode::BAD_REQUEST, format!("{e:#}")))?;
    let cfg = st.store.load_config()?;
    let opts = BrainGraphOptions {
        include_captures: p.include_captures,
        max_points: p.max_points.min(MAX_BRAIN_POINTS),
    };
    let graph = st
        .store
        .read(|idx| idx.brain_graph(&cfg.spaces, &root, &opts))?
        .ok_or_else(|| ApiError::not_found(&root.key()))?;
    Ok(Json(graph))
}

#[derive(Deserialize)]
pub(crate) struct RelatedParams {
    #[serde(default = "default_related_limit")]
    limit: usize,
}
fn default_related_limit() -> usize {
    8
}

pub(crate) async fn api_related(
    State(st): State<DaemonState>,
    AxPath(id): AxPath<String>,
    Query(p): Query<RelatedParams>,
) -> ApiResult<Vec<RelatedHit>> {
    let id = resolve_capture_on(&st, &id)?;
    let engine = st.semantic();
    let related = st.store.read(|idx| {
        idx.related_captures(
            &id,
            engine.as_ref().map(|e| e.model_id()),
            engine
                .as_ref()
                .map(|e| e.embedder().semantic_floor())
                .unwrap_or(1.0),
            p.limit.clamp(1, 50),
        )
    })?;
    Ok(Json(related))
}

#[derive(Deserialize)]
pub(crate) struct AddLinkReq {
    target: String,
    target_kind: Option<LinkTargetKind>,
    reason: Option<String>,
    source: Option<LinkSource>,
    weight: Option<f32>,
}

pub(crate) async fn api_add_link(
    State(st): State<DaemonState>,
    AxPath(id): AxPath<String>,
    Json(req): Json<AddLinkReq>,
) -> ApiResult<CaptureItem> {
    let id = resolve_capture_on(&st, &id)?;
    let raw = CaptureLink {
        target: req.target,
        target_kind: req.target_kind.unwrap_or_default(),
        reason: req.reason,
        source: req.source.unwrap_or(LinkSource::User),
        weight: req.weight.unwrap_or(1.0),
    };
    let link = st
        .store
        .read(|idx| Ok(resolve_link_target(idx, &id, raw)))?
        .map_err(|e| ApiError::new(StatusCode::BAD_REQUEST, e))?;
    let (item, changed) = st
        .store
        .link_capture(&id, link)?
        .ok_or_else(|| ApiError::not_found("capture"))?;
    if changed {
        st.emit(
            DaemonEventKind::CaptureUpdated,
            Some(item.frontmatter.id.clone()),
        );
    }
    Ok(Json(item))
}

#[derive(Deserialize)]
pub(crate) struct RemoveLinkParams {
    target_kind: Option<LinkTargetKind>,
}

pub(crate) async fn api_remove_link(
    State(st): State<DaemonState>,
    AxPath((id, target)): AxPath<(String, String)>,
    Query(p): Query<RemoveLinkParams>,
) -> ApiResult<CaptureItem> {
    let id = resolve_capture_on(&st, &id)?;
    let (item, changed) = st
        .store
        .unlink_capture(&id, &target, p.target_kind)?
        .ok_or_else(|| ApiError::not_found("capture"))?;
    if changed.is_empty() {
        return Err(ApiError::not_found("link"));
    }
    for changed_id in changed {
        st.emit(DaemonEventKind::CaptureUpdated, Some(changed_id));
    }
    Ok(Json(item))
}

#[derive(Deserialize)]
pub(crate) struct ActivityQuery {
    capture_id: Option<String>,
    agent: Option<String>,
    limit: Option<usize>,
    cursor: Option<String>,
    #[serde(default)]
    paginated: bool,
}

pub(crate) async fn api_activity(
    State(st): State<DaemonState>,
    Query(q): Query<ActivityQuery>,
) -> Result<Response, ApiError> {
    let capture_id = match q
        .capture_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(raw) => Some(resolve_capture_on(&st, raw)?),
        None => None,
    };
    let limit = q.limit.unwrap_or(100).clamp(1, 1_000);
    let (rows, next_cursor) = st
        .store
        .read(|idx| {
            idx.list_activity_page(
                capture_id.as_deref(),
                q.agent.as_deref(),
                limit,
                q.cursor.as_deref(),
            )
        })
        .map_err(cursor_error)?;
    Ok(paginated_response(rows, next_cursor, q.paginated))
}

pub(crate) async fn api_record_access(
    State(st): State<DaemonState>,
    AxPath(id): AxPath<String>,
) -> ApiResult<AccessReportResponse> {
    let id = resolve_capture_on(&st, &id)?;
    let (access_count, agent_reads) = st
        .store
        .write(|idx| {
            if !idx.record_access(&id, false, None)? {
                return Ok(None);
            }
            Ok(Some(idx.activity(&id)?))
        })?
        .ok_or_else(|| ApiError::not_found("capture"))?;
    Ok(Json(AccessReportResponse {
        id,
        access_count,
        agent_reads,
    }))
}

#[derive(Deserialize, Default)]
pub(crate) struct AgentReadNotice {
    agent: Option<String>,
}

pub(crate) async fn api_notify_agent_read(
    State(st): State<DaemonState>,
    extensions: axum::http::Extensions,
    AxPath(id): AxPath<String>,
    Json(body): Json<AgentReadNotice>,
) -> Result<StatusCode, ApiError> {
    if !is_loopback_peer(&extensions) {
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "loopback peer required",
        ));
    }
    let id = resolve_capture_on(&st, &id)?;
    let agent: String = body
        .agent
        .as_deref()
        .map(|s| s.trim().chars().take(64).collect::<String>())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "mcp".to_string());
    st.events.emit_agent_read(&id, &agent);
    Ok(StatusCode::NO_CONTENT)
}
