use crate::auto_group::AutoGroupGate;
use crate::mcp_http::{McpSessions, effective_mcp_token};
use anyhow::{Context, Result};
use axum::{
    Json,
    extract::{Request, State},
    http::{HeaderMap, HeaderValue, Method, StatusCode, header},
    middleware::Next,
    response::{IntoResponse, Response},
};
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};
use std::time::Duration;
use thatthing_agent_bridge::{AgentBridge, BridgeError, BridgeOptions, McpEndpoint};
use thatthing_core::{
    ConfigFileLock, REMOTE_CLIENT_HEADER, SHARED_REMOTE_CLIENT, SecretStore, VaultPaths,
    load_or_init_config, lock_config, remote_client_for_token,
};
use thatthing_crypto::VaultKey;
use thatthing_index::{
    CaptureFilter, DecisionEngine, ENRICHMENT_PENDING, LocalDecisionsEngine, PatchError,
    SemanticEngine, SpaceError, VaultStore, build_decision_engine, needs_enrichment_sweep,
    relink_automatic, relink_is_current, titles,
};
use thatthing_mcp::policy::{AgentRule, ProfileAccess, SpaceScope, load_policy_file};
use thatthing_protocol::{
    ApiErrorBody, CaptureItem, DaemonEvent, DaemonEventKind, VideoModelDownloadState,
};
use thatthing_sync::{CaptureTouch, SyncCycleReport, SyncEngine, VaultIndexSink};
use tokio::sync::{Mutex, Semaphore, broadcast, watch};

pub(crate) const MAX_BACKGROUND_ENRICHMENTS: usize = 4;
pub(crate) const MAX_BACKGROUND_DECISIONS: usize = 4;
pub(crate) const SEARCH_EMBED_TIMEOUT: Duration = Duration::from_millis(1_500);
pub(crate) const CAPTURE_BODY_LIMIT: usize = 56 * 1024 * 1024;
pub(crate) const EVENT_BUFFER: usize = 128;
/// Saved links that were never read are re-read at most this many per daemon start ...
pub(crate) const SWEEP_MAX_PER_START: usize = 50;
/// ... one at a time, this far apart.
pub(crate) const SWEEP_PAUSE: Duration = Duration::from_secs(3);
/// How long an agent harness gets to suggest a note title before the local fallback is used.
pub(crate) const SHORT_TITLE_TIMEOUT: Duration = Duration::from_secs(20);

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
            log_reindex(self.0.write(|idx| idx.reindex_from_vault(&paths)));
        }
    }
}

