use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

mod focus;
mod onboarding;
pub use focus::*;
pub use onboarding::*;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HarnessDescriptor {
    pub display_name: &'static str,
    pub mcp_slug: Option<&'static str>,
    pub bridge_id: Option<&'static str>,
}

pub const HARNESS_DESCRIPTORS: &[HarnessDescriptor] = &[
    HarnessDescriptor {
        display_name: "Claude Desktop",
        mcp_slug: Some("claude-desktop"),
        bridge_id: None,
    },
    HarnessDescriptor {
        display_name: "Claude Code",
        mcp_slug: Some("claude-code"),
        bridge_id: Some("claude"),
    },
    HarnessDescriptor {
        display_name: "Cursor",
        mcp_slug: Some("cursor"),
        bridge_id: None,
    },
    HarnessDescriptor {
        display_name: "Codex",
        mcp_slug: Some("codex"),
        bridge_id: Some("codex"),
    },
    HarnessDescriptor {
        display_name: "Windsurf",
        mcp_slug: Some("windsurf"),
        bridge_id: None,
    },
    HarnessDescriptor {
        display_name: "OpenCode",
        mcp_slug: Some("opencode"),
        bridge_id: Some("opencode"),
    },
    HarnessDescriptor {
        display_name: "Antigravity",
        mcp_slug: Some("antigravity"),
        bridge_id: Some("antigravity-acp"),
    },
    HarnessDescriptor {
        display_name: "Claude Code (ACP)",
        mcp_slug: None,
        bridge_id: Some("claude-agent-acp"),
    },
    HarnessDescriptor {
        display_name: "Codex (ACP)",
        mcp_slug: None,
        bridge_id: Some("codex-acp"),
    },
    HarnessDescriptor {
        display_name: "T3 Code",
        mcp_slug: None,
        bridge_id: Some("t3-code"),
    },
];

impl HarnessDescriptor {
    pub fn by_mcp_slug(slug: &str) -> Option<&'static Self> {
        let s = slug.trim();
        HARNESS_DESCRIPTORS
            .iter()
            .find(|d| d.mcp_slug.is_some_and(|m| m.eq_ignore_ascii_case(s)))
    }

    pub fn by_bridge_id(id: &str) -> Option<&'static Self> {
        let s = id.trim();
        HARNESS_DESCRIPTORS
            .iter()
            .find(|d| d.bridge_id.is_some_and(|b| b.eq_ignore_ascii_case(s)))
    }

    pub fn find(id: &str) -> Option<&'static Self> {
        Self::by_mcp_slug(id).or_else(|| Self::by_bridge_id(id))
    }
}

/// Built-in and custom harness identifiers.
/// Serializes uniformly as its lowercase string ID (for both built-in and `Custom` variants).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum HarnessId {
    ClaudeCode,
    ClaudeDesktop,
    Cursor,
    Windsurf,
    Codex,
    OpenCode,
    Antigravity,
    Custom(String),
}

impl Serialize for HarnessId {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(self.as_str())
    }
}

impl<'de> Deserialize<'de> for HarnessId {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let raw = String::deserialize(d)?;
        Ok(Self::parse(&raw))
    }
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

    pub fn bridge_id(&self) -> Option<&'static str> {
        HarnessDescriptor::by_mcp_slug(self.as_str()).and_then(|d| d.bridge_id)
    }

    pub fn from_bridge_id(id: &str) -> Option<Self> {
        HarnessDescriptor::by_bridge_id(id)
            .and_then(|d| d.mcp_slug)
            .map(Self::parse)
    }

    pub fn builtins() -> &'static [HarnessId] {
        const BUILTINS: &[HarnessId] = &[
            HarnessId::ClaudeDesktop,
            HarnessId::ClaudeCode,
            HarnessId::Cursor,
            HarnessId::Codex,
            HarnessId::Windsurf,
            HarnessId::OpenCode,
            HarnessId::Antigravity,
        ];
        BUILTINS
    }
}

