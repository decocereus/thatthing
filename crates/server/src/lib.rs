pub mod blobs;
pub mod store;

use axum::{
    body::Bytes,
    extract::{Path as AxumPath, Query, State},
    http::{HeaderMap, StatusCode},
    response::{
        sse::{Event, KeepAlive, Sse},
        IntoResponse,
    },
    routing::{get, post, put},
    Json, Router,
};
use blobs::{BlobBackend, R2Config};
use engram_protocol::{
    BlobUrlResponse, PushCommitRequest, PushCommitResponse, RegisterDeviceRequest,
    UploadUrlRequest,
};
use futures_util::stream::Stream;
use serde::Deserialize;
use std::convert::Infallible;
use std::path::PathBuf;
use std::sync::Arc;
use store::{AuthContext, MetadataStore, PostgresMetadataStore, SqliteMetadataStore};
use tokio::sync::broadcast;
use tokio_stream::{wrappers::BroadcastStream, StreamExt};
use tower_http::cors::CorsLayer;

#[derive(Clone)]
pub struct AppState {
    pub store: Arc<dyn MetadataStore>,
    pub blobs: BlobBackend,
    pub public_base_url: String,
    pub events_tx: broadcast::Sender<(String, i64)>,
}

pub fn build_router(state: AppState) -> Router {
    Router::new()
        .route("/health", get(health))
        .route("/v1/devices/register", post(register_device))
        .route("/v1/sync/upload-url", post(upload_url))
        .route("/v1/sync/download-url", get(download_url))
        .route("/v1/sync/commit", post(commit))
        .route("/v1/sync/changes", get(changes))
        .route("/v1/sync/events", get(events))
        .route("/v1/blobs/{vault_id}/{blob_key}", put(put_local_blob).get(get_local_blob))
        .layer(CorsLayer::permissive())
        .with_state(state)
}

pub async fn build_state_from_env(data_dir: PathBuf, public_base_url: String) -> anyhow::Result<AppState> {
    let store: Arc<dyn MetadataStore> = match std::env::var("DATABASE_URL") {
        Ok(url) if !url.trim().is_empty() => {
            tracing::info!("Connecting Engram sync server to Postgres/Neon DATABASE_URL");
            Arc::new(PostgresMetadataStore::connect(&url).await?)
        }
        _ => {
            let db_path = data_dir.join("server.sqlite");
            tracing::info!("Using local SQLite metadata store at {}", db_path.display());
            Arc::new(SqliteMetadataStore::open(db_path)?)
        }
    };

    let blobs = match R2Config::from_env() {
        Some(r2) => {
            tracing::info!("Using Cloudflare R2 bucket `{}` for encrypted blobs", r2.bucket);
            BlobBackend::R2(r2)
        }
        None => {
            let blob_dir = data_dir.join("blobs");
            tracing::info!("Using local encrypted blob directory at {}", blob_dir.display());
            BlobBackend::local(blob_dir)?
        }
    };

    let (events_tx, _) = broadcast::channel(256);
    Ok(AppState {
        store,
        blobs,
        public_base_url: public_base_url.trim_end_matches('/').to_string(),
        events_tx,
    })
}

async fn health() -> impl IntoResponse {
    Json(serde_json::json!({ "status": "ok", "service": "engram-server" }))
}

async fn extract_auth(state: &AppState, headers: &HeaderMap) -> Result<AuthContext, StatusCode> {
    let raw = headers
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        .ok_or(StatusCode::UNAUTHORIZED)?;
    let token = raw
        .strip_prefix("Bearer ")
        .or_else(|| raw.strip_prefix("bearer "))
        .ok_or(StatusCode::UNAUTHORIZED)?;
    state
        .store
        .authenticate(token)
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?
        .ok_or(StatusCode::UNAUTHORIZED)
}

async fn register_device(
    State(state): State<AppState>,
    Json(req): Json<RegisterDeviceRequest>,
) -> Result<impl IntoResponse, StatusCode> {
    let resp = state
        .store
        .register_device(req)
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    Ok(Json(resp))
}

