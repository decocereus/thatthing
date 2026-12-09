pub mod blobs;
pub mod store;

use axum::{
    Json, Router,
    body::Bytes,
    extract::{DefaultBodyLimit, Path as AxumPath, Query, State},
    http::{HeaderMap, StatusCode},
    response::IntoResponse,
    routing::{get, post, put},
};
use blobs::{BlobBackend, R2Config, validate_blob_key, validate_vault_id};
use engram_protocol::{
    BlobUrlResponse, PushCommitRequest, RegisterDeviceRequest, UploadUrlRequest,
};
use serde::Deserialize;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use store::{AuthContext, MetadataStore, PostgresMetadataStore, SqliteMetadataStore};

/// Maximum encrypted blob size accepted on `PUT /v1/blobs/{vault_id}/{blob_key}`
/// (40 MiB attachment cap + AEAD framing headroom).
const MAX_BLOB_UPLOAD_BYTES: usize = 64 * 1024 * 1024;

#[derive(Clone)]
pub struct AppState {
    pub store: Arc<dyn MetadataStore>,
    pub blobs: BlobBackend,
    pub public_base_url: String,
}

pub fn build_router(state: AppState) -> Router {
    let blob_routes = Router::new()
        .route(
            "/v1/blobs/{vault_id}/{blob_key}",
            put(put_local_blob).get(get_local_blob),
        )
        .layer(DefaultBodyLimit::max(MAX_BLOB_UPLOAD_BYTES));

    Router::new()
        .route("/health", get(health))
        .route("/v1/devices/register", post(register_device))
        .route("/v1/sync/upload-url", post(upload_url))
        .route("/v1/sync/download-url", get(download_url))
        .route("/v1/sync/commit", post(commit))
        .route("/v1/sync/changes", get(changes))
        .merge(blob_routes)
        .with_state(state)
}

pub async fn build_state_from_env(
    data_dir: PathBuf,
    public_base_url: String,
) -> anyhow::Result<AppState> {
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
            tracing::info!(
                "Using Cloudflare R2 bucket `{}` for encrypted blobs",
                r2.bucket
            );
            BlobBackend::R2(r2)
        }
        None => {
            let blob_dir = data_dir.join("blobs");
            tracing::info!(
                "Using local encrypted blob directory at {}",
                blob_dir.display()
            );
            BlobBackend::local(blob_dir)?
        }
    };

    Ok(AppState {
        store,
        blobs,
        public_base_url: public_base_url.trim_end_matches('/').to_string(),
    })
}

fn internal_err(ctx: &str, err: impl std::fmt::Display) -> StatusCode {
    tracing::error!("{ctx}: {err}");
    StatusCode::INTERNAL_SERVER_ERROR
}

fn is_valid_rel_path(rel: &str) -> bool {
    if rel.is_empty() || rel.len() > 512 || rel.contains('\\') || rel.contains('\0') {
        return false;
    }
    let mut saw_normal = false;
    for comp in Path::new(rel).components() {
        match comp {
            Component::Normal(_) => saw_normal = true,
            _ => return false,
        }
    }
    saw_normal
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
        .map_err(|e| internal_err("authenticate failed", e))?
        .ok_or(StatusCode::UNAUTHORIZED)
}

async fn register_device(
    State(state): State<AppState>,
    Json(req): Json<RegisterDeviceRequest>,
) -> Result<impl IntoResponse, StatusCode> {
    validate_vault_id(&req.vault_id).map_err(|_| StatusCode::BAD_REQUEST)?;
    if req.device_id.trim().is_empty() || req.key_salt_b64.trim().is_empty() {
        return Err(StatusCode::BAD_REQUEST);
    }
    let resp = state
        .store
        .register_device(req)
        .await
        .map_err(|e| internal_err("register_device failed", e))?;
    Ok(Json(resp))
}