impl std::fmt::Display for HarnessId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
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
    pub mcps: Vec<McpServerDef>,
    pub warnings: Vec<String>,
    #[serde(default)]
    pub connected: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ScanReport {
    pub scanned_at: DateTime<Utc>,
    pub harnesses: Vec<HarnessReport>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ThatThingConfig {
    pub version: u32,
    pub vault_dir: String,
    #[serde(default)]
    pub device_id: String,
    #[serde(default)]
    pub device_name: String,
    #[serde(default)]
    pub spaces: Vec<SpaceDef>,
    #[serde(default)]
    pub decisions: DecisionsConfig,
    #[serde(default)]
    pub sync: SyncConfig,
    #[serde(default)]
    pub embeddings: EmbeddingConfig,
    #[serde(default)]
    pub mcp_http_token: Option<String>,
    #[serde(default)]
    pub agent_bridge: AgentBridgeConfig,
    #[serde(default)]
    pub video_transcription: VideoTranscriptionConfig,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct VideoTranscriptionConfig {
    pub enabled: bool,
    /// `auto` (Cohere Transcribe 2 MLX if ready, else `whisper-cli` if a ggml model is on disk),
    /// `cohere-mlx`, or `whisper-cli`.
    pub provider: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model_path: Option<String>,
}

impl Default for VideoTranscriptionConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            provider: "auto".to_string(),
            model_path: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AgentBridgeConfig {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub default_harness: Option<String>,
    /// T3 Code MCP endpoint for handoffs, e.g. `http://127.0.0.1:3773/mcp`.
    /// `THATTHING_T3_MCP_URL` is used when this is unset.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub t3_code_mcp_url: Option<String>,
    pub ask_timeout_secs: u64,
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
#[serde(default)]
pub struct DecisionsConfig {
    /// `auto` (Gemini Decisions if `GEMINI_API_KEY` is set, else Jev if `TYPESAFE_API_KEY` is
    /// set, else local), `local`, `gemini-decisions`, `jev`, or `custom` (BYO endpoint).
    pub provider: String,
    /// `http(s)` endpoint override. Required for `custom`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub endpoint: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub api_key_env: Option<String>,
    /// Minimum calibrated confidence to file out of `inbox` or set a group / media category.
    pub confidence_threshold: f32,
    /// Minimum for an `auto` link: the calibrated probability a remote Decisions engine gives,
    /// and the library-relative similarity of two captures. Unset means each embedding model's own
    /// default for similarity and 0.72 for probability.
    #[serde(
        default,
        deserialize_with = "legacy_link_threshold",
        skip_serializing_if = "Option::is_none"
    )]
    pub link_threshold: Option<f32>,
}

/// The fixed default that earlier versions wrote into every config file.
pub const LEGACY_LINK_THRESHOLD: f32 = 0.72;

/// Earlier versions saved `link_threshold = 0.72` into every config whether or not the user chose
/// it, so that exact value reads as unset and the embedding model's default applies.
fn legacy_link_threshold<'de, D>(d: D) -> Result<Option<f32>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    Ok(Option::<f32>::deserialize(d)?
        .filter(|t| (t - LEGACY_LINK_THRESHOLD).abs() > 1e-6 || !t.is_finite()))
}