pub(crate) fn log_reindex(result: anyhow::Result<thatthing_index::ReindexReport>) {
    match result {
        Ok(report) => {
            for line in report.warnings() {
                tracing::warn!("reindex: {line}");
            }
        }
        Err(e) => tracing::error!("reindex failed, index left unchanged: {e:#}"),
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
    pub store: Arc<VaultStore>,
    pub vault_key: Arc<Mutex<Option<VaultKey>>>,
    pub sync_lock: Arc<Mutex<()>>,
    pub sync_engine: Arc<SyncEngine>,
    pub enrich_slots: Arc<Semaphore>,
    pub events: EventBus,
    pub shutdown: Arc<watch::Sender<bool>>,
    pub semantic: Arc<OnceLock<Arc<SemanticEngine>>>,
    pub decisions: Arc<std::sync::RwLock<Arc<dyn DecisionEngine>>>,
    pub decision_slots: Arc<Semaphore>,
    pub agent_bridge: Arc<AgentBridge>,
    pub config_lock: Arc<Mutex<()>>,
    pub secrets: SecretStore,
    pub(crate) auto_group_gate: Arc<std::sync::Mutex<AutoGroupGate>>,
    harness_home: Option<PathBuf>,
    pub(crate) mcp_sessions: Arc<std::sync::Mutex<McpSessions>>,
    pub(crate) video_download: Arc<std::sync::Mutex<VideoModelDownloadTracker>>,
    pub(crate) video_tools: thatthing_mcp::video::VideoToolConfig,
    pub(crate) import_jobs: Arc<std::sync::Mutex<crate::import::ImportJobs>>,
    pub(crate) focus: crate::focus::FocusStore,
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
        let focus = crate::focus::FocusStore::open(store.paths().clone())
            .expect("open focus store for daemon state");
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
            video_tools: thatthing_mcp::video::VideoToolConfig::default(),
            import_jobs: Arc::default(),
            focus,
            store,
            vault_root,
        }
    }

    #[cfg(test)]
    pub(crate) fn with_video_tools(
        mut self,
        video_tools: thatthing_mcp::video::VideoToolConfig,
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

    pub(crate) fn harness_home_override(&self) -> Option<&PathBuf> {
        self.harness_home.as_ref()
    }

    pub(crate) fn harness_home(&self) -> Result<PathBuf, ApiError> {
        self.harness_home
            .clone()
            .or_else(dirs::home_dir)
            .ok_or_else(|| ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, "no home directory"))
    }

    pub fn configured_bridge(vault_root: &Path, mcp: Option<McpEndpoint>) -> AgentBridge {
        let config = thatthing_core::load_config(&VaultPaths::from_root(vault_root))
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
        match thatthing_core::load_config(&VaultPaths::from_root(vault_root)) {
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
            state.relink_if_rule_changed(&engine).await;
        });
    }

    /// Recomputes automatic links once per link-rule version, model and threshold
    /// ([`relink_automatic`]). Links made by the user or an agent are never touched.
    async fn relink_if_rule_changed(&self, engine: &SemanticEngine) {
        let user_min = self
            .store
            .load_config()
            .ok()
            .and_then(|c| c.decisions.link_threshold);
        let min_similarity = engine.link_threshold(user_min);
        let model = engine.model_id().to_string();
        if relink_is_current(self.store.paths(), &model, min_similarity) {
            return;
        }
        let store = self.store.clone();
        let result = tokio::task::spawn_blocking(move || {
            relink_automatic(store.paths(), store.pool(), &model, min_similarity)
        })
        .await;
        match result {
            Ok(Ok((report, changed))) => {
                tracing::info!(
                    "recomputed automatic links: {} added, {} removed, {} rescored across {} capture(s)",
                    report.added,
                    report.removed,
                    report.reweighted,
                    report.captures
                );
                for id in changed {
                    self.emit(DaemonEventKind::CaptureUpdated, Some(id));
                }
            }
            Ok(Err(e)) => tracing::warn!("recomputing automatic links failed: {e:#}"),
            Err(e) => tracing::warn!("recomputing automatic links panicked: {e}"),
        }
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
        let user_min = store
            .load_config()
            .ok()
            .and_then(|c| c.decisions.link_threshold);
        let min_similarity = engine.link_threshold(user_min);
        let target = id.clone();
        let result = tokio::task::spawn_blocking(move || {
            store.apply_auto_links(&target, &model, min_similarity)
        })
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
        if rep.pulled > 0 {
            let applied = self.focus.ingest_synced_events().unwrap_or(0);
            if applied > 0 {
                self.emit(DaemonEventKind::FocusChanged, None);
            }
        }
        if rep.pulled > 0 || rep.pushed > 0 {
            self.emit(DaemonEventKind::Synced, None);
        }
    }

    pub fn spawn_enrichment(&self, id: String) {
        let state = self.clone();
        tokio::spawn(async move { state.run_enrichment(id, true).await });
    }

    /// Reads the capture's page. With `only_pending`, a capture that is no longer
    /// `enrichment_status = pending` (already read, or archived) is skipped.
    pub(crate) async fn run_enrichment(&self, id: String, only_pending: bool) {
        let Ok(_slot) = self.enrich_slots.clone().acquire_owned().await else {
            return;
        };
        let state = self;
        let result = match state.store.load_config() {
            Ok(cfg) => match state.store.read_capture(&id) {
                Ok(Some(item))
                    if item.frontmatter.status == "archived"
                        || (only_pending
                            && item.frontmatter.enrichment_status.as_deref()
                                != Some(ENRICHMENT_PENDING)) =>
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
    }

    /// Resumes reads that were pending when the daemon stopped, and queues saved links that were
    /// never read at all ([`needs_enrichment_sweep`]). The never-read ones go one at a time with
    /// a pause in between, at most [`SWEEP_MAX_PER_START`] per start, so a large old library does
    /// not flood the network or slow requests.
    pub fn resume_enrichment(&self, items: Vec<CaptureItem>) {
        let mut unprocessed = Vec::new();
        for item in items {
            if item.frontmatter.status == "archived" {
                continue;
            }
            if item.frontmatter.enrichment_status.as_deref() == Some(ENRICHMENT_PENDING) {
                self.spawn_enrichment(item.frontmatter.id);
            } else if needs_enrichment_sweep(&item) {
                unprocessed.push(item.frontmatter.id);
            }
        }
        if unprocessed.is_empty() {
            return;
        }
        unprocessed.truncate(SWEEP_MAX_PER_START);
        tracing::info!(
            "queued {} saved link(s) that were never read",
            unprocessed.len()
        );
        let state = self.clone();
        let mut shutdown = self.shutdown.subscribe();
        tokio::spawn(async move {
            for id in unprocessed {
                tokio::select! {
                    _ = shutdown.changed() => return,
                    _ = tokio::time::sleep(SWEEP_PAUSE) => {}
                }
                // The capture may have changed since startup; check again before reading it.
                match state.store.read_capture(&id) {
                    Ok(Some(item)) if needs_enrichment_sweep(&item) => {
                        state.run_enrichment(id, false).await;
                    }
                    _ => {}
                }
            }
        });
    }

    /// Gives a note saved without a title a few-word one ([`thatthing_index::titles`]): from an
    /// installed agent harness when one is ready, else from the note's first sentence. Runs in the
    /// background; a title the user sets meanwhile is kept.
    pub fn spawn_short_title(&self, id: String) {
        let state = self.clone();
        tokio::spawn(async move {
            let Ok(Some(item)) = state.store.read_capture(&id) else {
                return;
            };
            if !titles::needs_short_title(&item) {
                return;
            }
            let Some(text) = titles::short_title_source(&item) else {
                return;
            };
            let mut title = None;
            if let Some(harness) = crate::auto_group::naming_harness(&state, None).await {
                let prompt = titles::short_title_prompt(&text);
                match tokio::time::timeout(
                    SHORT_TITLE_TIMEOUT,
                    state
                        .agent_bridge
                        .generate_short_text(&prompt, Some(&harness)),
                )
                .await
                {
                    Ok(Ok(raw)) => title = titles::clean_generated_title(&raw),
                    Ok(Err(e)) => tracing::debug!("{harness} could not title {id}: {e:#}"),
                    Err(_) => tracing::debug!("{harness} took too long to title {id}"),
                }
            }
            let Some(title) = title.or_else(|| titles::short_title_fallback(&text)) else {
                return;
            };
            let expected = item.frontmatter.title.clone();
            let store = state.store.clone();
            let target = id.clone();
            let saved = tokio::task::spawn_blocking(move || {
                store.write(|idx| {
                    titles::set_generated_title(store.paths(), idx, &target, &expected, &title)
                })
            })
            .await;
            match saved {
                Ok(Ok(Some(item))) => {
                    state.emit(
                        DaemonEventKind::CaptureUpdated,
                        Some(item.frontmatter.id.clone()),
                    );
                    state.queue_embedding(item.frontmatter.id);
                }
                Ok(Ok(None)) => {}
                Ok(Err(e)) => tracing::debug!("could not save a short title for {id}: {e:#}"),
                Err(e) => tracing::debug!("short title for {id} panicked: {e}"),
            }
        });
    }

    pub fn spawn_decisions(&self, id: String) {
        self.spawn_short_title(id.clone());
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
            .map(|e| (e.model_id(), e.link_threshold(cfg.decisions.link_threshold)));
        let engine = self.decisions();
        self.store
            .analyze_capture(&cfg, engine.as_ref(), neighbors, id)
            .await
    }
}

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

#[derive(Debug, Clone, Default)]
pub(crate) struct ApiCaller {
    /// `None` for local loopback requests; `Some(name)` for authenticated remote clients.
    pub(crate) remote_client: Option<String>,
    /// `Some(rule)` for named remote clients governed by `agent-policy.toml`; `None` for local/owner.
    pub(crate) rule: Option<AgentRule>,
}

impl ApiCaller {
    pub(crate) fn is_scoped(&self) -> bool {
        self.rule.is_some()
    }

    pub(crate) fn require_read(&self) -> Result<(), ApiError> {
        if self.rule.as_ref().is_some_and(|r| !r.read) {
            return Err(ApiError::new(
                StatusCode::FORBIDDEN,
                "read access is disabled for this remote client",
            ));
        }
        Ok(())
    }

    pub(crate) fn require_write(&self) -> Result<(), ApiError> {
        if self.rule.as_ref().is_some_and(|r| !r.write) {
            return Err(ApiError::new(
                StatusCode::FORBIDDEN,
                "write access is disabled for this remote client",
            ));
        }
        Ok(())
    }

    pub(crate) fn require_delete(&self) -> Result<(), ApiError> {
        if self.rule.as_ref().is_some_and(|r| !r.delete) {
            return Err(ApiError::new(
                StatusCode::FORBIDDEN,
                "delete access is disabled for this remote client",
            ));
        }
        Ok(())
    }

    pub(crate) fn require_profile_read(&self) -> Result<(), ApiError> {
        if self
            .rule
            .as_ref()
            .is_some_and(|r| r.profile == ProfileAccess::None)
        {
            return Err(ApiError::new(
                StatusCode::FORBIDDEN,
                "profile access is disabled for this remote client",
            ));
        }
        Ok(())
    }

    pub(crate) fn require_profile_write(&self) -> Result<(), ApiError> {
        if self
            .rule
            .as_ref()
            .is_some_and(|r| r.profile != ProfileAccess::Write)
        {
            return Err(ApiError::new(
                StatusCode::FORBIDDEN,
                "profile write access is disabled for this remote client",
            ));
        }
        Ok(())
    }

    pub(crate) fn space_scope(&self) -> Option<SpaceScope> {
        self.rule.as_ref().map(AgentRule::scope)
    }

    pub(crate) fn allows_space(&self, space: &str) -> bool {
        self.space_scope().is_none_or(|scope| scope.allows(space))
    }

    pub(crate) fn apply_space_filter(&self, filter: &mut CaptureFilter) {
        if let Some(SpaceScope::Only(set)) = self.space_scope() {
            filter.allowed_spaces = Some(set.into_iter().collect());
        }
    }
}

fn api_constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    let mut diff = a.len() ^ b.len();
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= (x ^ y) as usize;
    }
    diff == 0
}

