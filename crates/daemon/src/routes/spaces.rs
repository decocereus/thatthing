//! Space CRUD and loopback stdio-MCP notify routes.

use crate::state::{ApiError, ApiResult, DaemonState, emit_if_loopback};
use axum::{
    Json,
    extract::{Path as AxPath, State},
    http::StatusCode,
};
use engram_protocol::{DaemonEventKind, SpaceCount};
use serde::Deserialize;

#[derive(Deserialize)]
pub(crate) struct AddSpaceReq {
    #[serde(default)]
    slug: Option<String>,
    name: String,
    #[serde(default)]
    description: String,
}

pub(crate) async fn api_spaces(State(st): State<DaemonState>) -> ApiResult<Vec<SpaceCount>> {
    let cfg = st.store.load_config()?;
    let counts = st.store.read(|idx| idx.space_counts(&cfg.spaces))?;
    Ok(Json(counts))
}

pub(crate) async fn api_add_space(
    State(st): State<DaemonState>,
    Json(req): Json<AddSpaceReq>,
) -> ApiResult<Vec<SpaceCount>> {
    let _config = st.config_lock.lock().await;
    let store = st.store.clone();
    let counts =
        tokio::task::spawn_blocking(move || -> std::result::Result<Vec<SpaceCount>, ApiError> {
            let (_created, spaces) =
                store.create_space(&req.name, req.slug.as_deref(), &req.description)?;
            Ok(store.read(|idx| idx.space_counts(&spaces))?)
        })
        .await
        .map_err(|e| ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))??;
    st.emit(DaemonEventKind::SpacesChanged, None);
    Ok(Json(counts))
}

pub(crate) async fn api_delete_space(
    State(st): State<DaemonState>,
    AxPath(slug): AxPath<String>,
) -> ApiResult<Vec<SpaceCount>> {
    let _config = st.config_lock.lock().await;
    let store = st.store.clone();
    let (moved_ids, counts) = tokio::task::spawn_blocking(
        move || -> std::result::Result<(Vec<String>, Vec<SpaceCount>), ApiError> {
            let (moved_ids, spaces) = store.delete_space(&slug)?;
            let counts = store.read(|idx| idx.space_counts(&spaces))?;
            Ok((moved_ids, counts))
        },
    )
    .await
    .map_err(|e| ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))??;
    for id in moved_ids {
        st.queue_embedding(id);
    }
    st.emit(DaemonEventKind::SpacesChanged, None);
    Ok(Json(counts))
}

pub(crate) async fn api_notify_spaces_changed(
    State(st): State<DaemonState>,
    extensions: axum::http::Extensions,
) -> StatusCode {
    emit_if_loopback(&st, &extensions, DaemonEventKind::SpacesChanged)
}
