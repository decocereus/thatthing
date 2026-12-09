//! Core daemon state, SSE event bus, structured API error envelope, and loopback security guards.

use crate::auto_group::AutoGroupGate;
use crate::mcp_http::McpSessions;
use anyhow::{Context, Result};
use axum::{
    Json,
    extract::Request,
    http::{HeaderMap, StatusCode, header},
    middleware::Next,
    response::{IntoResponse, Response},
};
use engram_agent_bridge::{AgentBridge, BridgeError, BridgeOptions, McpEndpoint};
use engram_core::{ConfigFileLock, SecretStore, VaultPaths, load_or_init_config, lock_config};
use engram_crypto::VaultKey;
use engram_index::{
    DecisionEngine, ENRICHMENT_PENDING, LocalDecisionsEngine, PatchError, SemanticEngine,
    SpaceError, VaultStore, build_decision_engine,
};
use engram_protocol::{
    ApiErrorBody, CaptureItem, DaemonEvent, DaemonEventKind, VideoModelDownloadState,
};
use engram_sync::{CaptureTouch, SyncCycleReport, SyncEngine, VaultIndexSink};
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};
use std::time::Duration;
use tokio::sync::{Mutex, Semaphore, broadcast, watch};

/// Background URL enrichments allowed to run at once.
pub(crate) const MAX_BACKGROUND_ENRICHMENTS: usize = 4;
/// Concurrent background Decisions calls allowed at once.
pub(crate) const MAX_BACKGROUND_DECISIONS: usize = 4;
/// Searches fall back to lexical-only if the query cannot be embedded this fast.
pub(crate) const SEARCH_EMBED_TIMEOUT: Duration = Duration::from_millis(1_500);
/// Request body cap for `POST /api/capture`: a 40 MB attachment is ~53.4 MB as base64 + JSON.
pub(crate) const CAPTURE_BODY_LIMIT: usize = 56 * 1024 * 1024;
/// Events buffered per `GET /api/events` subscriber before a slow one is told to refresh.
pub(crate) const EVENT_BUFFER: usize = 128;

/// Broadcasts vault changes to `GET /api/events` subscribers.
#[derive(Clone)]
pub struct EventBus {
    tx: broadcast::Sender<DaemonEvent>,
    revision: Arc<std::sync::Mutex<u64>>,
}

impl Default for EventBus {
    fn default() -> Self {
        Self::new()
    }
}

impl EventBus {
    pub fn new() -> Self {
        Self {
            tx: broadcast::channel(EVENT_BUFFER).0,
            revision: Arc::new(std::sync::Mutex::new(0)),
        }
    }

    fn lock_revision(&self) -> std::sync::MutexGuard<'_, u64> {
        self.revision.lock().unwrap_or_else(|p| p.into_inner())
    }

    pub fn emit(&self, kind: DaemonEventKind, id: Option<String>) {
        self.send(kind, id, None);
    }

    pub fn emit_agent_read(&self, capture_id: &str, agent: &str) {
        self.send(
            DaemonEventKind::AgentRead,
            Some(capture_id.to_string()),
            Some(agent.to_string()),
        );
    }

    fn send(&self, kind: DaemonEventKind, id: Option<String>, agent: Option<String>) {
        let mut revision = self.lock_revision();
        *revision += 1;
        let _ = self.tx.send(DaemonEvent {
            kind,
            id,
            agent,
            revision: *revision,
        });
    }

    /// Atomically subscribe and snapshot the current revision under one lock.
    pub fn subscribe_with_revision(&self) -> (broadcast::Receiver<DaemonEvent>, u64) {
        let revision = self.lock_revision();
        (self.tx.subscribe(), *revision)
    }

    pub(crate) fn downgrade(&self) -> WeakEventBus {
        WeakEventBus {
            tx: self.tx.downgrade(),
            revision: self.revision.clone(),
        }
    }
}

pub(crate) struct WeakEventBus {
    tx: broadcast::WeakSender<DaemonEvent>,
    revision: Arc<std::sync::Mutex<u64>>,
}

impl WeakEventBus {
    pub(crate) fn resubscribe_with_revision(
        &self,
    ) -> Option<(broadcast::Receiver<DaemonEvent>, u64)> {
        let tx = self.tx.upgrade()?;
        let revision = self.revision.lock().unwrap_or_else(|p| p.into_inner());
        Some((tx.subscribe(), *revision))
    }
}

