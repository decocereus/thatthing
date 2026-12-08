use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Built-in and custom harness identifiers.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum HarnessId {
    ClaudeCode,
    ClaudeDesktop,
    Cursor,
    Windsurf,
    Codex,
    #[serde(rename = "opencode", alias = "open-code")]
    OpenCode,
    Antigravity,
    Custom(String),
}

impl HarnessId {
    pub fn as_str(&self) -> &str {
        match self {
            HarnessId::ClaudeCode => "claude-code",
            HarnessId::ClaudeDesktop => "claude-desktop",
            HarnessId::Cursor => "cursor",
            HarnessId::Windsurf => "windsurf",
            HarnessId::Codex => "codex",
            HarnessId::OpenCode => "opencode",
            HarnessId::Antigravity => "antigravity",
            HarnessId::Custom(s) => s.as_str(),
        }
    }

    pub fn display_name(&self) -> &str {
        match self {
            HarnessId::ClaudeCode => "Claude Code",
            HarnessId::ClaudeDesktop => "Claude Desktop",
            HarnessId::Cursor => "Cursor",
            HarnessId::Windsurf => "Windsurf",
            HarnessId::Codex => "Codex",
            HarnessId::OpenCode => "OpenCode",
            HarnessId::Antigravity => "Antigravity",
            HarnessId::Custom(s) => s.as_str(),
        }
    }

    pub fn parse(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "claude" | "claude-code" | "claudecode" => HarnessId::ClaudeCode,
            "claude-desktop" | "claudedesktop" | "claude-app" => HarnessId::ClaudeDesktop,
            "cursor" => HarnessId::Cursor,
            "windsurf" | "codeium" => HarnessId::Windsurf,
            "codex" => HarnessId::Codex,
            "opencode" | "open-code" => HarnessId::OpenCode,
            "antigravity" | "gemini" => HarnessId::Antigravity,
            other => HarnessId::Custom(other.to_string()),
        }
    }

    /// All built-in harnesses Engram can connect its MCP server to.
    pub fn builtins() -> Vec<HarnessId> {
        vec![
            HarnessId::ClaudeDesktop,
            HarnessId::ClaudeCode,
            HarnessId::Cursor,
            HarnessId::Codex,
            HarnessId::Windsurf,
            HarnessId::OpenCode,
            HarnessId::Antigravity,
        ]
    }
}

impl std::fmt::Display for HarnessId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// How an entry is linked into a harness directory.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LinkKind {
    Symlink { target: String },
    Directory,
    File,
    BrokenSymlink { target: String },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DiscoveredSkill {
    pub name: String,
    pub path: String,
    pub kind: LinkKind,
    /// Canonical parent source root if symlinked to an external repo (e.g. agent-toolkit).
    pub source_root: Option<String>,
    pub has_skill_md: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DiscoveredRules {
    pub path: String,
    pub exists: bool,
    pub kind: Option<LinkKind>,
    pub content_hash: Option<String>,
    pub size_bytes: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "transport", rename_all = "snake_case")]
