pub mod auto_group;
pub(crate) mod focus;
pub(crate) mod import;
pub mod mcp_http;
pub mod routes;
pub mod state;
pub mod watcher;

#[cfg(test)]
mod agent_setup_tests;
#[cfg(test)]
pub(crate) mod tests;

use anyhow::{Context, Result};
use axum::{
    Json, Router,
    extract::DefaultBodyLimit,
    middleware,
    routing::{delete, get, patch, post},
};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use thatthing_core::{
    FileLock, VaultPaths, list_captures, load_or_init_config, register_mcp, register_mcp_all,
};
use thatthing_crypto::VaultKey;
use thatthing_index::{BrainIndex, VaultStore};
use thatthing_protocol::{DaemonStatus, HarnessId, McpRegistration, ThatThingConfig};
use thatthing_sync::SyncEngine;

pub use mcp_http::effective_mcp_token;
pub use state::{ApiError, ApiResult, DaemonState, EventBus, VaultStoreIndexSink};

const DAEMON_URL_FILE: &str = "daemon.url";

pub struct DaemonUrlFile {
    path: PathBuf,
    value: String,
}

impl DaemonUrlFile {
    pub fn write(paths: &VaultPaths, url: &str) -> Option<Self> {
        let _ = std::fs::create_dir_all(&paths.local_state_dir);
        let path = paths.local_state_dir.join(DAEMON_URL_FILE);
        std::fs::write(&path, url).ok()?;
        Some(Self {
            path,
            value: url.to_string(),
        })
    }
}

