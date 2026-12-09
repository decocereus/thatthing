pub(crate) mod ask;
pub(crate) mod brain;
pub(crate) mod captures;
pub(crate) mod harnesses;
pub(crate) mod profile;
pub(crate) mod settings;
pub(crate) mod spaces;
pub(crate) mod sync;

use crate::state::{ApiError, DaemonState};
use axum::{
    Json,
    http::{HeaderValue, StatusCode},
    response::{IntoResponse, Response},
};
use engram_index::CaptureFilter;
use engram_protocol::PaginatedResponse;
use serde::{Deserialize, Serialize};

/// Resolve an ID or unique prefix through the pooled reader on `st.store`.
pub(crate) fn resolve_capture_on(st: &DaemonState, id: &str) -> Result<String, ApiError> {
    st.store
        .resolve_id(id)?
        .ok_or_else(|| ApiError::not_found("capture"))
}

#[derive(Deserialize)]
pub(crate) struct SearchParams {
    #[serde(default)]
    pub(crate) q: String,
    pub(crate) space: Option<String>,
    #[serde(rename = "type")]
    pub(crate) capture_type: Option<String>,
    #[serde(default)]
    pub(crate) pinned: bool,
    #[serde(default)]
    pub(crate) include_archived: bool,
    /// `pinned` lists pinned captures first; anything else is newest-first.
    pub(crate) sort: Option<String>,
    #[serde(default = "default_limit")]
    pub(crate) limit: usize,
    /// Group path; also matches every group nested under it.
    pub(crate) group: Option<String>,
    pub(crate) media_category: Option<String>,
    /// Opaque keyset pagination cursor from a previous `X-Next-Cursor` header or `next_cursor` field.
    pub(crate) cursor: Option<String>,
    /// When `true`, wrap the response in `{ "items": [...], "next_cursor": ... }` instead of a bare array.
    #[serde(default)]
    pub(crate) paginated: bool,
}

fn default_limit() -> usize {
    50
}

impl SearchParams {
    pub(crate) fn filter(&self) -> CaptureFilter {
        CaptureFilter {
            space: self.space.clone().filter(|s| !s.is_empty() && s != "all"),
            capture_type: self
                .capture_type
                .clone()
                .filter(|s| !s.is_empty() && s != "all"),
            pinned_only: self.pinned,
            include_archived: self.include_archived,
            limit: self.limit,
            pinned_first: self.sort.as_deref() == Some("pinned"),
            group_prefix: self.group.clone().filter(|s| !s.is_empty()),
            media_category: self
                .media_category
                .clone()
                .filter(|s| !s.is_empty() && s != "all"),
        }
    }
}

/// Format a cursor-paginated response: attaches `X-Next-Cursor` when more rows exist, returning
/// `{ items, next_cursor }` when `paginated=true` or a backward-compatible JSON array otherwise.
pub(crate) fn paginated_response<T: Serialize>(
    items: Vec<T>,
    next_cursor: Option<String>,
    paginated: bool,
) -> Response {
    let mut resp = if paginated {
        Json(PaginatedResponse {
            items,
            next_cursor: next_cursor.clone(),
        })
        .into_response()
    } else {
        Json(items).into_response()
    };
    if let Some(cur) = next_cursor
        && let Ok(val) = HeaderValue::from_str(&cur)
    {
        resp.headers_mut().insert("X-Next-Cursor", val);
    }
    resp
}

pub(crate) fn cursor_error(e: anyhow::Error) -> ApiError {
    let msg = format!("{e:#}");
    if msg.contains("cursor") {
        ApiError::with_code(StatusCode::BAD_REQUEST, "invalid_cursor", msg)
    } else {
        ApiError::from(e)
    }
}