pub enum McpTransport {
    Stdio {
        command: String,
        #[serde(default)]
        args: Vec<String>,
        #[serde(default)]
        cwd: Option<String>,
        /// Environment variables with sensitive values scrubbed to `${SECRET:...}` placeholders.
        #[serde(default)]
        env: BTreeMap<String, String>,
    },
    Http {
        url: String,
        #[serde(default)]
        headers: BTreeMap<String, String>,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct McpServerDef {
    pub name: String,
    pub transport: McpTransport,
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default)]
    pub source_file: Option<String>,
    /// Names of fields that looked like secrets and were scrubbed.
    #[serde(default)]
    pub scrubbed_secrets: Vec<String>,
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HarnessReport {
    pub id: HarnessId,
    pub display_name: String,
    pub detected: bool,
    pub root_dir: String,
    pub rules: Option<DiscoveredRules>,
    pub skills: Vec<DiscoveredSkill>,
    pub mcps: Vec<McpServerDef>,
    pub plugins: Vec<String>,
    pub warnings: Vec<String>,
    /// True when an MCP server named `engram` is configured in this harness.
    #[serde(default)]
    pub engram_connected: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DetectedSourceMount {
    pub path: String,
    pub kind: String,
    pub skill_count: usize,
    pub referenced_by: Vec<HarnessId>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DriftItem {
    pub category: String, // "rules" | "skill" | "mcp"
    pub name: String,
    pub present_in: Vec<HarnessId>,
    pub missing_in: Vec<HarnessId>,
    pub detail: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ScanReport {
    pub scanned_at: DateTime<Utc>,
    pub harnesses: Vec<HarnessReport>,
    pub detected_sources: Vec<DetectedSourceMount>,
    pub shared_agents_skills_count: usize,
    pub drift: Vec<DriftItem>,
}

/// Top-level Engram vault configuration (`engram.toml`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EngramConfig {
    pub version: u32,
    pub vault_dir: String,
    #[serde(default)]
    pub device_id: String,
    #[serde(default)]
    pub device_name: String,
    #[serde(default)]
    pub spaces: Vec<SpaceDef>,
    #[serde(default)]
    pub sources: Vec<SourceMountConfig>,
    #[serde(default)]
    pub harnesses: BTreeMap<String, HarnessConfig>,
    #[serde(default)]
    pub classifier: ClassifierConfig,
    /// Decisions API routing (space, group, image category, tags, links) after save.
    #[serde(default)]
    pub decisions: DecisionsConfig,
    #[serde(default)]
    pub sync: SyncConfig,
    /// On-device / OpenAI-compatible semantic embeddings for hybrid search.
    #[serde(default)]
    pub embeddings: EmbeddingConfig,
    /// Optional bearer token required by the daemon's Streamable HTTP `/mcp` endpoint (for remote/tunneled MCP clients like Grok Bot).
    #[serde(default)]
    pub mcp_http_token: Option<String>,
    /// Bring-your-own-subscription agent bridge (local Claude Code / Codex / ACP CLIs, T3 Code).
    #[serde(default)]
    pub agent_bridge: AgentBridgeConfig,
}

/// `[agent_bridge]` in `engram.toml`. Holds no secrets: each harness keeps its own login.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AgentBridgeConfig {
    /// Harness id used for Ask when the request names none, e.g. `claude` or `codex`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub default_harness: Option<String>,
    /// T3 Code MCP endpoint for handoffs, e.g. `http://127.0.0.1:3773/mcp`.
    /// `ENGRAM_T3_MCP_URL` is used when this is unset.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub t3_code_mcp_url: Option<String>,
    /// Longest an Ask may run before the harness process is killed.
    pub ask_timeout_secs: u64,
    /// Longest one harness install/auth probe may run.
    pub probe_timeout_secs: u64,
}

impl Default for AgentBridgeConfig {
    fn default() -> Self {
        Self {
            default_harness: None,
            t3_code_mcp_url: None,
            ask_timeout_secs: 120,
            probe_timeout_secs: 5,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SpaceDef {
    pub slug: String,
    pub name: String,
    pub description: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SourceMountConfig {
    pub name: String,
    pub path: String,
    #[serde(default = "default_mount_kind")]
    pub kind: String, // "skills_repo" | "obsidian_vault" | "folder"
    #[serde(default = "default_true")]
    pub enabled: bool,
}

fn default_mount_kind() -> String {
    "skills_repo".to_string()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HarnessConfig {
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default)]
    pub sync_rules: bool,
    #[serde(default)]
    pub sync_skills: bool,
    #[serde(default)]
    pub sync_mcps: bool,
    /// Optional explicit allowlist of skills for this harness; empty means all managed skills.
    #[serde(default)]
    pub enabled_skills: Vec<String>,
    /// Optional explicit denylist of skills for this harness.
    #[serde(default)]
    pub disabled_skills: Vec<String>,
    /// Optional custom root override.
    #[serde(default)]
    pub root_override: Option<String>,
}

impl Default for HarnessConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            sync_rules: true,
            sync_skills: true,
            sync_mcps: true,
            enabled_skills: Vec::new(),
            disabled_skills: Vec::new(),
            root_override: None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ClassifierConfig {
    /// "local" | "jev"
    #[serde(default = "default_classifier_provider")]
    pub provider: String,
    /// API base URL (e.g. https://api.typesafe.ai/v1/systemone or https://openrouter.ai/api/v1)
    #[serde(default = "default_jev_endpoint")]
    pub endpoint: String,
    /// Model slug (e.g. typesafe/jev-router)
    #[serde(default = "default_jev_model")]
    pub model: String,
    /// Environment variable name holding the API key (never store raw keys in config).
    #[serde(default = "default_jev_key_env")]
    pub api_key_env: String,
    /// Confidence threshold for auto-filing out of inbox.
    #[serde(default = "default_confidence_threshold")]
    pub confidence_threshold: f32,
}

fn default_classifier_provider() -> String {
    "local".to_string()
}
fn default_jev_endpoint() -> String {
    "https://api.typesafe.ai/v1/systemone".to_string()
}
fn default_jev_model() -> String {
    "typesafe/jev-router".to_string()
}
fn default_jev_key_env() -> String {
    "TYPESAFE_API_KEY".to_string()
}
fn default_confidence_threshold() -> f32 {
    0.75
}

impl Default for ClassifierConfig {
    fn default() -> Self {
        Self {
            provider: default_classifier_provider(),
            endpoint: default_jev_endpoint(),
            model: default_jev_model(),
            api_key_env: default_jev_key_env(),
            confidence_threshold: default_confidence_threshold(),
        }
    }
}

/// Decisions API settings (`[decisions]` in `engram.toml`).
///
/// One structured call per capture picks its space, sub-group and image category, adds
/// behavioral tags and proposes links. API keys are read from the environment variable named
/// by `api_key_env`; they are never stored here.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DecisionsConfig {
    /// `auto` (Gemini Decisions if `GEMINI_API_KEY` is set, else Jev if `TYPESAFE_API_KEY` is
    /// set, else local), `local`, `gemini-decisions`, `jev`, or `custom` (BYO endpoint).
    #[serde(default = "default_decisions_provider")]
    pub provider: String,
    /// `http(s)` endpoint override. Required for `custom`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub endpoint: Option<String>,
    /// Model override (`gemini-decision-1`, `typesafe/jev-router`, ...).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// Name of the environment variable holding the API key.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_key_env: Option<String>,
    /// Minimum calibrated confidence to file out of `inbox` or set a group / media category.
    #[serde(default = "default_decisions_confidence")]
    pub confidence_threshold: f32,
    /// Minimum calibrated probability to create an `auto` link.
    #[serde(default = "default_decisions_link_threshold")]
    pub link_threshold: f32,
}

fn default_decisions_provider() -> String {
    "auto".to_string()
}
fn default_decisions_confidence() -> f32 {
    0.70
}
fn default_decisions_link_threshold() -> f32 {
    0.72
}

impl Default for DecisionsConfig {
    fn default() -> Self {
        Self {
            provider: default_decisions_provider(),
            endpoint: None,
            model: None,
            api_key_env: None,
            confidence_threshold: default_decisions_confidence(),
            link_threshold: default_decisions_link_threshold(),
        }
    }
}

/// Semantic embedding settings (`[embeddings]` in `engram.toml`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EmbeddingConfig {
    /// `auto` (Apple `NLContextualEmbedding` on macOS 14+ when its assets are installed, else off),
    /// `apple`, `openai` (any OpenAI-compatible `/v1/embeddings`: Ollama, LM Studio, OpenAI) or `none`.
    #[serde(default = "default_embedding_provider")]
    pub provider: String,
    /// Embeddings URL for the `openai` provider.
    #[serde(default = "default_embedding_endpoint")]
    pub endpoint: String,
    /// Model name for the `openai` provider. The Apple provider reports its own model id.
    #[serde(default = "default_embedding_model")]
    pub model: String,
    /// Optional environment variable holding a bearer key (never store raw keys in config).
    #[serde(default)]
    pub api_key_env: String,
}

fn default_embedding_provider() -> String {
    "auto".to_string()
}
fn default_embedding_endpoint() -> String {
    "http://127.0.0.1:11434/v1/embeddings".to_string()
}
fn default_embedding_model() -> String {
    "nomic-embed-text".to_string()
}

impl Default for EmbeddingConfig {
    fn default() -> Self {
        Self {
            provider: default_embedding_provider(),
            endpoint: default_embedding_endpoint(),
            model: default_embedding_model(),
            api_key_env: String::new(),
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SyncConfig {
    pub enabled: bool,
    pub server_url: Option<String>,
    pub vault_id: Option<String>,
    pub auth_token: Option<String>,
    /// Base64 salt used with user passphrase to derive E2EE vault key.
    pub key_salt_b64: Option<String>,
    #[serde(default = "default_poll_secs")]
    pub poll_interval_secs: u64,
}

fn default_poll_secs() -> u64 {
    15
}

/// Capture type auto-detected from URL/content.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CaptureType {
    Video,
    Tweet,
    Article,
    Link,
    Note,
    Screenshot,
}

impl CaptureType {
    pub fn as_str(&self) -> &'static str {
        match self {
            CaptureType::Video => "video",
            CaptureType::Tweet => "tweet",
            CaptureType::Article => "article",
            CaptureType::Link => "link",
            CaptureType::Note => "note",
            CaptureType::Screenshot => "screenshot",
        }
    }

    pub fn parse(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "video" => CaptureType::Video,
            "tweet" | "post" | "x" => CaptureType::Tweet,
            "article" | "essay" | "longform" => CaptureType::Article,
            "link" | "url" => CaptureType::Link,
            "screenshot" | "image" => CaptureType::Screenshot,
            _ => CaptureType::Note,
        }
    }
}

/// YAML frontmatter stored at top of every capture markdown file.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CaptureFrontmatter {
    pub id: String,
    #[serde(rename = "type")]
    pub capture_type: CaptureType,
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub author: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attachment_path: Option<String>,
    pub captured_at: DateTime<Utc>,
    pub space: String,
    pub intent: String,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub confidence: f32,
    #[serde(default = "default_status_active")]
    pub status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub domain: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thumbnail_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_secs: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub word_count: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    #[serde(default)]
    pub pinned: bool,
    /// Background URL enrichment state: `pending`, `done` or `failed`.
    /// `None` for captures that never had background enrichment.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enrichment_status: Option<String>,
    /// Slash-delimited nested group inside `space`, e.g. `storytelling/hooks`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group: Option<String>,
    /// What the saved thing looks like: `ui-design`, `code`, `tweet`, `diagram`, `slide`, …
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub media_category: Option<String>,
    /// Outgoing links to other captures or spaces.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub links: Vec<CaptureLink>,
    /// Agent threads this capture was handed off to.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub handoffs: Vec<CaptureHandoff>,
}

fn default_status_active() -> String {
    "active".to_string()
}

/// What a [`CaptureLink`] points at.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LinkTargetKind {
    #[default]
    Capture,
    Space,
}

impl LinkTargetKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Capture => "capture",
            Self::Space => "space",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "capture" | "item" => Some(Self::Capture),
            "space" | "area" => Some(Self::Space),
            _ => None,
        }
    }
}