impl Drop for DaemonUrlFile {
    fn drop(&mut self) {
        if std::fs::read_to_string(&self.path)
            .ok()
            .map(|s| s.trim().to_string())
            .as_deref()
            == Some(self.value.as_str())
        {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

pub fn resolve_stdio_daemon_url(vault_root: &Path) -> Option<String> {
    let raw = std::env::var("THATTHING_DAEMON_URL")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .or_else(|| {
            let file = VaultPaths::from_root(vault_root)
                .local_state_dir
                .join(DAEMON_URL_FILE);
            std::fs::read_to_string(file)
                .ok()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
        })?;
    let parsed = url::Url::parse(&raw).ok()?;
    if parsed.scheme() != "http" || !parsed.username().is_empty() || parsed.password().is_some() {
        return None;
    }
    let is_loopback = matches!(
        parsed.host_str(),
        Some("127.0.0.1" | "localhost" | "[::1]" | "::1")
    );
    if !is_loopback {
        return None;
    }
    Some(raw.trim_end_matches('/').to_string())
}

pub fn build_status(cfg: &ThatThingConfig, idx: &BrainIndex, sync: &SyncEngine) -> DaemonStatus {
    DaemonStatus {
        version: env!("CARGO_PKG_VERSION").into(),
        vault_dir: cfg.vault_dir.clone(),
        device_id: cfg.device_id.clone(),
        device_name: cfg.device_name.clone(),
        capture_count: idx.count().unwrap_or(0),
        revisited_count: idx.revisited_count().unwrap_or(0),
        space_counts: idx.space_counts(&cfg.spaces).unwrap_or_default(),
        sync: sync.status_summary(cfg),
        pinned_count: idx.pinned_count().unwrap_or(0),
        type_counts: idx.type_counts().unwrap_or_default(),
        embedding_model: None,
        embedded_count: None,
        decisions_provider: None,
    }
}

pub fn connect_harnesses(
    home: &Path,
    harness: &str,
    bin: &str,
    vault_dir: &str,
) -> Vec<McpRegistration> {
    if harness.trim().eq_ignore_ascii_case("all") {
        return register_mcp_all(home, bin, vault_dir);
    }
    let h = HarnessId::parse(harness);
    let res = register_mcp(home, &h, bin, vault_dir);
    vec![McpRegistration {
        display_name: h.display_name().to_string(),
        harness: h,
        file: res.as_ref().ok().map(|p| p.to_string_lossy().to_string()),
        error: res.err().map(|e| format!("{e:#}")),
    }]
}

fn local_api_routes() -> Router<DaemonState> {
    Router::new()
        .route(
            "/health",
            get(|| async { Json(serde_json::json!({"ok": true})) }),
        )
        .route("/context", get(routes::context::api_context))
        .route("/status", get(routes::harnesses::api_status))
        .route("/events", get(routes::harnesses::api_events))
        .route("/scan", get(routes::harnesses::api_scan))
        .route(
            "/spaces",
            get(routes::spaces::api_spaces).post(routes::spaces::api_add_space),
        )
        .route(
            "/spaces/notify",
            post(routes::spaces::api_notify_spaces_changed),
        )
        .route("/spaces/{slug}", delete(routes::spaces::api_delete_space))
        .route(
            "/spaces/{slug}/auto-group",
            post(auto_group::api_auto_group),
        )
        .route(
            "/profile",
            get(routes::profile::api_get_profile).put(routes::profile::api_put_profile),
        )
        .route(
            "/profile/notify",
            post(routes::profile::api_notify_profile_changed),
        )
        .route(
            "/classify/preview",
            post(routes::settings::api_classify_preview),
        )
        .route("/config/settings", get(routes::settings::api_get_settings))
        .route(
            "/config/decisions",
            patch(routes::settings::api_patch_decisions),
        )
        .route(
            "/config/agent-bridge",
            patch(routes::settings::api_patch_agent_bridge),
        )
        .route(
            "/config/video-transcription",
            patch(routes::settings::api_patch_video_transcription),
        )
        .route(
            "/config/video-transcription/download",
            post(routes::settings::api_download_video_model),
        )
        .route(
            "/config/video-transcription/cancel-download",
            post(routes::settings::api_cancel_video_model_download),
        )
        .route("/captures", get(routes::captures::api_captures))
        .route(
            "/captures/{id}",
            get(routes::captures::api_get_capture)
                .patch(routes::captures::api_patch_capture)
                .delete(routes::captures::api_delete_capture),
        )
        .route(
            "/captures/{id}/enrich",
            post(routes::captures::api_enrich_capture),
        )
        .route(
            "/captures/{id}/analyze",
            post(routes::captures::api_analyze_capture),
        )
        .route("/captures/{id}/related", get(routes::brain::api_related))
        .route("/captures/{id}/links", post(routes::brain::api_add_link))
        .route(
            "/captures/{id}/links/{target}",
            delete(routes::brain::api_remove_link),
        )
        .route(
            "/captures/{id}/access",
            post(routes::brain::api_record_access),
        )
        .route(
            "/captures/{id}/agent-read",
            post(routes::brain::api_notify_agent_read),
        )
        .route("/brain/graph", get(routes::brain::api_brain_graph))
        .route("/search", get(routes::captures::api_search))
        // Base64 attachments (up to the 40 MB cap) need more than axum's 2 MiB default.
        .route(
            "/capture",
            post(routes::captures::api_capture)
                .layer(DefaultBodyLimit::max(state::CAPTURE_BODY_LIMIT)),
        )
        .route("/recall/source", post(routes::captures::api_saved_source))
        .route("/preview", post(routes::captures::api_preview))
        .route(
            "/attachments/{filename}",
            get(routes::captures::api_attachment),
        )
        .route("/sync", post(routes::sync::api_sync))
        .route("/sync/register", post(routes::sync::api_sync_register))
        .route("/harnesses/status", get(routes::ask::api_harness_status))
        .route("/harnesses/recheck", post(routes::ask::api_harness_recheck))
        .route(
            "/harnesses/register-mcp",
            post(routes::harnesses::api_register_mcp),
        )
        .route(
            "/harnesses/unregister-mcp",
            post(routes::harnesses::api_unregister_mcp),
        )
        .route("/ask", post(routes::ask::api_ask))
        .route("/handoff", post(routes::ask::api_handoff))
        .route("/activity", get(routes::brain::api_activity))
        .route("/agents/rules", get(routes::agent_setup::api_rules_status))
        .route(
            "/agents/rules/install",
            post(routes::agent_setup::api_rules_install),
        )
        .route(
            "/agents/rules/remove",
            post(routes::agent_setup::api_rules_remove),
        )
        .route("/agents/hook", get(routes::agent_setup::api_hook_status))
        .route(
            "/agents/hook/install",
            post(routes::agent_setup::api_hook_install),
        )
        .route(
            "/agents/hook/remove",
            post(routes::agent_setup::api_hook_remove),
        )
        .route(
            "/agents/activity",
            get(routes::agent_setup::api_agent_activity),
        )
        .route(
            "/profile/sources",
            get(routes::onboarding::api_profile_sources),
        )
        .route(
            "/profile/draft",
            post(routes::onboarding::api_profile_draft),
        )
        .route(
            "/projects/suggestions",
            get(routes::onboarding::api_project_suggestions),
        )
        .route(
            "/projects",
            get(routes::onboarding::api_list_projects)
                .post(routes::onboarding::api_create_projects),
        )
        .route(
            "/import/sources",
            get(routes::onboarding::api_import_sources),
        )
        .route("/import", post(routes::onboarding::api_start_import))
        .route(
            "/import/groups",
            post(routes::onboarding::api_apply_import_groups),
        )
        .route("/import/{id}", get(routes::onboarding::api_import_job))
        .route("/focus/turn", post(routes::focus::api_focus_turn))
        .route("/focus/status", get(routes::focus::api_focus_status))
        .route(
            "/focus/config",
            get(routes::focus::api_focus_get_config).put(routes::focus::api_focus_put_config),
        )
        .route("/focus/mode", post(routes::focus::api_focus_mode))
        .route("/focus/sync", post(routes::focus::api_focus_set_sync))
        .route("/focus/log", post(routes::focus::api_focus_log))
        .route("/focus/pass", post(routes::focus::api_focus_create_pass))
        .route(
            "/focus/pass/{id}",
            delete(routes::focus::api_focus_revoke_pass),
        )
        .route("/focus/feedback", post(routes::focus::api_focus_feedback))
        .route(
            "/focus/diagnostics",
            get(routes::focus::api_focus_diagnostics),
        )
        .route("/focus/hooks", get(routes::focus::api_focus_hooks_status))
        .route(
            "/focus/hooks/install",
            post(routes::focus::api_focus_hooks_install),
        )
        .route(
            "/focus/hooks/remove",
            post(routes::focus::api_focus_hooks_remove),
        )
}

pub fn build_app(state: DaemonState) -> Router {
    let api =
        local_api_routes()
            .nest("/v1", local_api_routes())
            .layer(middleware::from_fn_with_state(
                state.clone(),
                state::require_api_auth,
            ));
    Router::new()
        .nest("/api", api)
        .route(
            "/mcp",
            post(mcp_http::mcp_http_post)
                .get(mcp_http::mcp_http_get)
                .delete(mcp_http::mcp_http_delete),
        )
        .layer(middleware::from_fn(state::require_safe_origin))
        .with_state(state)
}

async fn shutdown_signal() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };
    #[cfg(unix)]
    let terminate = async {
        if let Ok(mut sig) =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        {
            sig.recv().await;
        } else {
            std::future::pending::<()>().await;
        }
    };
    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();
    tokio::select! {
        _ = ctrl_c => {}
        _ = terminate => {}
    }
}

pub async fn run_daemon(vault_root: PathBuf, bind: &str, passphrase: Option<String>) -> Result<()> {
    let (paths, cfg) = load_or_init_config(&vault_root)?;
    let _daemon_lock = FileLock::try_acquire(&paths.local_state_dir.join("daemon.lock"))?
        .context("another That Thing daemon is already running for this vault")?;

    let addr: SocketAddr = bind.parse()?;
    let listener = tokio::net::TcpListener::bind(addr).await?;
    let local_addr = listener.local_addr()?;

    let store = Arc::new(VaultStore::open(&vault_root)?);
    crate::state::log_reindex(store.write(|idx| idx.reindex_from_vault(&paths)));

    let initial_key = match (passphrase, cfg.sync.key_salt_b64.clone()) {
        (Some(pass), Some(salt)) if !pass.is_empty() => {
            tokio::task::spawn_blocking(move || VaultKey::derive_from_passphrase(&pass, &salt).ok())
                .await
                .ok()
                .flatten()
        }
        _ => None,
    };

    let mcp_host = match local_addr.ip() {
        ip if ip.is_unspecified() && ip.is_ipv4() => std::net::IpAddr::from([127, 0, 0, 1]),
        ip if ip.is_unspecified() => std::net::IpAddr::from(std::net::Ipv6Addr::LOCALHOST),
        ip => ip,
    };
    let daemon_url = format!("http://{}", SocketAddr::new(mcp_host, local_addr.port()));
    let _daemon_url_guard = DaemonUrlFile::write(&paths, &daemon_url);
    let mcp = thatthing_agent_bridge::McpEndpoint {
        url: format!("{daemon_url}/mcp"),
        bearer: effective_mcp_token(&cfg),
    };
    let bridge = Arc::new(DaemonState::configured_bridge(&vault_root, Some(mcp)));
    let state =
        DaemonState::with_store(vault_root.clone(), store, initial_key).with_agent_bridge(bridge);
    state.init_semantic();
    state.resume_enrichment(list_captures(&paths)?);

    match watcher::spawn_capture_watcher(paths.clone(), state.clone()) {
        Ok(_) => tracing::info!(
            "watching {} for external edits",
            paths.captures_dir.display()
        ),
        Err(e) => tracing::warn!("capture watcher disabled: {e:#}"),
    }

    let bg_state = state.clone();
    let mut bg_shutdown = state.shutdown.subscribe();
    tokio::spawn(async move {
        let mut poll_secs = cfg.sync.poll_interval_secs.clamp(5, 3600);
        loop {
            tokio::select! {
                _ = bg_shutdown.changed() => break,
                _ = tokio::time::sleep(Duration::from_secs(poll_secs)) => {}
            }
            if let Ok(_sync_guard) = bg_state.sync_lock.try_lock()
                && let Some(key) = bg_state.vault_key.lock().await.clone()
                && let Ok(cfg) = bg_state.store.load_config()
            {
                poll_secs = cfg.sync.poll_interval_secs.clamp(5, 3600);
                if cfg.sync.enabled {
                    match bg_state.sync_engine.sync_once(&cfg, &key).await {
                        Ok(rep) => bg_state.emit_synced(&rep),
                        Err(e) => tracing::warn!("background sync error: {e}"),
                    }
                }
            }
        }
    });

    let shutdown_tx = state.shutdown.clone();
    let app = build_app(state);
    tracing::info!(
        "That Thing daemon listening on http://{local_addr} (vault: {})",
        vault_root.display()
    );
    axum::serve(
        listener,
        app.into_make_service_with_connect_info::<std::net::SocketAddr>(),
    )
    .with_graceful_shutdown(async move {
        shutdown_signal().await;
        let _ = shutdown_tx.send(true);
    })
    .await?;
    Ok(())
}