async fn upload_url(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<UploadUrlRequest>,
) -> Result<impl IntoResponse, StatusCode> {
    let auth = extract_auth(&state, &headers).await?;
    let url = match &state.blobs {
        BlobBackend::R2(r2) => {
            let object_key = format!("vaults/{}/{}", auth.vault_id, req.blob_key);
            r2.presign_url("PUT", &object_key, 900)
                .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?
        }
        BlobBackend::Local { .. } => {
            format!(
                "{}/v1/blobs/{}/{}",
                state.public_base_url, auth.vault_id, req.blob_key
            )
        }
    };
    Ok(Json(BlobUrlResponse {
        url,
        method: "PUT".into(),
    }))
}

#[derive(Deserialize)]
struct DownloadQuery {
    blob_key: String,
}

async fn download_url(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<DownloadQuery>,
) -> Result<impl IntoResponse, StatusCode> {
    let auth = extract_auth(&state, &headers).await?;
    let url = match &state.blobs {
        BlobBackend::R2(r2) => {
            let object_key = format!("vaults/{}/{}", auth.vault_id, q.blob_key);
            r2.presign_url("GET", &object_key, 900)
                .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?
        }
        BlobBackend::Local { .. } => {
            format!(
                "{}/v1/blobs/{}/{}",
                state.public_base_url, auth.vault_id, q.blob_key
            )
        }
    };
    Ok(Json(BlobUrlResponse {
        url,
        method: "GET".into(),
    }))
}

async fn commit(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<PushCommitRequest>,
) -> Result<impl IntoResponse, StatusCode> {
    let auth = extract_auth(&state, &headers).await?;
    let resp = state
        .store
        .commit_entry(&auth.vault_id, req)
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    if let PushCommitResponse::Committed { ref entry } = resp {
        let _ = state.events_tx.send((auth.vault_id, entry.rev));
    }
    Ok(Json(resp))
}

#[derive(Deserialize)]
struct ChangesQuery {
    #[serde(default)]
    since_rev: i64,
}

async fn changes(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<ChangesQuery>,
) -> Result<impl IntoResponse, StatusCode> {
    let auth = extract_auth(&state, &headers).await?;
    let resp = state
        .store
        .pull_changes(&auth.vault_id, q.since_rev)
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    Ok(Json(resp))
}

async fn events(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Sse<impl Stream<Item = Result<Event, Infallible>>>, StatusCode> {
    let auth = extract_auth(&state, &headers).await?;
    let rx = state.events_tx.subscribe();
    let vault_id = auth.vault_id;
    let stream = BroadcastStream::new(rx).filter_map(move |msg| match msg {
        Ok((vid, rev)) if vid == vault_id => Some(Ok(
            Event::default()
                .event("rev")
                .data(serde_json::json!({ "rev": rev }).to_string()),
        )),
        _ => None,
    });
    Ok(Sse::new(stream).keep_alive(KeepAlive::default()))
}

async fn put_local_blob(
    State(state): State<AppState>,
    headers: HeaderMap,
    AxumPath((vault_id, blob_key)): AxumPath<(String, String)>,
    body: Bytes,
) -> Result<StatusCode, StatusCode> {
    let auth = extract_auth(&state, &headers).await?;
    if auth.vault_id != vault_id {
        return Err(StatusCode::FORBIDDEN);
    }
    let path = state
        .blobs
        .local_blob_path(&vault_id, &blob_key)
        .map_err(|_| StatusCode::BAD_REQUEST)?;
    std::fs::write(&path, &body).map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    Ok(StatusCode::OK)
}

async fn get_local_blob(
    State(state): State<AppState>,
    headers: HeaderMap,
    AxumPath((vault_id, blob_key)): AxumPath<(String, String)>,
) -> Result<Bytes, StatusCode> {
    let auth = extract_auth(&state, &headers).await?;
    if auth.vault_id != vault_id {
        return Err(StatusCode::FORBIDDEN);
    }
    let path = state
        .blobs
        .local_blob_path(&vault_id, &blob_key)
        .map_err(|_| StatusCode::BAD_REQUEST)?;
    let data = std::fs::read(&path).map_err(|_| StatusCode::NOT_FOUND)?;
    Ok(Bytes::from(data))
}