/// Who made a link. Higher ranks win: `user` > `agent` > `auto`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LinkSource {
    /// Found by Engram (embedding similarity). Never overwrites `agent` or `user` links.
    Auto,
    /// Made by an AI agent over MCP. Never overwritten by `auto` links.
    Agent,
    /// Made by the user. Only the user can change it.
    #[default]
    User,
}

impl LinkSource {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Agent => "agent",
            Self::User => "user",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "auto" => Some(Self::Auto),
            "agent" | "mcp" => Some(Self::Agent),
            "user" | "manual" => Some(Self::User),
            _ => None,
        }
    }

    /// Precedence used when two links to the same target meet.
    pub fn rank(self) -> u8 {
        match self {
            Self::Auto => 0,
            Self::Agent => 1,
            Self::User => 2,
        }
    }
}

fn default_link_weight() -> f32 {
    1.0
}

/// An edge from one capture to another capture or to a space.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CaptureLink {
    /// Capture ID or space slug.
    pub target: String,
    #[serde(default)]
    pub target_kind: LinkTargetKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(default)]
    pub source: LinkSource,
    /// Strength in `[0, 1]` (cosine similarity for `auto` links).
    #[serde(default = "default_link_weight")]
    pub weight: f32,
}

/// A record that a capture was sent to an agent thread.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CaptureHandoff {
    pub harness: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thread_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thread_url: Option<String>,
    pub started_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CaptureItem {
    pub frontmatter: CaptureFrontmatter,
    pub body: String,
    pub rel_path: String,
}

