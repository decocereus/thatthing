use crate::state::{ApiCaller, ApiError, ApiResult, DaemonState, emit_if_loopback};
use axum::{
    Extension, Json,
    extract::{Path as AxPath, State},
    http::StatusCode,
};
use serde::Deserialize;
use thatthing_protocol::{DaemonEventKind, SpaceCount};

#[derive(Deserialize)]
pub(crate) struct AddSpaceReq {
    #[serde(default)]
    slug: Option<String>,
    name: String,
    #[serde(default)]
    description: String,
}

pub(crate) async fn api_spaces(
    State(st): State<DaemonState>,
    Extension(caller): Extension<ApiCaller>,
) -> ApiResult<Vec<SpaceCount>> {
    caller.require_read()?;
    let cfg = st.store.load_config()?;
    let mut counts = st.store.read(|idx| idx.space_counts(&cfg.spaces))?;
    if caller.is_scoped() {
        counts.retain(|sc| caller.allows_space(&sc.slug));
    }
    Ok(Json(counts))
}

pub(crate) async fn api_add_space(
    State(st): State<DaemonState>,
    Extension(caller): Extension<ApiCaller>,
    Json(req): Json<AddSpaceReq>,
) -> ApiResult<Vec<SpaceCount>> {
    caller.require_write()?;
    if caller.space_scope().is_some_and(|s| !s.is_all()) {
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "creating spaces requires unrestricted space access",
        ));
    }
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
    Extension(caller): Extension<ApiCaller>,
    AxPath(slug): AxPath<String>,
) -> ApiResult<Vec<SpaceCount>> {
    caller.require_delete()?;
    if caller.space_scope().is_some_and(|s| !s.is_all()) {
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "deleting spaces requires unrestricted space access",
        ));
    }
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