fn api_unauthorized(token_sent: bool) -> Response {
    let (challenge, code, message) = if token_sent {
        (
            "Bearer error=\"invalid_token\"",
            "invalid_token",
            "The bearer token is not valid.",
        )
    } else {
        (
            "Bearer",
            "missing_token",
            "Send an Authorization: Bearer header.",
        )
    };
    let mut resp = (
        StatusCode::UNAUTHORIZED,
        Json(serde_json::json!({ "error": code, "message": message })),
    )
        .into_response();
    resp.headers_mut().insert(
        header::WWW_AUTHENTICATE,
        HeaderValue::from_static(challenge),
    );
    resp
}

fn scoped_route_blocked(method: &Method, path: &str) -> bool {
    let stripped = path
        .strip_prefix("/api/v1")
        .or_else(|| path.strip_prefix("/api"))
        .or_else(|| path.strip_prefix("/v1"))
        .unwrap_or(path);
    if stripped.starts_with("/config")
        || stripped.starts_with("/classify")
        || stripped.starts_with("/settings")
        || stripped.starts_with("/sync")
        || stripped.starts_with("/harnesses")
        || stripped.starts_with("/agents")
        || stripped.starts_with("/import")
        || stripped.starts_with("/projects")
        || stripped.starts_with("/profile/sources")
        || stripped.starts_with("/profile/draft")
        || stripped.starts_with("/focus/hooks")
        || stripped.starts_with("/focus/sync")
        || stripped == "/scan"
        || stripped == "/handoff"
        || stripped == "/ask"
    {
        return true;
    }
    if stripped == "/focus/config" && *method != Method::GET {
        return true;
    }
    false
}