impl Default for DecisionsConfig {
    fn default() -> Self {
        Self {
            provider: "auto".to_string(),
            endpoint: None,
            model: None,
            api_key_env: None,
            confidence_threshold: 0.70,
            link_threshold: None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct EmbeddingConfig {
    /// `auto` (Apple `NLContextualEmbedding` on macOS 14+ when its assets are installed, else off),
    /// `apple`, `openai` (any OpenAI-compatible `/v1/embeddings`: Ollama, LM Studio, OpenAI) or `none`.
    pub provider: String,
    pub endpoint: String,
    /// Model name for the `openai` provider. The Apple provider reports its own model id.
    pub model: String,
    pub api_key_env: String,
}

impl Default for EmbeddingConfig {
    fn default() -> Self {
        Self {
            provider: "auto".to_string(),
            endpoint: "http://127.0.0.1:11434/v1/embeddings".to_string(),
            model: "nomic-embed-text".to_string(),
            api_key_env: String::new(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct SyncConfig {
    pub enabled: bool,
    pub server_url: Option<String>,
    pub vault_id: Option<String>,
    pub auth_token: Option<String>,
    pub key_salt_b64: Option<String>,
    pub poll_interval_secs: u64,
}

impl Default for SyncConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            server_url: None,
            vault_id: None,
            auth_token: None,
            key_salt_b64: None,
            poll_interval_secs: 15,
        }
    }
}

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

    pub fn try_parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "video" => Some(CaptureType::Video),
            "tweet" | "post" | "x" => Some(CaptureType::Tweet),
            "article" | "essay" | "longform" => Some(CaptureType::Article),
            "link" | "url" => Some(CaptureType::Link),
            "screenshot" | "image" => Some(CaptureType::Screenshot),
            "note" => Some(CaptureType::Note),
            _ => None,
        }
    }

    pub fn parse(s: &str) -> Self {
        Self::try_parse(s).unwrap_or(CaptureType::Note)
    }
}

/// Where a saved fact came from and how far to trust it. Stored as plain strings, so a hand-edited file with an
/// unexpected value still loads; saves check the values.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FactMeta {
    /// What the agent learned it from, e.g. `chat`, `memory` or `Gmail`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    /// `high`, `medium` or `low`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub confidence: Option<String>,
    /// Day the fact was last known to be true, as `YYYY-MM-DD`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub as_of: Option<String>,
    /// ID of the older capture this one replaces.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub supersedes: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub media_category: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub links: Vec<CaptureLink>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub handoffs: Vec<CaptureHandoff>,
    /// Stable name an agent uses to update this capture in place, e.g. `about-me/bots`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
    /// Hash of the text as last written through `key`. A different hash now means someone else edited it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub synced_hash: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fact: Option<FactMeta>,
}

fn default_status_active() -> String {
    "active".to_string()
}