/// Bridges `engram-sync` pull events into [`VaultStore`] without coupling `engram-sync` to SQLite.
pub struct VaultStoreIndexSink(pub Arc<VaultStore>);

impl VaultIndexSink for VaultStoreIndexSink {
    fn on_capture_changes(&self, _paths: &VaultPaths, changes: &[CaptureTouch]) {
        let mut changed = Vec::new();
        let mut removed = Vec::new();
        let mut fallback_reindex = false;
        for touch in changes {
            match touch {
                CaptureTouch::Updated(rel) => changed.push(rel.clone()),
                CaptureTouch::Deleted {
                    rel_path,
                    id: Some(id),
                } => {
                    removed.push(rel_path.clone());
                    if self.0.write(|idx| idx.delete_capture(id)).is_err() {
                        fallback_reindex = true;
                    }
                }
                CaptureTouch::Deleted { rel_path, id: None } => {
                    removed.push(rel_path.clone());
                }
            }
        }
        if self.0.sync_vault_changes(&changed, &removed).is_err() || fallback_reindex {
            let paths = self.0.paths().clone();
            let _ = self.0.write(|idx| idx.reindex_from_vault(&paths));
        }
    }
}

#[derive(Default)]
pub(crate) struct VideoModelDownloadTracker {
    pub(crate) state: VideoModelDownloadState,
    pub(crate) cancel_tx: Option<watch::Sender<bool>>,
}

#[derive(Clone)]
pub struct DaemonState {
    pub vault_root: PathBuf,
    /// Unified vault file + lock + pooled SQLite store shared across HTTP routes, MCP, watcher, and sync.
    pub store: Arc<VaultStore>,
    pub vault_key: Arc<Mutex<Option<VaultKey>>>,
    /// Serializes `sync_once` between the background loop and manual `POST /api/sync`.
    pub sync_lock: Arc<Mutex<()>>,
    /// Reusable sync client holding a single HTTP/TLS connection pool and [`VaultStoreIndexSink`].
    pub sync_engine: Arc<SyncEngine>,
    pub enrich_slots: Arc<Semaphore>,
    pub events: EventBus,
    /// Signaled on graceful daemon shutdown (`SIGINT`/`SIGTERM`) to close open SSE streams.
    pub shutdown: Arc<watch::Sender<bool>>,
    /// Semantic embedder, set once loaded in the background.
    pub semantic: Arc<OnceLock<Arc<SemanticEngine>>>,
    /// Routes saved captures in the background; hot-swapped when Settings change `[decisions]`.
    pub decisions: Arc<std::sync::RwLock<Arc<dyn DecisionEngine>>>,
    pub decision_slots: Arc<Semaphore>,
    /// Local harnesses for Ask and handoffs.
    pub agent_bridge: Arc<AgentBridge>,
    /// Serializes read-modify-write cycles of `engram.toml` made through the API.
    pub config_lock: Arc<Mutex<()>>,
    pub secrets: SecretStore,
    pub(crate) auto_group_gate: Arc<std::sync::Mutex<AutoGroupGate>>,
    harness_home: Option<PathBuf>,
    pub(crate) mcp_sessions: Arc<std::sync::Mutex<McpSessions>>,
    /// Tracks explicit user-triggered Cohere Transcribe 2 downloads started from Settings.
    pub(crate) video_download: Arc<std::sync::Mutex<VideoModelDownloadTracker>>,
    /// Binary & ASR cache search overrides (default on host; isolated in tests).
    pub(crate) video_tools: engram_mcp::video::VideoToolConfig,
}

impl DaemonState {
    pub fn new(vault_root: PathBuf, vault_key: Option<VaultKey>) -> Self {
        let store =
            Arc::new(VaultStore::open(&vault_root).expect("open vault store for daemon state"));
        Self::with_store(vault_root, store, vault_key)
    }