/// Compact search hit returned to CLI, Mac app, and MCP `brain_search` (~35 tokens/item).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SearchHit {
    pub id: String,
    #[serde(rename = "type")]
    pub capture_type: CaptureType,
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub author: Option<String>,
    pub space: String,
    pub intent: String,
    pub tags: Vec<String>,
    pub source_url: Option<String>,
    pub captured_at: DateTime<Utc>,
    pub confidence: f32,
    pub status: String,
    pub score: f64,
    pub snippet: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub domain: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thumbnail_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_secs: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub word_count: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attachment_path: Option<String>,
    #[serde(default)]
    pub pinned: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enrichment_status: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub media_category: Option<String>,
    /// Links touching this capture (outgoing + incoming); `None` when there are none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub link_count: Option<usize>,
    /// Times this capture was opened (app + agents); `None` when never.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub access_count: Option<u64>,
    /// Times an agent read this capture over MCP; `None` when never.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_reads: Option<u64>,
    /// The agent that read this capture last; `None` when no agent has.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_agent: Option<String>,
}

/// Local usage telemetry for one capture, as served by `GET /api/activity`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ActivityRow {
    pub capture_id: String,
    pub access_count: u64,
    pub agent_reads: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_accessed_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_agent: Option<String>,
    /// Per-agent read counts for this capture (`agent_name -> reads`).
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub agent_counts: std::collections::BTreeMap<String, u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SpaceCount {
    pub slug: String,
    pub name: String,
    pub description: String,
    pub count: usize,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct CaptureRequest {
    pub content: String,
    pub intent: String,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub author: Option<String>,
    #[serde(default)]
    pub source_url: Option<String>,
    #[serde(default)]
    pub space: Option<String>,
    #[serde(default, alias = "type")]
    pub capture_type: Option<CaptureType>,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub attachment_path: Option<String>,
    #[serde(default)]
    pub thumbnail_url: Option<String>,
    #[serde(default)]
    pub duration_secs: Option<u64>,
    #[serde(default)]
    pub summary: Option<String>,
    /// Inline attachment bytes (e.g. a pasted screenshot), base64-encoded.
    #[serde(default)]
    pub attachment_base64: Option<String>,
    /// File extension for `attachment_base64` (png, jpg, jpeg, webp, gif, pdf).
    #[serde(default)]
    pub attachment_ext: Option<String>,
    /// Skip network enrichment (the client already enriched, or wants an instant save).
    #[serde(default)]
    pub skip_enrich: bool,
    /// Save without waiting for network enrichment; the daemon enriches in the background.
    #[serde(default)]
    pub async_enrich: bool,
    /// Text the client read out of the attached image (on-device OCR). Saved in the body
    /// under a `## Text in Image` section so search and agents can read it.
    #[serde(default)]
    pub ocr_text: Option<String>,
    /// Nested group path inside the space (`storytelling/hooks`).
    #[serde(default)]
    pub group: Option<String>,
    #[serde(default)]
    pub media_category: Option<String>,
    #[serde(default)]
    pub links: Vec<CaptureLink>,
}

// ============================================================================
// Brain graph (`GET /api/brain/graph`): a UI-agnostic 3D layout of spaces, groups and captures
// ============================================================================

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BrainNodeKind {
    Space,
    Group,
    Capture,
}

/// One node with a deterministic position. Coordinates are in `[-1, 1]`; `x`/`y` form the
/// zoomed plane and `z` is depth. Space nodes have ids `space:<slug>`, group nodes
/// `group:<slug>/<path>`, capture nodes the capture id. A space or group id is also the
/// `root` that zooms into it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BrainNode {
    pub id: String,
    pub kind: BrainNodeKind,
    pub label: String,
    pub space: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub capture_type: Option<CaptureType>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub media_category: Option<String>,
    pub x: f32,
    pub y: f32,
    pub z: f32,
    /// How established this node is, in `[0, 1]`; grows with reads, agent reads and links.
    pub maturity: f32,
    /// Captures this node stands for (1 for a capture).
    pub item_count: usize,
    pub access_count: u64,
    pub agent_reads: u64,
    pub link_count: usize,
    /// Zooming in shows more (sub-groups or captures).
    pub has_children: bool,
    /// Distinct groups inside a space node (0 on group and capture nodes).
    #[serde(default, skip_serializing_if = "is_zero_usize")]
    pub group_count: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub intent: Option<String>,
}