pub(crate) async fn require_api_auth(
    State(st): State<DaemonState>,
    mut req: Request,
    next: Next,
) -> Result<Response, Response> {
    if !is_loopback_origin_header(req.headers()) {
        return Err(StatusCode::FORBIDDEN.into_response());
    }
    let headers = req.headers();
    let provided = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|s| {
            s.strip_prefix("Bearer ")
                .or_else(|| s.strip_prefix("bearer "))
        })
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let remote_hdr = headers
        .get(REMOTE_CLIENT_HEADER)
        .and_then(|v| v.to_str().ok())
        .map(str::to_string);

    let caller = if let Some(token) = provided {
        let (paths, cfg) = load_or_init_config(&st.vault_root)
            .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())?;
        let named = remote_client_for_token(&paths, token).unwrap_or_else(|e| {
            tracing::warn!("could not check named remote tokens: {e:#}");
            None
        });
        if let Some(name) = named {
            let rule = match load_policy_file(&paths) {
                Ok(Some(policy)) => policy.rule(&name).clone(),
                Ok(None) => AgentRule::unrestricted(),
                Err(e) => {
                    tracing::warn!("refusing scoped API access due to invalid policy: {e:#}");
                    return Err(StatusCode::FORBIDDEN.into_response());
                }
            };
            ApiCaller {
                remote_client: Some(name),
                rule: Some(rule),
            }
        } else if let Some(secret) = effective_mcp_token(&cfg) {
            if !api_constant_time_eq(token.as_bytes(), secret.as_bytes()) {
                return Err(api_unauthorized(true));
            }
            ApiCaller {
                remote_client: Some(remote_hdr.unwrap_or_else(|| SHARED_REMOTE_CLIENT.to_string())),
                rule: None,
            }
        } else {
            return Err(api_unauthorized(true));
        }
    } else if let Some(remote_name) = remote_hdr {
        let (_, cfg) = load_or_init_config(&st.vault_root)
            .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())?;
        if remote_name == SHARED_REMOTE_CLIENT
            && effective_mcp_token(&cfg).is_none()
            && is_loopback_host_header(headers)
        {
            ApiCaller {
                remote_client: Some(SHARED_REMOTE_CLIENT.to_string()),
                rule: None,
            }
        } else {
            return Err(api_unauthorized(false));
        }
    } else {
        if !is_loopback_host_header(headers) {
            return Err(StatusCode::FORBIDDEN.into_response());
        }
        ApiCaller::default()
    };

    if caller.is_scoped() && scoped_route_blocked(req.method(), req.uri().path()) {
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "this endpoint is not permitted for a scoped remote client",
        )
        .into_response());
    }
    req.extensions_mut().insert(caller);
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
