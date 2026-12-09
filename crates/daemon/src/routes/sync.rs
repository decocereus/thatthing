//! E2EE sync trigger and device registration routes.

use crate::state::{ApiError, ApiResult, DaemonState};
use axum::{Json, extract::State, http::StatusCode};
use engram_crypto::VaultKey;
use engram_protocol::{SyncRegisterRequest, SyncRegisterResponse};
use engram_sync::SyncCycleReport;
use serde::Deserialize;

#[derive(Deserialize)]
pub(crate) struct SyncTriggerRequest {
    passphrase: Option<String>,
}

pub(crate) async fn api_sync(
    State(st): State<DaemonState>,
    Json(req): Json<SyncTriggerRequest>,
) -> ApiResult<SyncCycleReport> {
    let _sync_guard = st.sync_lock.lock().await;
    let cfg = st.store.load_config()?;
    let salt = cfg.sync.key_salt_b64.as_deref().ok_or_else(|| {
        ApiError::new(
            StatusCode::BAD_REQUEST,
            "sync is not configured (run `engram login` first)",
        )
    })?;
    let key = if let Some(pass) = req.passphrase.filter(|s| !s.is_empty()) {
        let salt = salt.to_string();
        let derived =
            tokio::task::spawn_blocking(move || VaultKey::derive_from_passphrase(&pass, &salt))
                .await
                .map_err(|e| ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
                .map_err(|e| {
                    ApiError::new(StatusCode::BAD_REQUEST, format!("invalid passphrase: {e}"))
                })?;
        *st.vault_key.lock().await = Some(derived.clone());
        derived
    } else {
        st.vault_key.lock().await.clone().ok_or_else(|| {
            ApiError::new(
                StatusCode::UNAUTHORIZED,
                "enter your vault passphrase to sync",
            )
        })?
    };
    let rep = st
        .sync_engine
        .sync_once(&cfg, &key)
        .await
        .map_err(|e| ApiError::new(StatusCode::BAD_GATEWAY, format!("{e:#}")))?;
    st.emit_synced(&rep);
    Ok(Json(rep))
}

/// `POST /api/sync/register`: connect this device to a sync server from the app, unlock the
/// vault key in memory, and run a first sync. The passphrase is never stored, logged or echoed.
/// A first sync that fails after registration succeeded still answers 200 with a `warning`.
pub(crate) async fn api_sync_register(
    State(st): State<DaemonState>,
    Json(req): Json<SyncRegisterRequest>,
) -> ApiResult<SyncRegisterResponse> {
    let server_url = engram_agent_bridge::validate_http_url(&req.server_url, "server_url")
        .map_err(|e| ApiError::new(StatusCode::BAD_REQUEST, e.to_string()))?;
    let server_url = server_url.as_str().trim_end_matches('/').to_string();
    if req.passphrase.trim().is_empty() {
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            "passphrase is required",
        ));
    }
    let vault_id = req
        .vault_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);

    let sync_guard = st.sync_lock.clone().lock_owned().await;
    let paths = st.store.paths().clone();
    let initial_cfg = st.store.load_config()?;
    let target_changed = initial_cfg.sync.enabled
        && (initial_cfg.sync.server_url.as_deref() != Some(server_url.as_str())
            || (vault_id.is_some() && initial_cfg.sync.vault_id != vault_id));

    // 1. Network registration runs outside `config_lock` so slow servers never block Settings/Spaces.
    let reg = st
        .sync_engine
        .request_registration(&initial_cfg, &server_url, vault_id, target_changed)
        .await
        .map_err(|e| ApiError::new(StatusCode::BAD_GATEWAY, format!("{e:#}")))?;

    // 2. Derive and validate the VaultKey BEFORE mutating Keychain or `engram.toml` (zero rollback needed).
    let passphrase = req.passphrase;
    let salt = reg.key_salt_b64.clone();
    let key =
        tokio::task::spawn_blocking(move || VaultKey::derive_from_passphrase(&passphrase, &salt))
            .await
            .map_err(|e| ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
            .map_err(|_| {
                ApiError::new(
                    StatusCode::BAD_REQUEST,
                    "could not derive the vault key from this passphrase",
                )
            })?;

    // 3. Run token write, `engram.toml` commit, cursor reset, and in-memory key update in one
    //    spawned task owning `sync_guard` so request cancellation cannot leave the daemon with
    //    a new config/token paired against a stale cursor or stale key.
    let st_commit = st.clone();
    let paths_commit = paths.clone();
    let server_commit = server_url.clone();
    let reg_commit = reg.clone();
    let key_commit = key.clone();
    let (cfg, _sync_guard) = tokio::spawn(async move {
        let _config = st_commit.config_lock.lock().await;
        let cfg = st_commit
            .sync_engine
            .commit_registration(&server_commit, &reg_commit)
            .await?;
        if target_changed {
            let _cross_lock = st_commit.sync_engine.acquire_sync_lock().await?;
            let _ = std::fs::remove_file(&paths_commit.sync_state_file);
        }
        *st_commit.vault_key.lock().await = Some(key_commit);
        Ok::<_, anyhow::Error>((cfg, sync_guard))
    })
    .await
    .map_err(|e| ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))??;

    let (synced, latest_rev, warning) = match st.sync_engine.sync_once(&cfg, &key).await {
        Ok(rep) => {
            st.emit_synced(&rep);
            (true, Some(rep.latest_rev), None)
        }
        Err(e) => {
            tracing::warn!("first sync after registration failed: {e:#}");
            (
                false,
                Some(reg.latest_rev),
                Some(format!(
                    "device registered, but the first sync failed: {e:#}"
                )),
            )
        }
    };
    Ok(Json(SyncRegisterResponse {
        vault_id: reg.vault_id,
        device_id: cfg.device_id,
        server_url,
        synced,
        latest_rev,
        warning,
    }))
}