/// A link between two nodes of the view. At zoomed levels a `target` of `space:<slug>` that is
/// not a node resolves to the [`CrossAreaAnchor`] for that space.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BrainEdge {
    pub source: String,
    pub target: String,
    pub target_kind: LinkTargetKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    pub link_source: LinkSource,
    pub weight: f32,
    /// The two ends live in different spaces.
    pub cross_area: bool,
}

/// Where to draw a line toward an area outside the zoomed view (just past the `[-1, 1]` edge,
/// in the direction that area sits in the whole-brain view).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CrossAreaAnchor {
    pub space: String,
    pub label: String,
    pub x: f32,
    pub y: f32,
    pub z: f32,
    pub edge_count: usize,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BrainBreadcrumb {
    pub root: String,
    pub label: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BrainGraph {
    /// `brain`, `space:<slug>` or `group:<slug>/<path>`.
    pub root: String,
    pub breadcrumbs: Vec<BrainBreadcrumb>,
    pub total_captures: usize,
    pub total_links: usize,
    /// `seed` (<15 captures), `sprouting` (<100), `forming` (<500) or `dense`.
    pub growth_stage: String,
    pub nodes: Vec<BrainNode>,
    pub edges: Vec<BrainEdge>,
    #[serde(default)]
    pub cross_area_anchors: Vec<CrossAreaAnchor>,
}

/// A capture related to another one, by explicit link and/or embedding similarity.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RelatedHit {
    pub hit: SearchHit,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub similarity: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub explicit_link: Option<CaptureLink>,
}

/// Lightweight link preview request used by the capture sheet before saving.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PreviewRequest {
    pub url: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PreviewResponse {
    pub url: String,
    #[serde(alias = "type")]
    pub capture_type: CaptureType,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub author: Option<String>,
    #[serde(default)]
    pub domain: Option<String>,
    #[serde(default)]
    pub thumbnail_url: Option<String>,
    #[serde(default)]
    pub duration_secs: Option<u64>,
    #[serde(default)]
    pub summary: Option<String>,
    /// ID of an existing capture with the same normalized URL, if any.
    #[serde(default)]
    pub already_saved_id: Option<String>,
    pub suggested_space: String,
}