#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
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
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "snake_case")]
pub enum LinkSource {
    /// Found by That Thing (embedding similarity). Never overwrites `agent` or `user` links.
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

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceAnchor {
    pub line: u32,
    pub end_line: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seconds: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
}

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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_handoff: Option<CaptureHandoff>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_anchor: Option<SourceAnchor>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fact: Option<FactMeta>,
    /// An active capture says it replaces this one.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub superseded: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ActivityRow {
    pub capture_id: String,
    pub access_count: u64,
    pub agent_reads: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_accessed_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_agent: Option<String>,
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
    /// Stable identity of an offline iOS share. Retries must never replace a user's edits.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mobile_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mobile_created_at: Option<DateTime<Utc>>,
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
    #[serde(default)]
    pub group: Option<String>,
    #[serde(default)]
    pub media_category: Option<String>,
    #[serde(default)]
    pub links: Vec<CaptureLink>,
    #[serde(default)]
    pub fact: Option<FactMeta>,
    /// Set by the batch save, which checks that the key is free. Clients cannot send it here.
    #[serde(skip)]
    pub key: Option<String>,
}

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
    pub item_count: usize,
    pub access_count: u64,
    pub agent_reads: u64,
    pub link_count: usize,
    pub has_children: bool,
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

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RelatedHit {
    pub hit: SearchHit,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub similarity: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub explicit_link: Option<CaptureLink>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PreviewRequest {
    pub url: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PreviewResponse {
    pub url: String,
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
    #[serde(default)]
    pub already_saved_id: Option<String>,
    pub suggested_space: String,
}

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

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DaemonStatus {
    pub version: String,
    pub vault_dir: String,
    pub device_id: String,
    pub device_name: String,
    pub capture_count: usize,
    #[serde(default)]
    pub revisited_count: usize,
    pub space_counts: Vec<SpaceCount>,
    pub sync: SyncStatusSummary,
    #[serde(default)]
    pub pinned_count: usize,
    #[serde(default)]
    pub type_counts: BTreeMap<String, usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub embedding_model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub embedded_count: Option<usize>,
    /// Active Decisions provider: `gemini-decisions`, `jev`, `custom` or `local`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decisions_provider: Option<String>,
}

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
    AgentRead,
    /// Focus state, commitment progress, or an intervention changed.
    FocusChanged,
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
            Self::FocusChanged => "focus_changed",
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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HarnessProtocol {
    Acp,
    ClaudeCli,
    CodexCli,
    T3Mcp,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HarnessAuthState {
    Authenticated,
    Unauthenticated,
    Unknown,
}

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
    pub login_command: Option<String>,
    pub supports_ask: bool,
    pub supports_handoff: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct AskRequest {
    pub query: String,
    /// A passage explicitly submitted from the floating panel. Restricts retrieval to capture_ids.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub selection: Option<String>,
    #[serde(default)]
    pub harness: Option<String>,
    #[serde(default)]
    pub space: Option<String>,
    #[serde(default)]
    pub limit: Option<usize>,
    /// Ground the answer on exactly these captures (ids or unique prefixes) instead of a search.
    #[serde(default)]
    pub capture_ids: Option<Vec<String>>,
    /// With `capture_ids`, also add captures linked one hop from them, within `space` and `limit`.
    #[serde(default)]
    pub include_related: bool,
    /// Earlier turns of this conversation, oldest first. Only the last [`ASK_HISTORY_TURNS`] are used.
    #[serde(default)]
    pub history: Vec<AskTurn>,
}

pub const ASK_HISTORY_TURNS: usize = 3;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AskTurn {
    #[serde(default)]
    pub question: String,
    #[serde(default)]
    pub answer: String,
}

impl AskRequest {
    /// The last [`ASK_HISTORY_TURNS`] non-empty turns, oldest first.
    pub fn recent_history(&self) -> Vec<&AskTurn> {
        let mut turns: Vec<&AskTurn> = self
            .history
            .iter()
            .rev()
            .filter(|t| !t.question.trim().is_empty() || !t.answer.trim().is_empty())
            .take(ASK_HISTORY_TURNS)
            .collect();
        turns.reverse();
        turns
    }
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

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct HandoffRequest {
    pub capture_ids: Vec<String>,
    pub instruction: String,
    #[serde(default)]
    pub harness: Option<String>,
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

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ClassifyPreviewResponse {
    /// Space slug, `inbox` when nothing matched well enough.
    pub space: String,
    pub space_name: String,
    pub confidence: f32,
    pub group: Option<String>,
    pub tags: Vec<String>,
    pub reason: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SyncSettingsSummary {
    pub enabled: bool,
    pub server_url: Option<String>,
    pub vault_id: Option<String>,
    pub token_in_keychain: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DetectedAsrModel {
    /// `"cohere-mlx"` or `"whisper-cli"`.
    pub engine: String,
    pub name: String,
    pub path: String,
    pub source: String,
    pub size_bytes: u64,
    pub runtime_ready: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct VideoModelDownloadState {
    /// `"idle"`, `"downloading"`, `"done"`, or `"failed"`.
    pub status: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stage: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

impl Default for VideoModelDownloadState {
    fn default() -> Self {
        Self::idle()
    }
}

impl VideoModelDownloadState {
    pub fn idle() -> Self {
        Self {
            status: "idle".to_string(),
            stage: None,
            error: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct VideoTranscriptionStatus {
    pub apple_silicon: bool,
    pub detected_models: Vec<DetectedAsrModel>,
    /// The engine that will run right now if enabled (`"cohere-mlx"`, `"whisper-cli"`), or `None`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub active_engine: Option<String>,
    pub ready: bool,
    pub cohere_model_present: bool,
    pub cohere_runtime_ready: bool,
    pub cohere_model_id: String,
    pub cohere_download_size_gb: f32,
    pub missing_tools: Vec<String>,
    pub download: VideoModelDownloadState,
}

impl Default for VideoTranscriptionStatus {
    fn default() -> Self {
        Self {
            apple_silicon: cfg!(all(target_os = "macos", target_arch = "aarch64")),
            detected_models: Vec::new(),
            active_engine: None,
            ready: false,
            cohere_model_present: false,
            cohere_runtime_ready: false,
            cohere_model_id: "mlx-community/cohere-transcribe-2.0-8bit".to_string(),
            cohere_download_size_gb: 2.4,
            missing_tools: Vec::new(),
            download: VideoModelDownloadState::idle(),
        }
    }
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
    #[serde(default)]
    pub video_transcription: VideoTranscriptionConfig,
    #[serde(default)]
    pub video_transcription_status: VideoTranscriptionStatus,
}

fn double_option<'de, D, T>(d: D) -> Result<Option<Option<T>>, D::Error>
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
    #[serde(
        default,
        deserialize_with = "double_option",
        skip_serializing_if = "Option::is_none"
    )]
    pub endpoint: Option<Option<String>>,
    #[serde(
        default,
        deserialize_with = "double_option",
        skip_serializing_if = "Option::is_none"
    )]
    pub model: Option<Option<String>>,
    /// Name of the environment variable holding the key, never the key itself.
    #[serde(
        default,
        deserialize_with = "double_option",
        skip_serializing_if = "Option::is_none"
    )]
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
    #[serde(
        default,
        deserialize_with = "double_option",
        skip_serializing_if = "Option::is_none"
    )]
    pub default_harness: Option<Option<String>>,
    #[serde(
        default,
        deserialize_with = "double_option",
        skip_serializing_if = "Option::is_none"
    )]
    pub t3_code_mcp_url: Option<Option<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ask_timeout_secs: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub probe_timeout_secs: Option<u64>,
}

/// `PATCH /api/config/video-transcription`. Missing fields stay as they are; `null` or `""` clears `model_path`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VideoTranscriptionSettingsPatch {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    #[serde(
        default,
        deserialize_with = "double_option",
        skip_serializing_if = "Option::is_none"
    )]
    pub model_path: Option<Option<String>>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct AutoGroupRequest {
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

/// Structured HTTP API error envelope returned by the daemon (`/api/*` and `/api/v1/*`).
/// Preserves the top-level `"error"` message for existing clients while adding a stable machine `code`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApiErrorBody {
    pub code: String,
    pub error: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub details: Option<String>,
}

