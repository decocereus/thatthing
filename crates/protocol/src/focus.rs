use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum FocusMode {
    /// Observe turns and Decision Model scores without injecting in-thread nudges.
    #[default]
    Shadow,
    /// Deliver nudges when deterministic and/or calibrated Decision Model gates pass.
    Active,
    /// Temporarily stop all nudges (still logs minimal diagnostics unless disabled).
    Paused,
}

impl FocusMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Shadow => "shadow",
            Self::Active => "active",
            Self::Paused => "paused",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "shadow" => Some(Self::Shadow),
            "active" => Some(Self::Active),
            "paused" | "pause" | "off" => Some(Self::Paused),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum FocusDelivery {
    /// Inject a narrow single-turn model check-in instruction.
    Model,
    /// Emit a direct harness banner (e.g., Claude `systemMessage`) where supported; falls back to
    /// model check-in on harnesses where T3 Code does not project banners.
    Banner,
    /// Emit both a direct harness banner (where supported) and brief model awareness.
    #[default]
    Both,
}

impl FocusDelivery {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Model => "model",
            Self::Banner => "banner",
            Self::Both => "both",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "model" => Some(Self::Model),
            "banner" => Some(Self::Banner),
            "both" => Some(Self::Both),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum FocusActor {
    Human,
    DelegatedAgent,
    Scheduled,
    Internal,
    #[default]
    Unknown,
}

impl FocusActor {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Human => "human",
            Self::DelegatedAgent => "delegated_agent",
            Self::Scheduled => "scheduled",
            Self::Internal => "internal",
            Self::Unknown => "unknown",
        }
    }

    pub fn parse(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "human" => Self::Human,
            "delegated_agent" | "delegated" | "subagent" => Self::DelegatedAgent,
            "scheduled" => Self::Scheduled,
            "internal" => Self::Internal,
            _ => Self::Unknown,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum CommitmentStateKind {
    /// Default after daily reset; no observation or confirmation yet today.
    #[default]
    Unknown,
    /// User explicitly confirmed the commitment is still pending today.
    ConfirmedZero,
    /// User logged progress (or verified completion) today.
    Completed,
}

impl CommitmentStateKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Unknown => "unknown",
            Self::ConfirmedZero => "confirmed_zero",
            Self::Completed => "completed",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FocusPassScope {
    Thread,
    Repo,
    Day,
}

impl FocusPassScope {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Thread => "thread",
            Self::Repo => "repo",
            Self::Day => "day",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "thread" | "session" => Some(Self::Thread),
            "repo" | "project" => Some(Self::Repo),
            "day" | "all" => Some(Self::Day),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FocusFeedbackVerdict {
    Helpful,
    FalsePositive,
    BadTiming,
}

impl FocusFeedbackVerdict {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Helpful => "helpful",
            Self::FalsePositive => "false_positive",
            Self::BadTiming => "bad_timing",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "helpful" | "good" | "right" => Some(Self::Helpful),
            "false_positive" | "false-positive" | "wrong" | "fp" => Some(Self::FalsePositive),
            "bad_timing" | "bad-timing" | "timing" => Some(Self::BadTiming),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct FocusCommitmentConfig {
    pub id: String,
    pub label: String,
    pub daily_target: u32,
    pub daily_ceiling: u32,
    /// Short neutral phrase used in check-ins when status is `unknown`.
    pub unconfirmed_phrase: String,
    /// Short direct phrase used in check-ins when status is `confirmed_zero`.
    pub pending_phrase: String,
}

impl Default for FocusCommitmentConfig {
    fn default() -> Self {
        Self {
            id: "primary".into(),
            label: "Complete today's #1 commitment".into(),
            daily_target: 1,
            daily_ceiling: 3,
            unconfirmed_phrase: "Today's #1 commitment is still unconfirmed".into(),
            pending_phrase: "Today's #1 commitment is still pending".into(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(default)]
pub struct FocusProjectsConfig {
    /// Repositories that are always exempt (e.g., day-job incidents like `avail-*`).
    pub exempt_repos: Vec<String>,
    /// Repositories conditionally restricted while primary commitment is unresolved and no pass is active.
    pub restricted_repos: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct SustainedActivityConfig {
    pub min_human_turns: u32,
    pub min_elapsed_minutes: u32,
}

impl Default for SustainedActivityConfig {
    fn default() -> Self {
        Self {
            min_human_turns: 2,
            min_elapsed_minutes: 10,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct FocusBoundariesConfig {
    pub never_mention: Vec<String>,
    pub tone: String,
    #[serde(default)]
    pub loop_label: Option<String>,
}

impl Default for FocusBoundariesConfig {
    fn default() -> Self {
        Self {
            never_mention: Vec::new(),
            tone: "brief, peer-level, zero moralizing".into(),
            loop_label: None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct FocusDecisionsConfig {
    /// Run async Decision Model evaluation (Jev / Gemini Decision 2 / OpenAI Decisions) out-of-band.
    pub enabled: bool,
    /// When true, never include prompt snippets in Decision API requests (repo/harness/timing only).
    pub metadata_only: bool,
    /// When true, log Decision Model scores to diagnostics without promoting them to active nudges.
    pub shadow_only: bool,
}

impl Default for FocusDecisionsConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            metadata_only: false,
            shadow_only: true,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct FocusConfig {
    pub version: u32,
    /// When true, store config in `<vault>/focus/config.toml` and append conflict-free per-device
    /// events to `<vault>/focus/events/<device_id>-<YYYY-MM>.jsonl` so E2EE vault sync replicates
    /// commitments, passes, budgets, and turn summaries across Macs and iOS.
    pub sync_enabled: bool,
    pub mode: FocusMode,
    pub delivery: FocusDelivery,
    /// Local hour (0..23) when a new commitment day starts (default 5 = 05:00 local).
    pub day_reset_hour: u8,
    pub max_interventions_per_day: u32,
    pub commitments: Vec<FocusCommitmentConfig>,
    pub projects: FocusProjectsConfig,
    pub sustained_activity: SustainedActivityConfig,
    pub boundaries: FocusBoundariesConfig,
    pub decisions: FocusDecisionsConfig,
}

impl Default for FocusConfig {
    fn default() -> Self {
        Self {
            version: 1,
            sync_enabled: false,
            mode: FocusMode::Shadow,
            delivery: FocusDelivery::Both,
            day_reset_hour: 5,
            max_interventions_per_day: 1,
            commitments: vec![FocusCommitmentConfig::default()],
            projects: FocusProjectsConfig::default(),
            sustained_activity: SustainedActivityConfig::default(),
            boundaries: FocusBoundariesConfig::default(),
            decisions: FocusDecisionsConfig::default(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct FocusTurnRequest {
    pub event_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device_name: Option<String>,
    pub harness: String,
    pub session_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub root_session_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub turn_id: Option<String>,
    pub actor: FocusActor,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub canonical_repo_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// Optional short secret-scrubbed snippet for async Decision Model scoring (never stored when metadata_only).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snippet: Option<String>,
    pub observed_at_ms: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct FocusDirective {
    pub intervention_id: String,
    pub delivery: FocusDelivery,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub banner_text: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_instruction: Option<String>,
    pub reason: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub loop_label: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct FocusTurnResponse {
    pub accepted: bool,
    pub duplicate: bool,
    pub actor: FocusActor,
    pub decision: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub directive: Option<FocusDirective>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct CommitmentStatus {
    pub id: String,
    pub label: String,
    pub daily_target: u32,
    pub daily_ceiling: u32,
    pub state: CommitmentStateKind,
    pub count: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub updated_at_ms: Option<i64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct FocusPass {
    pub id: String,
    pub scope: FocusPassScope,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    pub created_at_ms: i64,
    pub expires_at_ms: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct FocusHookTargetStatus {
    pub harness: String,
    pub display_name: String,
    pub detected: bool,
    pub installed: bool,
    pub settings_file: String,
    pub command: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct FocusStatusResponse {
    pub configured: bool,
    pub sync_enabled: bool,
    pub mode: FocusMode,
    pub delivery: FocusDelivery,
    pub day_key: String,
    pub commitments: Vec<CommitmentStatus>,
    pub active_passes: Vec<FocusPass>,
    pub interventions_today: u32,
    pub max_interventions_per_day: u32,
    pub decisions_provider: String,
    pub hooks: Vec<FocusHookTargetStatus>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct FocusLogRequest {
    #[serde(default)]
    pub commitment_id: Option<String>,
    /// `"done"` | `"pending"` | `"reset"`
    pub action: String,
    #[serde(default)]
    pub delta: Option<u32>,
    #[serde(default)]
    pub source: Option<String>,
    #[serde(default)]
    pub note: Option<String>,
    #[serde(default)]
    pub event_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct FocusPassRequest {
    pub scope: FocusPassScope,
    #[serde(default)]
    pub target: Option<String>,
    #[serde(default)]
    pub duration_minutes: Option<u32>,
    #[serde(default)]
    pub reason: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct FocusModeRequest {
    pub mode: FocusMode,
    #[serde(default)]
    pub delivery: Option<FocusDelivery>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct FocusFeedbackRequest {
    pub intervention_id: String,
    pub verdict: FocusFeedbackVerdict,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct FocusHooksChangeRequest {
    #[serde(default)]
    pub harnesses: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct FocusTurnDiagnostic {
    pub event_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device_name: Option<String>,
    pub harness: String,
    pub session_id: String,
    pub actor: FocusActor,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub canonical_repo_id: Option<String>,
    pub decision: String,
    pub observed_at_ms: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct FocusInterventionDiagnostic {
    pub id: String,
    pub day_key: String,
    pub harness: String,
    pub session_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub canonical_repo_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub loop_label: Option<String>,
    pub delivery: FocusDelivery,
    pub status: String,
    pub reason: String,
    pub created_at_ms: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct FocusDecisionEvalDiagnostic {
    pub id: String,
    pub day_key: String,
    pub session_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub canonical_repo_id: Option<String>,
    pub provider: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub activity_intent: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub p_advancing: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub p_refuge: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub p_stalling: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub p_exception: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub nudge_score: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub nudge_confidence: Option<f32>,
    pub would_nudge: bool,
    pub created_at_ms: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct FocusSyncRequest {
    pub enabled: bool,
}

/// Append-only per-device focus event stored in `<vault>/focus/events/<device_id>-<YYYY-MM>.jsonl`
/// when `FocusConfig::sync_enabled` is true. Never contains raw prompt snippets or local paths.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum FocusSyncEvent {
    Turn {
        event_id: String,
        device_id: String,
        device_name: String,
        day_key: String,
        harness: String,
        session_id: String,
        actor: FocusActor,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        canonical_repo_id: Option<String>,
        decision: String,
        observed_at_ms: i64,
    },
    Commitment {
        event_id: String,
        device_id: String,
        day_key: String,
        commitment_id: String,
        action: String,
        delta: u32,
        source: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        note: Option<String>,
        created_at_ms: i64,
    },
    Pass {
        id: String,
        device_id: String,
        scope: FocusPassScope,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        target: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reason: Option<String>,
        created_at_ms: i64,
        expires_at_ms: i64,
    },
    PassRevoke {
        id: String,
        device_id: String,
        revoked_at_ms: i64,
    },
    Intervention {
        id: String,
        device_id: String,
        day_key: String,
        harness: String,
        session_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        canonical_repo_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        loop_label: Option<String>,
        delivery: FocusDelivery,
        status: String,
        reason: String,
        created_at_ms: i64,
    },
    Feedback {
        intervention_id: String,
        device_id: String,
        verdict: FocusFeedbackVerdict,
        created_at_ms: i64,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct FocusDiagnosticsResponse {
    pub day_key: String,
    pub mode: FocusMode,
    pub recent_turns: Vec<FocusTurnDiagnostic>,
    pub recent_interventions: Vec<FocusInterventionDiagnostic>,
    pub recent_decision_evals: Vec<FocusDecisionEvalDiagnostic>,
}