// ============================================================================
// Sync API Protocol (shared between `engram-sync` client and `engram-server`)
// ============================================================================

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RegisterDeviceRequest {
    pub device_id: String,
    pub device_name: String,
    pub vault_id: String,
    pub key_salt_b64: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RegisterDeviceResponse {
    pub auth_token: String,
    pub vault_id: String,
    pub key_salt_b64: String,
    pub latest_rev: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SyncEntryMeta {
    pub rel_path: String,
    pub rev: i64,
    pub blob_key: String,
    pub ciphertext_hash: String,
    pub plaintext_hash: String,
    pub size_bytes: u64,
    pub deleted: bool,
    pub device_id: String,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PullChangesResponse {
    pub latest_rev: i64,
    pub entries: Vec<SyncEntryMeta>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PushCommitRequest {
    pub rel_path: String,
    pub base_rev: i64,
    pub blob_key: String,
    pub ciphertext_hash: String,
    pub plaintext_hash: String,
    pub size_bytes: u64,
    pub deleted: bool,
    pub device_id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum PushCommitResponse {
    Committed { entry: SyncEntryMeta },
    Conflict { server_entry: SyncEntryMeta },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UploadUrlRequest {
    pub blob_key: String,
    pub size_bytes: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BlobUrlResponse {
    pub url: String,
    pub method: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SyncStatusSummary {
    pub enabled: bool,
    pub server_url: Option<String>,
    pub vault_id: Option<String>,
    pub last_synced_rev: i64,
    pub last_sync_at: Option<DateTime<Utc>>,
    pub pending_changes: usize,
    pub conflicts: Vec<String>,
}

/// Daemon status payload exposed to the SwiftUI Mac app & CLI.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DaemonStatus {
    pub version: String,
    pub vault_dir: String,
    pub device_id: String,
    pub device_name: String,
    pub capture_count: usize,
    pub space_counts: Vec<SpaceCount>,
    pub sync: SyncStatusSummary,
    #[serde(default)]
    pub pinned_count: usize,
    #[serde(default)]
    pub type_counts: BTreeMap<String, usize>,
    /// Active semantic embedding model, when one is loaded.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub embedding_model: Option<String>,
    /// Captures with a current embedding for `embedding_model`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub embedded_count: Option<usize>,
    /// Active Decisions provider: `gemini-decisions`, `jev`, `custom` or `local`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decisions_provider: Option<String>,
}

/// What changed in the vault, as broadcast on the daemon's `GET /api/events` stream.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DaemonEventKind {
    /// First event on every stream; `revision` is the daemon's current event revision.
    Connected,
    CaptureCreated,
    CaptureUpdated,
    CaptureEnriched,
    CaptureDeleted,
    SpacesChanged,
    ProfileChanged,
    /// The client may have missed events and should refresh everything.
    VaultReindexed,
    Synced,
    /// An agent read a capture over MCP; `id` is the capture and `agent` names the agent.
    #[serde(rename = "agent_read")]
    AgentRead,
}

impl DaemonEventKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Connected => "connected",
            Self::CaptureCreated => "capture_created",
            Self::CaptureUpdated => "capture_updated",
            Self::CaptureEnriched => "capture_enriched",
            Self::CaptureDeleted => "capture_deleted",
            Self::SpacesChanged => "spaces_changed",
            Self::ProfileChanged => "profile_changed",
            Self::VaultReindexed => "vault_reindexed",
            Self::Synced => "synced",
            Self::AgentRead => "agent_read",
        }
    }
}

/// One server-sent event. `revision` increases by one for every change the daemon broadcasts.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DaemonEvent {
    pub kind: DaemonEventKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    /// The agent behind an `agent_read` event; `None` for every other kind.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<String>,
    pub revision: u64,
}

fn is_zero_usize(n: &usize) -> bool {
    *n == 0
}

// ============================================================================
// Agent bridge (BYOS Ask + handoff) and in-app sync onboarding
// ============================================================================

/// How Engram talks to a harness.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HarnessProtocol {
    /// Agent Client Protocol: JSON-RPC 2.0 over the agent's stdio.
    Acp,
    /// `claude -p --output-format stream-json`.
    ClaudeCli,
    /// `codex exec --json`.
    CodexCli,
    /// T3 Code's MCP endpoint (handoff only).
    T3Mcp,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HarnessAuthState {
    Authenticated,
    Unauthenticated,
    Unknown,
}

/// One local harness as found by the agent bridge's probe.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HarnessStatus {
    pub id: String,
    pub name: String,
    pub installed: bool,
    pub binary_path: Option<String>,
    pub version: Option<String>,
    pub protocol: HarnessProtocol,
    pub auth_state: HarnessAuthState,
    pub auth_detail: Option<String>,
    /// Command the user runs in a terminal to sign in, e.g. `claude auth login`.
    pub login_command: Option<String>,
    pub supports_ask: bool,
    pub supports_handoff: bool,
}

/// `POST /api/ask` body.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct AskRequest {
    pub query: String,
    #[serde(default)]
    pub harness: Option<String>,
    #[serde(default)]
    pub space: Option<String>,
    #[serde(default)]
    pub limit: Option<usize>,
    /// Ground the answer on these captures (ids or unique prefixes) instead of a search.
    #[serde(default)]
    pub capture_ids: Option<Vec<String>>,
}