    pub fn with_store(
        vault_root: PathBuf,
        store: Arc<VaultStore>,
        vault_key: Option<VaultKey>,
    ) -> Self {
        let secrets = SecretStore::from_env();
        let sync_engine = Arc::new(
            SyncEngine::new(store.paths().clone())
                .with_secret_store(secrets.clone())
                .with_index_sink(Arc::new(VaultStoreIndexSink(store.clone()))),
        );
        let (shutdown_tx, _) = watch::channel(false);
        Self {
            vault_key: Arc::new(Mutex::new(vault_key)),
            sync_lock: Arc::new(Mutex::new(())),
            sync_engine,
            enrich_slots: Arc::new(Semaphore::new(MAX_BACKGROUND_ENRICHMENTS)),
            events: EventBus::new(),
            shutdown: Arc::new(shutdown_tx),
            semantic: Arc::new(OnceLock::new()),
            decisions: Arc::new(std::sync::RwLock::new(Self::configured_decisions(
                &vault_root,
            ))),
            decision_slots: Arc::new(Semaphore::new(MAX_BACKGROUND_DECISIONS)),
            agent_bridge: Arc::new(Self::configured_bridge(&vault_root, None)),
            config_lock: Arc::new(Mutex::new(())),
            secrets,
            auto_group_gate: Arc::default(),
            harness_home: None,
            mcp_sessions: Arc::default(),
            video_download: Arc::default(),
            video_tools: engram_mcp::video::VideoToolConfig::default(),
            store,
            vault_root,
        }
    }

    #[cfg(test)]
    pub(crate) fn with_video_tools(
        mut self,
        video_tools: engram_mcp::video::VideoToolConfig,
    ) -> Self {
        self.video_tools = video_tools;
        self
    }

    pub(crate) fn video_download_state(&self) -> VideoModelDownloadState {
        self.video_download
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .state
            .clone()
    }

    pub(crate) fn set_video_download_stage(&self, stage: impl Into<String>) {
        let mut guard = self
            .video_download
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        if guard.state.status == "downloading" {
            guard.state.stage = Some(stage.into());
        }
    }

    pub(crate) fn finish_video_download(&self, next: VideoModelDownloadState) {
        let mut guard = self
            .video_download
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        guard.state = next;
        guard.cancel_tx = None;
    }

    pub(crate) fn cancel_video_download(&self) -> bool {
        let mut guard = self
            .video_download
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let had = guard.cancel_tx.is_some();
        if let Some(tx) = guard.cancel_tx.take() {
            let _ = tx.send(true);
        }
        guard.state = VideoModelDownloadState::idle();
        had
    }

    #[cfg(test)]
    pub(crate) fn with_harness_home(mut self, home: PathBuf) -> Self {
        self.harness_home = Some(home);
        self
    }

