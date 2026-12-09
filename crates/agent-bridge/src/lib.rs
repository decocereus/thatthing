//! Bring-your-own-subscription agent bridge.
//!
//! Engram never holds model API keys for Ask. It finds the harness CLIs the user already signed
//! in to (Claude Code, Codex, OpenCode and other ACP agents), runs prompts through them, and hands
//! captures to T3 Code threads over MCP.

mod acp;
mod ask;
mod handoff;
mod path;
mod probe;
mod proc;

pub use acp::McpEndpoint;
pub use ask::{
    AcpDriver, AskBackend, AskFailure, AskInvocation, ClaudeCliDriver, CodexCliDriver,
    build_ask_prompt,
};
pub use handoff::{
    T3McpClient, build_handoff_prompt, launch_command_with_binary, validate_http_url,
    validate_mcp_url,
};
pub use probe::{HARNESSES, T3_CODE_ID};

use engram_protocol::{
    AgentBridgeConfig, AskEvent, CaptureItem, HandoffRequest, HandoffResponse, HarnessAuthState,
    HarnessProtocol, HarnessStatus,
};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{Mutex, RwLock, mpsc};

/// Environment variable naming the T3 Code MCP endpoint when `engram.toml` sets none.
pub const T3_MCP_URL_ENV: &str = "ENGRAM_T3_MCP_URL";
/// Environment variable that replaces the harness search dirs (`PATH` syntax). For tests and
/// unusual installs; the login shell is not consulted when it is set.
pub const SEARCH_PATH_ENV: &str = "ENGRAM_HARNESS_SEARCH_PATH";

#[derive(Debug, thiserror::Error)]
pub enum BridgeError {
    #[error("unknown harness `{0}`")]
    UnknownHarness(String),
    #[error("{0} is not installed")]
    NotInstalled(String),
    #[error("{harness} cannot {action}")]
    Unsupported {
        harness: String,
        action: &'static str,
    },
    #[error("no installed harness can {0}; install Claude Code, Codex or OpenCode")]
    NoHarness(&'static str),
    #[error("T3 Code is not configured; set agent_bridge.t3_code_mcp_url or {T3_MCP_URL_ENV}")]
    T3NotConfigured,
    #[error("invalid T3 Code MCP URL: {0}")]
    InvalidUrl(String),
    #[error("{0}")]
    Upstream(String),
}

/// How an [`AgentBridge`] is set up.
#[derive(Debug, Clone)]
pub struct BridgeOptions {
    pub config: AgentBridgeConfig,
    /// Working directory for harness processes.
    pub vault_root: PathBuf,
    /// Engram's MCP endpoint, offered to ACP agents that accept HTTP MCP servers.
    pub mcp: Option<McpEndpoint>,
    /// Fixed harness search dirs. `None` resolves the login shell's `PATH` plus common dirs.
    pub search_dirs: Option<Vec<PathBuf>>,
    /// T3 Code MCP URL used when `config.t3_code_mcp_url` is unset.
    pub t3_url_fallback: Option<String>,
}

impl BridgeOptions {
    /// Options with nothing read from the environment (deterministic, for tests).
    pub fn new(config: AgentBridgeConfig, vault_root: impl Into<PathBuf>) -> Self {
        Self {
            config,
            vault_root: vault_root.into(),
            mcp: None,
            search_dirs: None,
            t3_url_fallback: None,
        }
    }