/// One server-sent event of `POST /api/ask`. The SSE event name equals `type`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum AskEvent {
    Sources {
        hits: Vec<SearchHit>,
        harness: String,
        protocol: HarnessProtocol,
    },
    Delta {
        text: String,
    },
    Done {
        full_text: String,
        harness: String,
    },
    Error {
        message: String,
        auth_required: bool,
        login_command: Option<String>,
    },
}

impl AskEvent {
    pub fn event_name(&self) -> &'static str {
        match self {
            Self::Sources { .. } => "sources",
            Self::Delta { .. } => "delta",
            Self::Done { .. } => "done",
            Self::Error { .. } => "error",
        }
    }
}

/// `POST /api/handoff` body.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct HandoffRequest {
    pub capture_ids: Vec<String>,
    pub instruction: String,
    #[serde(default)]
    pub harness: Option<String>,
    /// T3 Code project to create the thread in.
    #[serde(default)]
    pub project_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HandoffResponse {
    pub harness: String,
    pub thread_id: Option<String>,
    pub thread_url: Option<String>,
    /// `true` when a thread was started; `false` when the caller should run `launch_command`.
    pub launched: bool,
    pub prompt: String,
    pub launch_command: Option<String>,
    pub handoffs_recorded: usize,
}

/// `POST /api/sync/register` body. The passphrase only unlocks the vault key in memory.
#[derive(Clone, Default, Serialize, Deserialize)]
pub struct SyncRegisterRequest {
    pub server_url: String,
    #[serde(default)]
    pub vault_id: Option<String>,
    pub passphrase: String,
}

impl std::fmt::Debug for SyncRegisterRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SyncRegisterRequest")
            .field("server_url", &self.server_url)
            .field("vault_id", &self.vault_id)
            .field("passphrase", &"[redacted]")
            .finish()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SyncRegisterResponse {
    pub vault_id: String,
    pub device_id: String,
    pub server_url: String,
    pub synced: bool,
    pub latest_rev: Option<i64>,
    pub warning: Option<String>,
}

/// `POST /api/classify/preview` body: the Quick Capture text typed so far.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ClassifyPreviewRequest {
    #[serde(default)]
    pub content: String,
    #[serde(default)]
    pub intent: String,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub source_url: Option<String>,
    #[serde(default)]
    pub capture_type: Option<CaptureType>,
    #[serde(default)]
    pub ocr_text: Option<String>,
}

/// Instant, offline guess at where a capture will land, for the live area badge.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ClassifyPreviewResponse {
    /// Space slug, `inbox` when nothing matched well enough.
    pub space: String,
    pub space_name: String,
    pub confidence: f32,
    /// An existing sub-group of `space` named in the text.
    pub group: Option<String>,
    /// `#hashtags` from the text plus the local classifier's tags.
    pub tags: Vec<String>,
    /// Why this space (or group) was picked, for a tooltip.
    pub reason: Option<String>,
}

/// Sync settings shown in Settings. Never carries the token, salt or passphrase.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SyncSettingsSummary {
    pub enabled: bool,
    pub server_url: Option<String>,
    pub vault_id: Option<String>,
    /// Whether this device's sync token is in the macOS Keychain (not `engram.toml`).
    pub token_in_keychain: bool,
}

/// `GET /api/config/settings`. Holds no secrets: `decisions.api_key_env` names an environment
/// variable, and tokens (`sync.auth_token`, `mcp_http_token`) are never included.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SettingsResponse {
    pub decisions: DecisionsConfig,
    /// The engine the daemon is using now (`local`, `gemini-decisions`, `jev`, `custom`).
    pub active_decisions_provider: String,
    pub agent_bridge: AgentBridgeConfig,
    pub sync: SyncSettingsSummary,
}