    pub(crate) fn harness_home(&self) -> Result<PathBuf, ApiError> {
        self.harness_home
            .clone()
            .or_else(dirs::home_dir)
            .ok_or_else(|| ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, "no home directory"))
    }

    pub fn configured_bridge(vault_root: &Path, mcp: Option<McpEndpoint>) -> AgentBridge {
        let config = engram_core::load_config(&VaultPaths::from_root(vault_root))
            .map(|c| c.agent_bridge)
            .unwrap_or_default();
        let mut opts = BridgeOptions::from_env(config, vault_root);
        opts.mcp = mcp;
        AgentBridge::new(opts)
    }

    pub fn with_agent_bridge(mut self, bridge: Arc<AgentBridge>) -> Self {
        self.agent_bridge = bridge;
        self
    }

    pub fn configured_decisions(vault_root: &Path) -> Arc<dyn DecisionEngine> {
        match engram_core::load_config(&VaultPaths::from_root(vault_root)) {
            Ok(cfg) => build_decision_engine(&cfg),
            Err(_) => Arc::new(LocalDecisionsEngine::new(Default::default())),
        }
    }

    #[cfg(test)]
    pub(crate) fn with_decisions(self, engine: Arc<dyn DecisionEngine>) -> Self {
        self.set_decisions(engine);
        self
    }

    #[cfg(test)]
    pub(crate) fn with_secret_store(mut self, secrets: SecretStore) -> Self {
        self.sync_engine = Arc::new(
            SyncEngine::new(self.store.paths().clone())
                .with_secret_store(secrets.clone())
                .with_index_sink(Arc::new(VaultStoreIndexSink(self.store.clone()))),
        );
        self.secrets = secrets;
        self
    }

    pub fn decisions(&self) -> Arc<dyn DecisionEngine> {
        self.decisions
            .read()
            .unwrap_or_else(|p| p.into_inner())
            .clone()
    }

    pub fn set_decisions(&self, engine: Arc<dyn DecisionEngine>) {
        *self.decisions.write().unwrap_or_else(|p| p.into_inner()) = engine;
    }

    pub fn semantic(&self) -> Option<Arc<SemanticEngine>> {
        self.semantic.get().cloned()
    }

    /// Load the configured embedder off async workers, then backfill missing/stale vectors via `BrainPool`.
    pub fn init_semantic(&self) {
        let state = self.clone();
        tokio::spawn(async move {
            let Ok((_paths, cfg)) = load_or_init_config(&state.vault_root) else {
                return;
            };
            let loaded =
                tokio::task::spawn_blocking(move || SemanticEngine::from_config(&cfg.embeddings))
                    .await;
            let Ok(Some(engine)) = loaded else {
                tracing::info!("semantic search disabled; using lexical + fuzzy search");
                return;
            };
            if state.semantic.set(engine.clone()).is_err() {
                return;
            }
            let started = std::time::Instant::now();
            match engine.backfill_pool(state.store.pool()).await {
                Ok(0) => {}
                Ok(n) => tracing::info!(
                    "embedded {n} capture(s) with {} in {:?}",
                    engine.model_id(),
                    started.elapsed()
                ),
                Err(e) => tracing::warn!("embedding backfill stopped: {e:#}"),
            }
        });
    }

    pub fn queue_embedding(&self, id: String) {
        let Some(engine) = self.semantic() else {
            return;
        };
        let state = self.clone();
        tokio::spawn(async move {
            match engine.embed_capture_pool(state.store.pool(), &id).await {
                Ok(true) => state.auto_link(&engine, id).await,
                Ok(false) => {}
                Err(e) => tracing::debug!("could not embed capture {id}: {e:#}"),
            }
        });
    }

    pub(crate) async fn auto_link(&self, engine: &SemanticEngine, id: String) {
        let store = self.store.clone();
        let model = engine.model_id().to_string();
        let floor = engine.auto_link_floor();
        let target = id.clone();
        let result =
            tokio::task::spawn_blocking(move || store.apply_auto_links(&target, &model, floor))
                .await;
        match result {
            Ok(Ok(Some(item))) => {
                tracing::debug!(
                    "auto-linked {id} ({} link(s))",
                    item.frontmatter.links.len()
                );
                self.emit(DaemonEventKind::CaptureUpdated, Some(item.frontmatter.id));
            }
            Ok(Ok(None)) => {}
            Ok(Err(e)) => tracing::debug!("auto-linking {id} failed: {e:#}"),
            Err(e) => tracing::debug!("auto-linking {id} panicked: {e}"),
        }
    }

    pub fn emit(&self, kind: DaemonEventKind, id: Option<String>) {
        self.events.emit(kind, id);
    }

    pub fn emit_synced(&self, rep: &SyncCycleReport) {
        if rep.pulled > 0 || rep.pushed > 0 {
            self.emit(DaemonEventKind::Synced, None);
        }
    }

    pub fn spawn_enrichment(&self, id: String) {
        let slots = self.enrich_slots.clone();
        let state = self.clone();
        tokio::spawn(async move {
            let Ok(_slot) = slots.acquire_owned().await else {
                return;
            };
            let result = match state.store.load_config() {
                Ok(cfg) => match state.store.read_capture(&id) {
                    Ok(Some(item))
                        if item.frontmatter.status == "archived"
                            || item.frontmatter.enrichment_status.as_deref()
                                != Some(ENRICHMENT_PENDING) =>
                    {
                        tracing::debug!(
                            "skipping queued enrichment of {id} (status={}, enrichment={:?})",
                            item.frontmatter.status,
                            item.frontmatter.enrichment_status
                        );
                        return;
                    }
                    Ok(None) => return,
                    Ok(Some(_)) => state.store.enrich_capture(&cfg, &id).await,
                    Err(e) => Err(e),
                },
                Err(e) => Err(e),
            };
            match result {
                Ok(Some(item)) => {
                    tracing::debug!(
                        "background enrichment of {id}: {:?}",
                        item.frontmatter.enrichment_status
                    );
                    state.emit(
                        DaemonEventKind::CaptureEnriched,
                        Some(item.frontmatter.id.clone()),
                    );
                    state.spawn_decisions(item.frontmatter.id);
                }
                Ok(None) => tracing::debug!("capture {id} was deleted before enrichment finished"),
                Err(e) => tracing::warn!("background enrichment of {id} failed: {e:#}"),
            }
        });
    }

    pub fn spawn_decisions(&self, id: String) {
        let state = self.clone();
        tokio::spawn(async move {
            let Ok(_slot) = state.decision_slots.clone().acquire_owned().await else {
                return;
            };
            match state.run_decisions(&id).await {
                Ok(Some((item, changed))) => {
                    if changed {
                        tracing::debug!(
                            "decisions ({}) updated {id}",
                            state.decisions().provider_name()
                        );
                        state.emit(
                            DaemonEventKind::CaptureUpdated,
                            Some(item.frontmatter.id.clone()),
                        );
                        if let Some(engine) = state.semantic()
                            && let Err(e) = engine
                                .embed_capture_pool(state.store.pool(), &item.frontmatter.id)
                                .await
                        {
                            tracing::debug!(
                                "could not re-embed {} after decisions: {e:#}",
                                item.frontmatter.id
                            );
                        }
                    }
                    state.spawn_auto_group_if_ready(item.frontmatter.space);
                }
                Ok(None) => {}
                Err(e) => tracing::warn!("decisions for {id} failed: {e:#}"),
            }
        });
    }

    pub(crate) async fn run_decisions(&self, id: &str) -> Result<Option<(CaptureItem, bool)>> {
        let cfg = self.store.load_config()?;
        let semantic = self.semantic();
        if let Some(engine) = &semantic {
            match engine.embed_capture_pool(self.store.pool(), id).await {
                Ok(true) => self.auto_link(engine, id.to_string()).await,
                Ok(false) => {}
                Err(e) => tracing::debug!("could not embed capture {id} before decisions: {e:#}"),
            }
        }
        let neighbors = semantic
            .as_ref()
            .map(|e| (e.model_id(), e.auto_link_floor()));
        let engine = self.decisions();
        self.store
            .analyze_capture(&cfg, engine.as_ref(), neighbors, id)
            .await
    }
}