    /// [`BridgeOptions::new`] plus [`T3_MCP_URL_ENV`] and [`SEARCH_PATH_ENV`].
    pub fn from_env(config: AgentBridgeConfig, vault_root: impl Into<PathBuf>) -> Self {
        let mut opts = Self::new(config, vault_root);
        opts.t3_url_fallback = std::env::var(T3_MCP_URL_ENV)
            .ok()
            .filter(|s| !s.trim().is_empty());
        opts.search_dirs = std::env::var_os(SEARCH_PATH_ENV)
            .filter(|s| !s.is_empty())
            .map(|s| {
                std::env::split_paths(&s)
                    .filter(|d| !d.as_os_str().is_empty())
                    .collect()
            });
        opts
    }
}

pub struct AgentBridge {
    config: std::sync::RwLock<AgentBridgeConfig>,
    vault_root: PathBuf,
    mcp: Option<McpEndpoint>,
    fixed_dirs: Option<Vec<PathBuf>>,
    t3_url_fallback: Option<String>,
    dirs: RwLock<Option<Vec<PathBuf>>>,
    cache: RwLock<Option<Vec<HarnessStatus>>>,
    /// One probe at a time, so concurrent `status()` calls share a result.
    probe_lock: Mutex<()>,
    backends: HashMap<HarnessProtocol, Arc<dyn AskBackend>>,
}

impl AgentBridge {
    pub fn new(opts: BridgeOptions) -> Self {
        let mut backends: HashMap<HarnessProtocol, Arc<dyn AskBackend>> = HashMap::new();
        backends.insert(HarnessProtocol::Acp, Arc::new(AcpDriver));
        backends.insert(HarnessProtocol::ClaudeCli, Arc::new(ClaudeCliDriver));
        backends.insert(HarnessProtocol::CodexCli, Arc::new(CodexCliDriver));
        Self {
            config: std::sync::RwLock::new(opts.config),
            vault_root: opts.vault_root,
            mcp: opts.mcp,
            fixed_dirs: opts.search_dirs,
            t3_url_fallback: opts.t3_url_fallback,
            dirs: RwLock::new(None),
            cache: RwLock::new(None),
            probe_lock: Mutex::new(()),
            backends,
        }
    }

    /// Replace the driver for one protocol (tests, or a custom driver).
    pub fn with_backend(mut self, protocol: HarnessProtocol, backend: Arc<dyn AskBackend>) -> Self {
        self.backends.insert(protocol, backend);
        self
    }

    pub fn config(&self) -> AgentBridgeConfig {
        self.config
            .read()
            .unwrap_or_else(|p| p.into_inner())
            .clone()
    }

    /// Use new `[agent_bridge]` settings (e.g. after `engram.toml` changed). Drops the cached
    /// probe status whenever `t3_code_mcp_url` changes so stale T3 readiness is never served.
    pub fn set_config(&self, config: AgentBridgeConfig) {
        let t3_changed = {
            let mut guard = self.config.write().unwrap_or_else(|p| p.into_inner());
            let changed = guard.t3_code_mcp_url != config.t3_code_mcp_url;
            *guard = config;
            changed
        };
        if t3_changed {
            if let Ok(mut cache) = self.cache.try_write() {
                *cache = None;
            }
        }
    }

    /// The T3 Code MCP URL: `engram.toml` first, then the environment.
    pub fn t3_url(&self) -> Option<String> {
        self.config()
            .t3_code_mcp_url
            .filter(|s| !s.trim().is_empty())
            .or_else(|| self.t3_url_fallback.clone())
    }

    fn probe_timeout(&self) -> Duration {
        Duration::from_secs(self.config().probe_timeout_secs.max(1))
    }

    fn ask_timeout(&self) -> Duration {
        Duration::from_secs(self.config().ask_timeout_secs.max(1))
    }

    async fn search_dirs(&self) -> Vec<PathBuf> {
        if let Some(fixed) = &self.fixed_dirs {
            return fixed.clone();
        }
        if let Some(dirs) = self.dirs.read().await.clone() {
            return dirs;
        }
        let dirs = path::resolve_search_dirs().await;
        *self.dirs.write().await = Some(dirs.clone());
        dirs
    }

    async fn probe(&self) -> Vec<HarnessStatus> {
        let dirs = self.search_dirs().await;
        let path_env = path::child_path_env(&dirs);
        let t3_url = self.t3_url();
        let env = probe::ProbeEnv {
            dirs: &dirs,
            path_env: &path_env,
            timeout: self.probe_timeout(),
            cwd: &self.vault_root,
            t3_url: t3_url.as_deref(),
        };
        let statuses = probe::probe_all(env).await;
        *self.cache.write().await = Some(statuses.clone());
        statuses
    }