async fn upload_url(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<UploadUrlRequest>,
) -> Result<impl IntoResponse, StatusCode> {
    let auth = extract_auth(&state, &headers).await?;
    validate_vault_id(&auth.vault_id).map_err(|_| StatusCode::BAD_REQUEST)?;
    validate_blob_key(&req.blob_key).map_err(|_| StatusCode::BAD_REQUEST)?;
    let url = match &state.blobs {
        BlobBackend::R2(r2) => {
            let object_key = format!("vaults/{}/{}", auth.vault_id, req.blob_key);
            r2.presign_url("PUT", &object_key, 900)
                .map_err(|e| internal_err("R2 presign PUT failed", e))?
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
    validate_vault_id(&auth.vault_id).map_err(|_| StatusCode::BAD_REQUEST)?;
    validate_blob_key(&q.blob_key).map_err(|_| StatusCode::BAD_REQUEST)?;
    let url = match &state.blobs {
        BlobBackend::R2(r2) => {
            let object_key = format!("vaults/{}/{}", auth.vault_id, q.blob_key);
            r2.presign_url("GET", &object_key, 900)
                .map_err(|e| internal_err("R2 presign GET failed", e))?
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
    Json(mut req): Json<PushCommitRequest>,
) -> Result<impl IntoResponse, StatusCode> {
    let auth = extract_auth(&state, &headers).await?;
    if !is_valid_rel_path(&req.rel_path) {
        return Err(StatusCode::BAD_REQUEST);
    }
    if !req.deleted {
        validate_blob_key(&req.blob_key).map_err(|_| StatusCode::BAD_REQUEST)?;
    }
    // Bind device_id to the authenticated bearer token rather than trusting the client payload.
    req.device_id = auth.device_id;
    let resp = state
        .store
        .commit_entry(&auth.vault_id, req)
        .await
        .map_err(|e| internal_err("commit_entry failed", e))?;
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
        .map_err(|e| internal_err("pull_changes failed", e))?;
    Ok(Json(resp))
}

async fn put_local_blob(
    State(state): State<AppState>,
    headers: HeaderMap,
    AxumPath((vault_id, blob_key)): AxumPath<(String, String)>,
    body: Bytes,
) -> Result<StatusCode, StatusCode> {
    let auth = extract_auth(&state, &headers).await?;
    validate_vault_id(&vault_id).map_err(|_| StatusCode::BAD_REQUEST)?;
    validate_blob_key(&blob_key).map_err(|_| StatusCode::BAD_REQUEST)?;
    if auth.vault_id != vault_id {
        return Err(StatusCode::FORBIDDEN);
    }
    let blobs = state.blobs.clone();
    tokio::task::spawn_blocking(move || blobs.write_local_blob(&vault_id, &blob_key, &body))
        .await
        .map_err(|e| internal_err("blob write task panicked", e))?
        .map_err(|e| internal_err("blob write failed", e))?;
    Ok(StatusCode::OK)
}

async fn get_local_blob(
    State(state): State<AppState>,
    headers: HeaderMap,
    AxumPath((vault_id, blob_key)): AxumPath<(String, String)>,
) -> Result<Bytes, StatusCode> {
    let auth = extract_auth(&state, &headers).await?;
    validate_vault_id(&vault_id).map_err(|_| StatusCode::BAD_REQUEST)?;
    validate_blob_key(&blob_key).map_err(|_| StatusCode::BAD_REQUEST)?;
    if auth.vault_id != vault_id {
        return Err(StatusCode::FORBIDDEN);
    }
    let blobs = state.blobs.clone();
    let data = tokio::task::spawn_blocking(move || blobs.read_local_blob(&vault_id, &blob_key))
        .await
        .map_err(|e| internal_err("blob read task panicked", e))?
        .map_err(|_| StatusCode::NOT_FOUND)?;
    Ok(Bytes::from(data))
}

#[cfg(test)]
mod tests {
    use super::*;
    use engram_protocol::{PushCommitResponse, RegisterDeviceResponse};
    use tempfile::TempDir;

    async fn spawn_server() -> (TempDir, String, reqwest::Client) {
        let dir = TempDir::new().unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let state = build_state_from_env(dir.path().to_path_buf(), base.clone())
            .await
            .unwrap();
        let app = build_router(state);
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        (dir, base, reqwest::Client::new())
    }

    async fn register(
        http: &reqwest::Client,
        base: &str,
        vault_id: &str,
        device_id: &str,
    ) -> (reqwest::StatusCode, Option<RegisterDeviceResponse>) {
        let resp = http
            .post(format!("{base}/v1/devices/register"))
            .json(&RegisterDeviceRequest {
                device_id: device_id.into(),
                device_name: "test".into(),
                vault_id: vault_id.into(),
                key_salt_b64: "c2FsdA==".into(),
            })
            .send()
            .await
            .unwrap();
        let status = resp.status();
        let parsed = if status.is_success() {
            Some(resp.json().await.unwrap())
        } else {
            None
        };
        (status, parsed)
    }

    #[tokio::test]
    async fn rejects_path_traversal_and_enforces_vault_isolation() {
        let (_dir, base, http) = spawn_server().await;

        // `vault_id = ".."` must be rejected at registration (blocks `server.sqlite` escape).
        assert_eq!(
            register(&http, &base, "..", "dev1").await.0,
            StatusCode::BAD_REQUEST
        );
        assert_eq!(
            register(&http, &base, "vault.dots", "dev1").await.0,
            StatusCode::BAD_REQUEST
        );

        let (st, reg_a) = register(&http, &base, "vault-a", "dev-a").await;
        assert_eq!(st, StatusCode::OK);
        let reg_a = reg_a.unwrap();
        let (_, reg_b) = register(&http, &base, "vault-b", "dev-b").await;
        let reg_b = reg_b.unwrap();

        // Traversal in blob_key or vault_id path is rejected both at the backend and over HTTP.
        let blobs = BlobBackend::local(_dir.path().join("blobs")).unwrap();
        assert!(blobs.local_blob_path("..", "server.sqlite").is_err());
        assert!(
            blobs
                .local_blob_path("vault-a", "../server.sqlite")
                .is_err()
        );
        for path in [
            "/v1/blobs/vault.bad/server.sqlite",
            "/v1/blobs/vault-a/..secret",
            "/v1/blobs/vault-a/.hidden",
        ] {
            let resp = http
                .get(format!("{base}{path}"))
                .bearer_auth(&reg_a.auth_token)
                .send()
                .await
                .unwrap();
            assert_eq!(resp.status(), StatusCode::BAD_REQUEST, "{path}");
        }

        // Cross-vault blob access returns 403; missing auth returns 401.
        let unauth = http
            .get(format!("{base}/v1/blobs/vault-a/abc.enc"))
            .send()
            .await
            .unwrap();
        assert_eq!(unauth.status(), StatusCode::UNAUTHORIZED);

        let cross = http
            .put(format!("{base}/v1/blobs/vault-a/abc.enc"))
            .bearer_auth(&reg_b.auth_token)
            .body("data")
            .send()
            .await
            .unwrap();
        assert_eq!(cross.status(), StatusCode::FORBIDDEN);
    }

    #[tokio::test]
    async fn supports_large_blobs_and_binds_device_id_on_commit() {
        let (_dir, base, http) = spawn_server().await;
        let (_, reg) = register(&http, &base, "vault-big", "real-dev").await;
        let tok = reg.unwrap().auth_token;

        // >2 MiB blob succeeds (previously blocked by Axum's 2 MiB default limit).
        let big = vec![0xABu8; 3 * 1024 * 1024];
        let put = http
            .put(format!("{base}/v1/blobs/vault-big/bigblob.enc"))
            .bearer_auth(&tok)
            .body(big.clone())
            .send()
            .await
            .unwrap();
        assert_eq!(put.status(), StatusCode::OK);

        let get = http
            .get(format!("{base}/v1/blobs/vault-big/bigblob.enc"))
            .bearer_auth(&tok)
            .send()
            .await
            .unwrap();
        assert_eq!(get.status(), StatusCode::OK);
        assert_eq!(get.bytes().await.unwrap().len(), big.len());

        // Commit overrides spoofed device_id with the token's authenticated device_id.
        let parsed: PushCommitResponse = http
            .post(format!("{base}/v1/sync/commit"))
            .bearer_auth(&tok)
            .json(&PushCommitRequest {
                rel_path: "captures/01A.md".into(),
                base_rev: 0,
                blob_key: "bigblob.enc".into(),
                ciphertext_hash: "c".into(),
                plaintext_hash: "p".into(),
                size_bytes: big.len() as u64,
                deleted: false,
                device_id: "spoofed-dev".into(),
            })
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        match parsed {
            PushCommitResponse::Committed { entry } => assert_eq!(entry.device_id, "real-dev"),
            other => panic!("expected Committed, got {other:?}"),
        }

        // Traversal rel_path in commit is rejected with 400.
        let bad = http
            .post(format!("{base}/v1/sync/commit"))
            .bearer_auth(&tok)
            .json(&PushCommitRequest {
                rel_path: "../escape.md".into(),
                base_rev: 0,
                blob_key: "bigblob.enc".into(),
                ciphertext_hash: "c".into(),
                plaintext_hash: "p".into(),
                size_bytes: 1,
                deleted: false,
                device_id: "real-dev".into(),
            })
            .send()
            .await
            .unwrap();
        assert_eq!(bad.status(), StatusCode::BAD_REQUEST);
    }

    #[test]
    fn r2_sigv4_presign_is_deterministic() {
        let cfg = R2Config {
            endpoint: "https://acct.r2.cloudflarestorage.com".into(),
            bucket: "engram-blobs".into(),
            access_key_id: "AKIAEXAMPLE".into(),
            secret_access_key: "secret-key".into(),
            region: "auto".into(),
        };
        let ts = chrono::DateTime::parse_from_rfc3339("2026-01-02T03:04:05Z")
            .unwrap()
            .with_timezone(&chrono::Utc);
        let u1 = cfg
            .presign_url_at("PUT", "vaults/v1/abc.enc", 900, ts)
            .unwrap();
        let u2 = cfg
            .presign_url_at("PUT", "vaults/v1/abc.enc", 900, ts)
            .unwrap();
        assert_eq!(u1, u2);
        assert!(
            u1.starts_with("https://acct.r2.cloudflarestorage.com/engram-blobs/vaults/v1/abc.enc?")
        );
        assert!(u1.contains("X-Amz-Date=20260102T030405Z"));
        assert!(u1.contains("X-Amz-Signature="));
    }
}