/// Cursor-paginated response envelope when `?paginated=true` is requested on list routes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PaginatedResponse<T> {
    pub items: Vec<T>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_cursor: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeleteCaptureResponse {
    pub deleted: bool,
    pub id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccessReportResponse {
    pub id: String,
    pub access_count: u64,
    pub agent_reads: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct McpRegistration {
    pub harness: HarnessId,
    pub display_name: String,
    pub file: Option<String>,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RegisterMcpResponse {
    pub registered: String,
    pub file: Option<String>,
    pub results: Vec<McpRegistration>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UnregisterMcpResponse {
    pub unregistered: String,
    pub display_name: String,
    pub file: String,
    pub removed: bool,
}

/// `tags` accepted either as a JSON array or a comma-separated string.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum TagsInput {
    List(Vec<String>),
    Csv(String),
}

impl TagsInput {
    pub fn into_vec(self) -> Vec<String> {
        match self {
            Self::List(v) => v,
            Self::Csv(s) => s
                .split(',')
                .map(|t| t.trim().to_string())
                .filter(|t| !t.is_empty())
                .collect(),
        }
    }
}

/// One element in `links` on `PATCH /api/captures/{id}` or MCP `brain_update`:
/// either a bare target capture ID string or a structured link object.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum CaptureLinkInput {
    Id(String),
    Full {
        target: String,
        #[serde(default)]
        target_kind: LinkTargetKind,
        #[serde(default)]
        reason: Option<String>,
        #[serde(default)]
        source: Option<LinkSource>,
        #[serde(default)]
        weight: Option<f32>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LinksMode {
    #[default]
    Replace,
    Merge,
}

/// Typed `PATCH /api/captures/{id}` (and MCP `brain_update`) payload.
/// Missing fields stay unchanged; `null` or `""` clears `group` and `media_category`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct CapturePatchRequest {
    #[serde(
        default,
        deserialize_with = "double_option",
        skip_serializing_if = "Option::is_none"
    )]
    pub title: Option<Option<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub space: Option<String>,
    #[serde(
        default,
        rename = "type",
        alias = "capture_type",
        skip_serializing_if = "Option::is_none"
    )]
    pub capture_type: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub intent: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tags: Option<TagsInput>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pinned: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub body: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ocr_text: Option<String>,
    #[serde(
        default,
        deserialize_with = "double_option",
        skip_serializing_if = "Option::is_none"
    )]
    pub group: Option<Option<String>>,
    #[serde(
        default,
        deserialize_with = "double_option",
        skip_serializing_if = "Option::is_none"
    )]
    pub media_category: Option<Option<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub links: Option<Vec<CaptureLinkInput>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub links_mode: Option<LinksMode>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
    /// Fields left out keep their value; an empty string clears one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fact: Option<FactMeta>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_patches_tell_missing_from_null_and_reject_unknown_fields() {
        let p: DecisionsSettingsPatch =
            serde_json::from_str(r#"{"endpoint":null,"model":"m"}"#).unwrap();
        assert_eq!(p.endpoint, Some(None));
        assert_eq!(p.model, Some(Some("m".into())));
        assert_eq!(p.api_key_env, None);
        assert!(
            serde_json::from_str::<DecisionsSettingsPatch>(r#"{"api_key":"sk-live"}"#).is_err()
        );
        let b: AgentBridgeSettingsPatch =
            serde_json::from_str(r#"{"t3_code_mcp_url":null}"#).unwrap();
        assert_eq!(b.t3_code_mcp_url, Some(None));
        assert_eq!(b.default_harness, None);
        let v: VideoTranscriptionSettingsPatch =
            serde_json::from_str(r#"{"enabled":true,"provider":"cohere-mlx","model_path":null}"#)
                .unwrap();
        assert_eq!(v.enabled, Some(true));
        assert_eq!(v.provider.as_deref(), Some("cohere-mlx"));
        assert_eq!(v.model_path, Some(None));
        assert!(
            serde_json::from_str::<VideoTranscriptionSettingsPatch>(r#"{"unknown":1}"#).is_err()
        );
    }

    #[test]
    fn harness_id_registry_and_capture_patch_deserialize_cleanly() {
        assert_eq!(
            serde_json::to_string(&HarnessId::ClaudeCode).unwrap(),
            "\"claude-code\""
        );
        assert_eq!(
            serde_json::to_string(&HarnessId::Custom("hermes".into())).unwrap(),
            "\"hermes\""
        );
        let parsed: HarnessId = serde_json::from_str("\"hermes\"").unwrap();
        assert_eq!(parsed, HarnessId::Custom("hermes".into()));
        assert_eq!(HarnessId::ClaudeCode.bridge_id(), Some("claude"));
        assert_eq!(
            HarnessId::from_bridge_id("claude"),
            Some(HarnessId::ClaudeCode)
        );
        assert_eq!(
            HarnessDescriptor::by_bridge_id("t3-code")
                .unwrap()
                .display_name,
            "T3 Code"
        );

        let s: SyncConfig = serde_json::from_str(r#"{}"#).unwrap();
        assert_eq!(s.poll_interval_secs, 15);
        assert_eq!(SyncConfig::default().poll_interval_secs, 15);

        let patch: CapturePatchRequest = serde_json::from_str(
            r#"{"title":null,"group":null,"capture_type":"article","links":["01A",{"target":"building","target_kind":"space"}],"links_mode":"merge"}"#,
        )
        .unwrap();
        assert_eq!(patch.title, Some(None));
        assert_eq!(patch.group, Some(None));
        assert_eq!(patch.media_category, None);
        assert_eq!(patch.capture_type.as_deref(), Some("article"));
        assert_eq!(patch.links.as_ref().unwrap().len(), 2);
        assert_eq!(patch.links_mode, Some(LinksMode::Merge));
    }

    #[test]
    fn ask_request_defaults_and_keeps_the_last_history_turns() {
        let bare: AskRequest = serde_json::from_str(r#"{"query":"q"}"#).unwrap();
        assert!(!bare.include_related);
        assert!(bare.history.is_empty() && bare.recent_history().is_empty());

        let req: AskRequest = serde_json::from_value(serde_json::json!({
            "query": "which of those?",
            "include_related": true,
            "history": [
                {"question": "q1", "answer": "a1"},
                {"question": "q2", "answer": "a2"},
                {"question": "  ", "answer": ""},
                {"question": "q3"},
                {"question": "q4", "answer": "a4"}
            ]
        }))
        .unwrap();
        assert!(req.include_related);
        let kept: Vec<&str> = req
            .recent_history()
            .iter()
            .map(|t| t.question.as_str())
            .collect();
        assert_eq!(
            kept,
            ["q2", "q3", "q4"],
            "blank turns skipped, oldest first"
        );
        assert_eq!(req.recent_history()[1].answer, "");
    }
}