    /// Harness statuses, probing on first use and cached afterwards.
    pub async fn status(&self) -> Vec<HarnessStatus> {
        if let Some(cached) = self.cache.read().await.clone() {
            return cached;
        }
        let _probing = self.probe_lock.lock().await;
        if let Some(cached) = self.cache.read().await.clone() {
            return cached;
        }
        self.probe().await
    }

    /// Resolve the login-shell `PATH` again, drop the cache, and probe now. Call after the user
    /// installs a harness or signs in.
    pub async fn recheck(&self) -> Vec<HarnessStatus> {
        let _probing = self.probe_lock.lock().await;
        *self.dirs.write().await = None;
        *self.cache.write().await = None;
        self.probe().await
    }

    /// The harness to Ask with: `requested`, else `default_harness` if installed, else the first
    /// installed and signed-in harness, else the first installed one.
    pub async fn select_ask_harness(
        &self,
        requested: Option<&str>,
    ) -> Result<HarnessStatus, BridgeError> {
        let statuses = self.status().await;
        if let Some(id) = requested.map(str::trim).filter(|s| !s.is_empty()) {
            let h = statuses
                .iter()
                .find(|h| h.id == id)
                .ok_or_else(|| BridgeError::UnknownHarness(id.into()))?;
            if !h.supports_ask {
                return Err(BridgeError::Unsupported {
                    harness: h.name.clone(),
                    action: "answer questions",
                });
            }
            if !h.installed {
                return Err(BridgeError::NotInstalled(h.name.clone()));
            }
            return Ok(h.clone());
        }
        let usable = |h: &&HarnessStatus| h.installed && h.supports_ask && h.binary_path.is_some();
        let default = self.config().default_harness;
        statuses
            .iter()
            .filter(usable)
            .find(|h| default.as_deref() == Some(h.id.as_str()))
            .or_else(|| {
                statuses
                    .iter()
                    .filter(usable)
                    .find(|h| h.auth_state == HarnessAuthState::Authenticated)
            })
            .or_else(|| statuses.iter().find(usable))
            .cloned()
            .ok_or(BridgeError::NoHarness("answer questions"))
    }

    /// Run `prompt` on `harness`, sending deltas and then exactly one `done` or `error` on `tx`.
    /// Stops and kills the harness as soon as `tx` is closed.
    pub async fn stream_prompt(
        &self,
        harness: &HarnessStatus,
        prompt: String,
        tx: mpsc::Sender<AskEvent>,
    ) {
        let fail = |f: AskFailure| AskEvent::Error {
            message: f.message,
            auth_required: f.auth_required,
            login_command: if f.auth_required {
                harness.login_command.clone()
            } else {
                None
            },
        };
        let event = match self.invocation(harness, prompt).await {
            Err(f) => fail(f),
            Ok((inv, backend)) => match backend.run(&inv, &tx).await {
                Ok(full_text) => AskEvent::Done {
                    full_text,
                    harness: harness.id.clone(),
                },
                Err(f) => fail(f),
            },
        };
        let _ = tx.send(event).await;
    }

    async fn invocation(
        &self,
        harness: &HarnessStatus,
        prompt: String,
    ) -> Result<(AskInvocation, Arc<dyn AskBackend>), AskFailure> {
        let backend = self
            .backends
            .get(&harness.protocol)
            .cloned()
            .ok_or_else(|| AskFailure::new(format!("{} cannot answer questions", harness.name)))?;
        let binary = harness
            .binary_path
            .as_deref()
            .map(PathBuf::from)
            .ok_or_else(|| AskFailure::new(format!("{} is not installed", harness.name)))?;
        let dirs = self.search_dirs().await;
        let inv = AskInvocation {
            harness_id: harness.id.clone(),
            binary,
            acp_args: probe::spec(&harness.id)
                .map(|s| s.acp_args.to_vec())
                .unwrap_or_default(),
            prompt,
            cwd: self.vault_root.clone(),
            path_env: path::child_path_env(&dirs),
            timeout: self.ask_timeout(),
            mcp: self.mcp.clone(),
        };
        Ok((inv, backend))
    }