// ----------------------------------------------------------------------------
// Structured Error Envelope
// ----------------------------------------------------------------------------

/// HTTP API error returning `{ "code": "<machine_code>", "error": "<message>" }`.
#[derive(Debug)]
pub struct ApiError {
    pub status: StatusCode,
    pub code: &'static str,
    pub message: String,
    pub details: Option<String>,
}

fn default_code(status: StatusCode) -> &'static str {
    match status {
        StatusCode::BAD_REQUEST => "bad_request",
        StatusCode::UNAUTHORIZED => "unauthorized",
        StatusCode::FORBIDDEN => "forbidden",
        StatusCode::NOT_FOUND => "not_found",
        StatusCode::CONFLICT => "conflict",
        StatusCode::PAYLOAD_TOO_LARGE => "payload_too_large",
        StatusCode::UNPROCESSABLE_ENTITY => "validation_error",
        StatusCode::BAD_GATEWAY => "bad_gateway",
        StatusCode::SERVICE_UNAVAILABLE => "service_unavailable",
        _ => "internal_error",
    }
}

impl ApiError {
    pub fn new(status: StatusCode, msg: impl Into<String>) -> Self {
        Self {
            status,
            code: default_code(status),
            message: msg.into(),
            details: None,
        }
    }

    pub fn with_code(status: StatusCode, code: &'static str, msg: impl Into<String>) -> Self {
        Self {
            status,
            code,
            message: msg.into(),
            details: None,
        }
    }

    pub fn not_found(what: &str) -> Self {
        Self::new(StatusCode::NOT_FOUND, format!("{what} not found"))
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let body = ApiErrorBody {
            code: self.code.to_string(),
            error: self.message,
            details: self.details,
        };
        (self.status, Json(body)).into_response()
    }
}

impl From<anyhow::Error> for ApiError {
    fn from(e: anyhow::Error) -> Self {
        Self::new(StatusCode::INTERNAL_SERVER_ERROR, format!("{e:#}"))
    }
}

impl From<SpaceError> for ApiError {
    fn from(e: SpaceError) -> Self {
        match e {
            SpaceError::Invalid(m) => ApiError::new(StatusCode::BAD_REQUEST, m),
            SpaceError::Conflict(m) => ApiError::new(StatusCode::CONFLICT, m),
            SpaceError::NotFound(m) => ApiError::new(StatusCode::NOT_FOUND, m),
            SpaceError::Other(e) => ApiError::from(e),
        }
    }
}