/// Distinguishes a missing field (`None`) from an explicit `null` (`Some(None)`).
fn explicit_null<'de, D, T>(d: D) -> Result<Option<Option<T>>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de>,
{
    Option::<T>::deserialize(d).map(Some)
}

/// `PATCH /api/config/decisions`. Missing fields stay as they are; `null` or `""` clears an
/// optional one.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DecisionsSettingsPatch {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    #[serde(default, deserialize_with = "explicit_null", skip_serializing_if = "Option::is_none")]
    pub endpoint: Option<Option<String>>,
    #[serde(default, deserialize_with = "explicit_null", skip_serializing_if = "Option::is_none")]
    pub model: Option<Option<String>>,
    /// Name of the environment variable holding the key, never the key itself.
    #[serde(default, deserialize_with = "explicit_null", skip_serializing_if = "Option::is_none")]
    pub api_key_env: Option<Option<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub confidence_threshold: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub link_threshold: Option<f32>,
}

/// `PATCH /api/config/agent-bridge`. Missing fields stay as they are; `null` or `""` clears an
/// optional one.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AgentBridgeSettingsPatch {
    #[serde(default, deserialize_with = "explicit_null", skip_serializing_if = "Option::is_none")]
    pub default_harness: Option<Option<String>>,
    #[serde(default, deserialize_with = "explicit_null", skip_serializing_if = "Option::is_none")]
    pub t3_code_mcp_url: Option<Option<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ask_timeout_secs: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub probe_timeout_secs: Option<u64>,
}

/// `POST /api/spaces/{slug}/auto-group` body.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct AutoGroupRequest {
    /// Report the groups without assigning any capture.
    #[serde(default)]
    pub dry_run: bool,
    /// Harness to name groups with. Default: a signed-in harness if there is one, else local names.
    #[serde(default)]
    pub harness: Option<String>,
    /// Smallest cluster that becomes a group (default 3, clamped to 2..=20).
    #[serde(default)]
    pub min_cluster_size: Option<usize>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AutoGroupCreated {
    pub group: String,
    pub capture_ids: Vec<String>,
    /// Harness id that named the group, or `local`.
    pub named_by: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AutoGroupResponse {
    pub space: String,
    pub dry_run: bool,
    pub groups_created: Vec<AutoGroupCreated>,
    /// Captures that got a group (0 on a dry run).
    pub captures_assigned: usize,
}

#[cfg(test)]
mod agent_bridge_tests {
    use super::*;

    #[test]
    fn legacy_config_without_agent_bridge_gets_defaults() {
        let raw = r#"{"version":1,"vault_dir":"/tmp/v"}"#;
        let cfg: EngramConfig = serde_json::from_str(raw).unwrap();
        assert_eq!(cfg.agent_bridge, AgentBridgeConfig::default());
        assert_eq!(cfg.agent_bridge.ask_timeout_secs, 120);
        assert_eq!(cfg.agent_bridge.probe_timeout_secs, 5);

        let partial: AgentBridgeConfig = serde_json::from_str(r#"{"default_harness":"codex"}"#).unwrap();
        assert_eq!(partial.default_harness.as_deref(), Some("codex"));
        assert_eq!(partial.ask_timeout_secs, 120);
    }

    #[test]
    fn ask_events_are_tagged_snake_case() {
        let ev = AskEvent::Error { message: "x".into(), auth_required: true, login_command: None };
        let v = serde_json::to_value(&ev).unwrap();
        assert_eq!(v["type"], "error");
        assert_eq!(v["auth_required"], true);
        assert_eq!(ev.event_name(), "error");
        let p = serde_json::to_value(HarnessProtocol::ClaudeCli).unwrap();
        assert_eq!(p, "claude_cli");
        assert_eq!(serde_json::to_value(HarnessAuthState::Unauthenticated).unwrap(), "unauthenticated");
    }

    #[test]
    fn settings_patches_tell_missing_from_null_and_reject_unknown_fields() {
        let p: DecisionsSettingsPatch = serde_json::from_str(r#"{"endpoint":null,"model":"m"}"#).unwrap();
        assert_eq!(p.endpoint, Some(None));
        assert_eq!(p.model, Some(Some("m".into())));
        assert_eq!(p.api_key_env, None);
        assert!(serde_json::from_str::<DecisionsSettingsPatch>(r#"{"api_key":"sk-live"}"#).is_err());
        let b: AgentBridgeSettingsPatch = serde_json::from_str(r#"{"t3_code_mcp_url":null}"#).unwrap();
        assert_eq!(b.t3_code_mcp_url, Some(None));
        assert_eq!(b.default_harness, None);
    }
}
