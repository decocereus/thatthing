//! Request and response shapes for first-run setup: agent rules, the Claude Code
//! session-start hook, profile drafting, projects, importing saves, and the agent
//! activity feed the app polls while the user tries an agent.

use crate::HarnessId;
use serde::{Deserialize, Serialize};

/// One AI app and where That Thing's rules block lives for it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RulesTarget {
    pub harness: HarnessId,
    pub display_name: String,
    /// The app's config folder or MCP file exists on this Mac.
    pub detected: bool,
    /// The global instructions file That Thing writes the block into. `None` for apps
    /// without a writable global rules file (Claude Desktop, Cursor).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file: Option<String>,
    /// The block is present in `file`.
    pub installed: bool,
    /// Where to paste the text for apps without a rules file, e.g. "Settings > Profile".
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub paste_into: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RulesStatus {
    /// The block as written between the markers (without the marker lines).
    pub text: String,
    pub start_marker: String,
    pub end_marker: String,
    pub targets: Vec<RulesTarget>,
}

/// `POST /api/agents/rules/install` and `/remove`. An empty list means every detected
/// app that has a writable rules file.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RulesChangeRequest {
    #[serde(default)]
    pub harnesses: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HookStatus {
    pub installed: bool,
    pub settings_file: String,
    /// The shell command the hook runs.
    pub command: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProfileSource {
    /// `claude-memory`, `claude-md`, `codex-agents`, `opencode-agents`, `antigravity-agents`,
    /// `vault-about-me`, `current-profile`.
    pub id: String,
    pub label: String,
    /// "14 notes in ~/.claude/projects", "31 lines".
    pub detail: String,
    pub count: usize,
    pub available: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProfileSourcesResponse {
    pub sources: Vec<ProfileSource>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProfileDraftRequest {
    pub sources: Vec<String>,
    /// Agent bridge harness id to draft with, or "local" for the deterministic assembly.
    /// Omitted picks the default signed-in agent and falls back to local.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub harness: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProfileDraftLine {
    pub text: String,
    /// Source label shown as a chip, e.g. "CLAUDE.md".
    pub source: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProfileDraftSection {
    /// One of "About Me", "Focus & Projects", "Tools & Taste", "Communication",
    /// "Working Constraints".
    pub name: String,
    pub lines: Vec<ProfileDraftLine>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProfileDraftResponse {
    /// Harness id that drafted it, or "local".
    pub drafted_by: String,
    /// "Claude Code" or "That Thing (on this Mac)".
    pub drafted_by_name: String,
    pub sections: Vec<ProfileDraftSection>,
    /// The draft as profile Markdown, ready for `PUT /api/profile`.
    pub content: String,
    /// Why the agent draft was not used, when it fell back.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fallback_reason: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectSuggestion {
    pub name: String,
    pub goal: String,
    pub source: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectSuggestionsResponse {
    pub projects: Vec<ProjectSuggestion>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectInput {
    pub name: String,
    #[serde(default)]
    pub goal: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CreateProjectsRequest {
    pub projects: Vec<ProjectInput>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CreatedProject {
    pub name: String,
    pub slug: String,
    /// Space slug (equal to `slug`).
    pub space: String,
    /// `project/<slug>/plan`.
    pub plan_key: String,
    pub plan_capture_id: String,
    /// False when the space already existed.
    pub space_created: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CreateProjectsResponse {
    pub created: Vec<CreatedProject>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImportSource {
    /// `chrome`, `arc`, `brave`, `edge`, `safari`, `markdown`.
    pub id: String,
    pub label: String,
    pub available: bool,
    /// Bookmarks found (0 for `markdown`, which needs a folder).
    pub count: usize,
    /// "212 bookmarks", "Choose a folder", "Needs Full Disk Access".
    pub detail: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub needs_access: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImportSourcesResponse {
    pub sources: Vec<ImportSource>,
    /// Most saves one import adds.
    pub max_batch: usize,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImportRequest {
    pub sources: Vec<String>,
    /// Folder for the `markdown` source.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub folder: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImportGroup {
    pub id: String,
    /// "SwiftUI animation", built from the group's most distinctive terms.
    pub label: String,
    pub terms: Vec<String>,
    pub count: usize,
    /// Up to three titles.
    pub examples: Vec<String>,
    pub capture_ids: Vec<String>,
    /// Intent chips, e.g. "Reference for Tidepool", "Study later", "Just interesting".
    pub suggestions: Vec<String>,
    /// Space slug to preselect.
    pub suggested_space: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImportResult {
    pub imported: usize,
    pub skipped_duplicates: usize,
    pub found: usize,
    /// More were found than one batch takes.
    pub capped: bool,
    pub groups: Vec<ImportGroup>,
    pub ungrouped_ids: Vec<String>,
    /// "embeddings" or "keywords".
    pub grouped_by: String,
    /// Enrichment queued in the background, one save at a time.
    pub enrichment_queued: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ImportJobState {
    Reading,
    Saving,
    Grouping,
    Done,
    Failed,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImportJob {
    pub id: String,
    pub state: ImportJobState,
    pub done: usize,
    pub total: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<ImportResult>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImportGroupChoice {
    pub capture_ids: Vec<String>,
    #[serde(default)]
    pub intent: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub space: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApplyImportGroupsRequest {
    pub groups: Vec<ImportGroupChoice>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApplyImportGroupsResponse {
    pub updated: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentActivityCapture {
    pub id: String,
    pub title: String,
    #[serde(default)]
    pub intent: String,
    #[serde(default)]
    pub space: String,
}

/// One MCP tool call, newest first in `AgentActivityResponse`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentActivityItem {
    pub ts: String,
    pub tool: String,
    /// Permission profile, usually the harness slug (`claude-code`).
    pub profile: String,
    /// Display name: the MCP client name when known, else the harness name.
    pub client: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub query: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<String>,
    pub allowed: bool,
    pub captures: Vec<AgentActivityCapture>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentActivityResponse {
    pub items: Vec<AgentActivityItem>,
}