impl From<PatchError> for ApiError {
    fn from(e: PatchError) -> Self {
        match e {
            PatchError::NotFound(m) => ApiError::new(StatusCode::NOT_FOUND, m),
            PatchError::Invalid(m) => ApiError::new(StatusCode::BAD_REQUEST, m),
            PatchError::Other(e) => ApiError::from(e),
        }
    }
}

impl From<BridgeError> for ApiError {
    fn from(e: BridgeError) -> Self {
        let status = match &e {
            BridgeError::UnknownHarness(_)
            | BridgeError::NotInstalled(_)
            | BridgeError::Unsupported { .. }
            | BridgeError::InvalidUrl(_) => StatusCode::BAD_REQUEST,
            BridgeError::NoHarness(_) | BridgeError::T3NotConfigured => {
                StatusCode::SERVICE_UNAVAILABLE
            }
            BridgeError::Upstream(_) => StatusCode::BAD_GATEWAY,
        };
        ApiError::new(status, e.to_string())
    }
}

pub type ApiResult<T> = Result<Json<T>, ApiError>;

pub(crate) async fn lock_vault_config(vault_root: &Path) -> Result<ConfigFileLock> {
    let paths = VaultPaths::from_root(vault_root);
    tokio::task::spawn_blocking(move || lock_config(&paths))
        .await
        .context("config lock task failed")?
}

// ----------------------------------------------------------------------------
// Loopback & Origin Security Guards
// ----------------------------------------------------------------------------

pub(crate) fn is_loopback_host_header(headers: &HeaderMap) -> bool {
    let Some(host) = headers
        .get(header::HOST)
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
    else {
        return false;
    };
    let bare = if let Some(rest) = host.strip_prefix('[') {
        rest.split(']')
            .next()
            .map(|h| format!("[{h}]"))
            .unwrap_or_default()
    } else {
        host.split(':').next().unwrap_or(host).to_string()
    };
    bare == "127.0.0.1" || bare.eq_ignore_ascii_case("localhost") || bare == "[::1]"
}

pub(crate) fn is_loopback_origin_header(headers: &HeaderMap) -> bool {
    let Some(raw) = headers.get(header::ORIGIN) else {
        return true;
    };
    let Ok(origin) = raw.to_str() else {
        return false;
    };
    let Ok(parsed) = url::Url::parse(origin.trim()) else {
        return false;
    };
    matches!(parsed.scheme(), "http" | "https")
        && matches!(parsed.host_str(), Some("127.0.0.1" | "localhost" | "[::1]"))
}

pub(crate) async fn require_safe_origin(req: Request, next: Next) -> Result<Response, StatusCode> {
    if !is_loopback_origin_header(req.headers()) {
        return Err(StatusCode::FORBIDDEN);
    }
    Ok(next.run(req).await)
}

pub(crate) async fn require_localhost_and_origin(
    req: Request,
    next: Next,
) -> Result<Response, StatusCode> {
    if !is_loopback_host_header(req.headers()) || !is_loopback_origin_header(req.headers()) {
        return Err(StatusCode::FORBIDDEN);
    }
    Ok(next.run(req).await)
}

pub(crate) fn is_loopback_ip(ip: std::net::IpAddr) -> bool {
    match ip {
        std::net::IpAddr::V4(v4) => v4.is_loopback(),
        std::net::IpAddr::V6(v6) => {
            v6.is_loopback() || v6.to_ipv4_mapped().is_some_and(|v4| v4.is_loopback())
        }
    }
}

pub(crate) fn is_loopback_peer(extensions: &axum::http::Extensions) -> bool {
    extensions
        .get::<axum::extract::ConnectInfo<std::net::SocketAddr>>()
        .is_some_and(|axum::extract::ConnectInfo(peer)| is_loopback_ip(peer.ip()))
}

pub(crate) fn emit_if_loopback(
    st: &DaemonState,
    extensions: &axum::http::Extensions,
    kind: DaemonEventKind,
) -> StatusCode {
    if !is_loopback_peer(extensions) {
        return StatusCode::FORBIDDEN;
    }
    st.emit(kind, None);
    StatusCode::NO_CONTENT
}