    /// A short completion (names, one-line rationales) through the user's harness.
    pub async fn generate_short_text(
        &self,
        prompt: &str,
        harness: Option<&str>,
    ) -> anyhow::Result<String> {
        let h = self.select_ask_harness(harness).await?;
        let (tx, mut rx) = mpsc::channel(64);
        let collect = async {
            while let Some(ev) = rx.recv().await {
                match ev {
                    AskEvent::Done { full_text, .. } => return Ok(full_text.trim().to_string()),
                    AskEvent::Error { message, .. } => return Err(anyhow::anyhow!(message)),
                    AskEvent::Sources { .. } | AskEvent::Delta { .. } => {}
                }
            }
            Err(anyhow::anyhow!("{} ended without an answer", h.name))
        };
        let ((), text) = tokio::join!(self.stream_prompt(&h, prompt.to_string(), tx), collect);
        text
    }

    /// Hand captures to an agent. T3 Code gets a new thread over MCP; other harnesses get a
    /// prompt and a terminal command to run (`launched: false`). `handoffs_recorded` is left at 0
    /// for the caller to fill in after recording.
    pub async fn handoff(
        &self,
        req: &HandoffRequest,
        captures: &[CaptureItem],
    ) -> Result<HandoffResponse, BridgeError> {
        let prompt = build_handoff_prompt(&req.instruction, captures);
        let requested = req
            .harness
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let harness = match requested {
            Some(id) => {
                let spec = probe::spec(id).ok_or_else(|| BridgeError::UnknownHarness(id.into()))?;
                if !spec.supports_handoff {
                    return Err(BridgeError::Unsupported {
                        harness: spec.name.into(),
                        action: "take handoffs",
                    });
                }
                id.to_string()
            }
            None if self.t3_url().is_some() => T3_CODE_ID.to_string(),
            None => self.default_handoff_harness().await?,
        };

        if harness == T3_CODE_ID {
            let raw = self.t3_url().ok_or(BridgeError::T3NotConfigured)?;
            let url = validate_mcp_url(&raw).map_err(|e| BridgeError::InvalidUrl(e.to_string()))?;
            let mut client =
                T3McpClient::new(url).map_err(|e| BridgeError::Upstream(format!("{e:#}")))?;
            let thread = client
                .create_thread(
                    &handoff::handoff_title(&req.instruction),
                    &prompt,
                    req.project_id.as_deref(),
                )
                .await
                .map_err(|e| BridgeError::Upstream(format!("{e:#}")))?;
            return Ok(HandoffResponse {
                harness,
                thread_id: thread.thread_id,
                thread_url: thread.thread_url,
                launched: true,
                prompt,
                launch_command: None,
                handoffs_recorded: 0,
            });
        }

        let status = self.status().await;
        let h = status
            .iter()
            .find(|h| h.id == harness)
            .ok_or_else(|| BridgeError::UnknownHarness(harness.clone()))?;
        if !h.installed {
            return Err(BridgeError::NotInstalled(h.name.clone()));
        }
        Ok(HandoffResponse {
            launch_command: launch_command_with_binary(&harness, h.binary_path.as_deref(), &prompt),
            harness,
            thread_id: None,
            thread_url: None,
            launched: false,
            prompt,
            handoffs_recorded: 0,
        })
    }

    async fn default_handoff_harness(&self) -> Result<String, BridgeError> {
        let statuses = self.status().await;
        let usable = |h: &&HarnessStatus| h.installed && h.supports_handoff && h.id != T3_CODE_ID;
        let default = self.config().default_harness;
        statuses
            .iter()
            .filter(usable)
            .find(|h| default.as_deref() == Some(h.id.as_str()))
            .or_else(|| {
                statuses
                    .iter()
                    .filter(usable)
                    .find(|h| h.auth_state == HarnessAuthState::Authenticated)
            })
            .or_else(|| statuses.iter().find(usable))
            .map(|h| h.id.clone())
            .ok_or(BridgeError::NoHarness("take handoffs"))
    }
}

#[cfg(test)]
mod tests;
