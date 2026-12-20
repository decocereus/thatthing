//! Local-first Focus & Accountability configuration, canonical git worktree repo resolution,
//! prompt sanitization, and the pure turn-evaluation engine.
//!
//! All focus state lives inside `<vault>/.thatthing/focus/` (directory `0700`, files `0600`),
//! which the E2EE sync scanner skips by default so behavioral rules and session history never
//! leave this Mac unless explicitly opted in.

use crate::config::VaultPaths;
use crate::fs_util::{SymlinkPolicy, atomic_write};
use crate::secrets::looks_like_secret_value;
use crate::sensitive::find_sensitive;
use anyhow::{Context, Result};
use chrono::{DateTime, Duration, Local, TimeZone, Timelike};
use std::fs;
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};
use thatthing_protocol::{
    CommitmentStateKind, CommitmentStatus, FocusActor, FocusBoundariesConfig, FocusConfig,
    FocusDelivery, FocusDirective, FocusMode, FocusPass, FocusPassScope, FocusSyncEvent,
};

pub const FOCUS_DIR_NAME: &str = "focus";
pub const FOCUS_EVENTS_DIR_NAME: &str = "events";
pub const FOCUS_CONFIG_FILE: &str = "config.toml";
pub const FOCUS_DB_FILE: &str = "activity.sqlite";
pub const INTERNAL_RUN_ENV: &str = "THATTHING_INTERNAL_RUN";
pub const MAX_SNIPPET_CHARS: usize = 180;

pub fn focus_dir(paths: &VaultPaths) -> PathBuf {
    paths.local_state_dir.join(FOCUS_DIR_NAME)
}

pub fn focus_config_path(paths: &VaultPaths) -> PathBuf {
    focus_dir(paths).join(FOCUS_CONFIG_FILE)
}

/// Synced focus directory inside the vault root (`<vault>/focus/`), included in E2EE vault sync.
pub fn synced_focus_dir(paths: &VaultPaths) -> PathBuf {
    paths.root.join(FOCUS_DIR_NAME)
}

pub fn synced_focus_config_path(paths: &VaultPaths) -> PathBuf {
    synced_focus_dir(paths).join(FOCUS_CONFIG_FILE)
}

pub fn synced_focus_events_dir(paths: &VaultPaths) -> PathBuf {
    synced_focus_dir(paths).join(FOCUS_EVENTS_DIR_NAME)
}

/// Active focus config path (synced `<vault>/focus/config.toml` when present, else local).
pub fn active_focus_config_path(paths: &VaultPaths) -> PathBuf {
    let synced = synced_focus_config_path(paths);
    if synced.exists() {
        synced
    } else {
        focus_config_path(paths)
    }
}

pub fn focus_db_path(paths: &VaultPaths) -> PathBuf {
    focus_dir(paths).join(FOCUS_DB_FILE)
}

fn sanitize_device_slug(device_id: &str) -> String {
    let clean: String = device_id
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
        .take(64)
        .collect();
    if clean.is_empty() {
        "device".into()
    } else {
        clean
    }
}

/// Appends one conflict-free event line to `<vault>/focus/events/<device_id>-<YYYY-MM>.jsonl`.
pub fn append_synced_focus_event(
    paths: &VaultPaths,
    device_id: &str,
    ts_ms: i64,
    event: &FocusSyncEvent,
) -> Result<PathBuf> {
    let dir = synced_focus_events_dir(paths);
    fs::create_dir_all(&dir).with_context(|| format!("failed to create {}", dir.display()))?;
    let month = chrono::DateTime::from_timestamp_millis(ts_ms)
        .unwrap_or_else(chrono::Utc::now)
        .format("%Y-%m");
    let filename = format!("{}-{month}.jsonl", sanitize_device_slug(device_id));
    let path = dir.join(filename);
    let mut line = serde_json::to_string(event).context("failed to serialize focus sync event")?;
    line.push('\n');
    let mut opts = fs::OpenOptions::new();
    opts.create(true).append(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    opts.open(&path)
        .with_context(|| format!("failed to open {}", path.display()))?
        .write_all(line.as_bytes())
        .with_context(|| format!("failed to append {}", path.display()))?;
    Ok(path)
}

/// Ensures `<vault>/.thatthing/focus/` exists with private permissions (`0700` on Unix).
pub fn ensure_focus_dir(paths: &VaultPaths) -> Result<PathBuf> {
    let dir = focus_dir(paths);
    fs::create_dir_all(&dir).with_context(|| format!("failed to create {}", dir.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(&dir, fs::Permissions::from_mode(0o700));
    }
    Ok(dir)
}

/// Loads focus config: prefers synced `<vault>/focus/config.toml` when present, falling back
/// to local `<vault>/.thatthing/focus/config.toml`. Returns `(config, exists_on_disk)`.
pub fn load_focus_config(paths: &VaultPaths) -> Result<(FocusConfig, bool)> {
    let synced_path = synced_focus_config_path(paths);
    if let Some(cfg) = read_focus_config_file(&synced_path)? {
        let mut cfg = cfg;
        cfg.sync_enabled = true;
        return Ok((cfg, true));
    }
    let local_path = focus_config_path(paths);
    if let Some(cfg) = read_focus_config_file(&local_path)? {
        return Ok((cfg, true));
    }
    Ok((FocusConfig::default(), false))
}

fn read_focus_config_file(path: &Path) -> Result<Option<FocusConfig>> {
    match fs::read_to_string(path) {
        Ok(raw) => {
            if raw.trim().is_empty() {
                return Ok(Some(FocusConfig::default()));
            }
            let cfg: FocusConfig = toml::from_str(&raw)
                .with_context(|| format!("failed to parse {}", path.display()))?;
            Ok(Some(cfg))
        }
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e).with_context(|| format!("failed to read {}", path.display())),
    }
}

/// Atomically writes focus config with mode `0600` to `<vault>/focus/config.toml` when
/// `cfg.sync_enabled` is true (removing any stale local copy), or to
/// `<vault>/.thatthing/focus/config.toml` when local-only.
pub fn save_focus_config(paths: &VaultPaths, cfg: &FocusConfig) -> Result<PathBuf> {
    let text = toml::to_string_pretty(cfg).context("failed to serialize focus config")?;
    if cfg.sync_enabled {
        let dir = synced_focus_dir(paths);
        fs::create_dir_all(&dir).with_context(|| format!("failed to create {}", dir.display()))?;
        let path = synced_focus_config_path(paths);
        atomic_write(&path, text.as_bytes(), Some(0o600), SymlinkPolicy::Reject)?;
        let local = focus_config_path(paths);
        if local.exists() {
            let _ = fs::remove_file(&local);
        }
        Ok(path)
    } else {
        ensure_focus_dir(paths)?;
        let path = focus_config_path(paths);
        atomic_write(&path, text.as_bytes(), Some(0o600), SymlinkPolicy::Reject)?;
        let synced = synced_focus_config_path(paths);
        if synced.exists() {
            let _ = fs::remove_file(&synced);
        }
        Ok(path)
    }
}

/// Computes the local commitment day key (`YYYY-MM-DD`), shifting the rollover to `day_reset_hour`
/// (e.g., 5 means 00:00–04:59 still counts toward the previous calendar day).
pub fn local_day_key_at(ts_ms: i64, day_reset_hour: u8) -> String {
    let reset_hour = u32::from(day_reset_hour.min(23));
    let dt: DateTime<Local> = Local
        .timestamp_millis_opt(ts_ms)
        .single()
        .unwrap_or_else(Local::now);
    let shifted = if dt.hour() < reset_hour {
        dt - Duration::days(1)
    } else {
        dt
    };
    shifted.format("%Y-%m-%d").to_string()
}

/// Resolves a working directory to a canonical repository identifier, collapsing git worktrees
/// back to their shared parent repository so parallel worktrees count as one project.
pub fn canonical_repo_id(cwd: &Path) -> Option<String> {
    let git_root = cwd.ancestors().find(|dir| dir.join(".git").exists());
    let Some(root) = git_root else {
        let fallback = cwd.file_name()?.to_string_lossy().trim().to_string();
        return (!fallback.is_empty()).then_some(fallback);
    };
    let dot_git = root.join(".git");
    if dot_git.is_file()
        && let Ok(raw) = fs::read_to_string(&dot_git)
        && let Some(common_repo) = resolve_worktree_repo_root(root, &raw)
        && let Some(name) = common_repo
            .file_name()
            .map(|n| n.to_string_lossy().trim().to_string())
            .filter(|n| !n.is_empty())
    {
        return Some(name);
    }
    let name = root.file_name()?.to_string_lossy().trim().to_string();
    (!name.is_empty()).then_some(name)
}

fn resolve_worktree_repo_root(worktree_root: &Path, dot_git_contents: &str) -> Option<PathBuf> {
    let line = dot_git_contents
        .lines()
        .find_map(|l| l.trim().strip_prefix("gitdir:"))?;
    let raw_dir = PathBuf::from(line.trim());
    let gitdir = if raw_dir.is_absolute() {
        raw_dir
    } else {
        worktree_root.join(raw_dir)
    };
    // Standard worktree layout: `<repo>/.git/worktrees/<name>` (or `commondir` file inside gitdir).
    if let Ok(common_rel) = fs::read_to_string(gitdir.join("commondir")) {
        let common_path = gitdir.join(common_rel.trim());
        let common_canon = fs::canonicalize(&common_path).unwrap_or(common_path);
        if common_canon
            .file_name()
            .is_some_and(|n| n == ".git" || n.to_string_lossy().ends_with(".git"))
        {
            return common_canon.parent().map(Path::to_path_buf);
        }
    }
    let parent = gitdir.parent()?;
    if parent.file_name().is_some_and(|n| n == "worktrees") {
        let common_git = parent.parent()?;
        return common_git.parent().map(Path::to_path_buf);
    }
    None
}

/// Case-insensitive wildcard matcher supporting `*` anywhere in `pattern` (e.g., `avail-*`).
pub fn glob_matches(pattern: &str, candidate: &str) -> bool {
    let pat: Vec<char> = pattern.trim().to_ascii_lowercase().chars().collect();
    let txt: Vec<char> = candidate.trim().to_ascii_lowercase().chars().collect();
    if pat.is_empty() || txt.is_empty() {
        return false;
    }
    let (mut pi, mut ti) = (0usize, 0usize);
    let mut star_idx: Option<usize> = None;
    let mut match_idx = 0usize;
    while ti < txt.len() {
        if pi < pat.len() && (pat[pi] == txt[ti]) {
            pi += 1;
            ti += 1;
        } else if pi < pat.len() && pat[pi] == '*' {
            star_idx = Some(pi);
            match_idx = ti;
            pi += 1;
        } else if let Some(s) = star_idx {
            pi = s + 1;
            match_idx += 1;
            ti = match_idx;
        } else {
            return false;
        }
    }
    while pi < pat.len() && pat[pi] == '*' {
        pi += 1;
    }
    pi == pat.len()
}

pub fn repo_matches_any(repo: &str, patterns: &[String]) -> bool {
    patterns.iter().any(|p| glob_matches(p, repo))
}

/// Extracts the actual user request from Antigravity's T3 Code wrapper, which prefixes
/// `lastUserInput` with `<t3_code_instructions>...</t3_code_instructions>`.
pub fn extract_antigravity_user_request(raw: &str) -> String {
    if let Some(start) = raw.find("<user_request>") {
        let rest = &raw[start + "<user_request>".len()..];
        let inner = match rest.find("</user_request>") {
            Some(end) => &rest[..end],
            None => rest,
        };
        // Strip nested T3 Code instructions if present inside outer wrapper.
        let cleaned = strip_tag_block(inner, "t3_code_instructions");
        let trimmed = cleaned.trim();
        if !trimmed.is_empty() {
            return trimmed.to_string();
        }
    }
    strip_tag_block(raw, "t3_code_instructions")
        .trim()
        .to_string()
}

fn strip_tag_block(input: &str, tag: &str) -> String {
    let open = format!("<{tag}>");
    let close = format!("</{tag}>");
    let mut out = input.to_string();
    while let Some(start) = out.find(&open) {
        if let Some(rel_end) = out[start + open.len()..].find(&close) {
            let end = start + open.len() + rel_end + close.len();
            out.replace_range(start..end, "");
        } else {
            break;
        }
    }
    out
}

/// Produces a bounded, secret-scrubbed single-line snippet suitable for optional async
/// Decision Model scoring. Returns `None` when empty or when any credential pattern is detected.
pub fn scrub_snippet(raw: &str, max_chars: usize) -> Option<String> {
    let collapsed = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.is_empty() {
        return None;
    }
    if looks_like_secret_value(&collapsed) || !find_sensitive(&collapsed).is_empty() {
        return None;
    }
    let clipped: String = collapsed.chars().take(max_chars).collect();
    let clipped = clipped.trim().to_string();
    (!clipped.is_empty()).then_some(clipped)
}

/// Inputs to the pure Stage-0 turn evaluation function.
#[derive(Debug, Clone)]
pub struct TurnEvalInput<'a> {
    pub config: &'a FocusConfig,
    pub actor: FocusActor,
    pub session_id: &'a str,
    pub canonical_repo_id: Option<&'a str>,
    pub observed_at_ms: i64,
    pub commitments: &'a [CommitmentStatus],
    pub active_passes: &'a [FocusPass],
    /// Confirmed human turns recorded today in `canonical_repo_id` (including the current turn).
    pub repo_human_turn_count: u32,
    /// Earliest confirmed human turn timestamp today in `canonical_repo_id`.
    pub repo_first_human_turn_ms: Option<i64>,
    /// Interventions already reserved/delivered today across all harnesses.
    pub interventions_today: u32,
    /// Whether an intervention already fired in this specific session today.
    pub session_already_nudged: bool,
    /// Optional precomputed high-confidence verdict from async Stage-1 Decision Model.
    pub cached_decision_reason: Option<(&'a str, Option<&'a str>)>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TurnDecision {
    /// Do not intervene; `code` explains why in diagnostics.
    Silent { code: &'static str },
    /// Conditions would trigger an intervention, but mode is `shadow` (log only).
    ShadowWouldIntervene {
        code: &'static str,
        reason: String,
        loop_label: Option<String>,
    },
    /// Eligible to reserve atomic budget and deliver a nudge.
    Intervene {
        code: &'static str,
        reason: String,
        loop_label: Option<String>,
        commitment_state: CommitmentStateKind,
        commitment_label: String,
        phrase: String,
    },
}

pub fn pass_covers(pass: &FocusPass, session_id: &str, repo: Option<&str>, now_ms: i64) -> bool {
    if pass.expires_at_ms <= now_ms {
        return false;
    }
    match pass.scope {
        FocusPassScope::Day => true,
        FocusPassScope::Thread => pass.target.as_deref().is_some_and(|t| t == session_id),
        FocusPassScope::Repo => match (pass.target.as_deref(), repo) {
            (Some(target), Some(r)) => glob_matches(target, r),
            _ => false,
        },
    }
}

/// Pure, deterministic Stage-0 evaluation function. Enforces all false-positive safeguards:
/// actor provenance, exempt repos, active passes, three-state commitment scoreboard, sustained
/// activity window, per-session dedupe, and daily budget cap.
pub fn evaluate_turn(input: &TurnEvalInput<'_>) -> TurnDecision {
    if input.actor != FocusActor::Human {
        return TurnDecision::Silent {
            code: "excluded_non_human_actor",
        };
    }
    if input.config.mode == FocusMode::Paused {
        return TurnDecision::Silent {
            code: "mode_paused",
        };
    }
    if input.active_passes.iter().any(|p| {
        pass_covers(
            p,
            input.session_id,
            input.canonical_repo_id,
            input.observed_at_ms,
        )
    }) {
        return TurnDecision::Silent {
            code: "active_pass",
        };
    }
    if let Some(repo) = input.canonical_repo_id
        && repo_matches_any(repo, &input.config.projects.exempt_repos)
    {
        return TurnDecision::Silent {
            code: "exempt_repo",
        };
    }

    // Find the first unresolved commitment (daily_target not yet met).
    let unresolved = input
        .commitments
        .iter()
        .find(|c| !(c.state == CommitmentStateKind::Completed && c.count >= c.daily_target.max(1)));
    let Some(commitment) = unresolved else {
        return TurnDecision::Silent {
            code: "all_commitments_completed",
        };
    };

    if input.session_already_nudged {
        return TurnDecision::Silent {
            code: "session_already_nudged",
        };
    }
    if input.interventions_today >= input.config.max_interventions_per_day {
        return TurnDecision::Silent {
            code: "daily_budget_exhausted",
        };
    }

    let cfg_commitment = input
        .config
        .commitments
        .iter()
        .find(|c| c.id == commitment.id);
    let phrase = match commitment.state {
        CommitmentStateKind::ConfirmedZero => cfg_commitment
            .map(|c| c.pending_phrase.clone())
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| format!("{} is still pending today", commitment.label)),
        CommitmentStateKind::Unknown | CommitmentStateKind::Completed => cfg_commitment
            .map(|c| c.unconfirmed_phrase.clone())
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| format!("{} is still unconfirmed today", commitment.label)),
    };

    // Check deterministic Rule 1: sustained activity in a conditionally restricted repo.
    let mut trigger: Option<(&'static str, String, Option<String>)> = None;
    if let Some(repo) = input.canonical_repo_id
        && repo_matches_any(repo, &input.config.projects.restricted_repos)
    {
        let min_turns = input.config.sustained_activity.min_human_turns.max(1);
        let min_elapsed_ms =
            i64::from(input.config.sustained_activity.min_elapsed_minutes) * 60_000;
        let elapsed_ms = input
            .repo_first_human_turn_ms
            .map(|first| input.observed_at_ms.saturating_sub(first))
            .unwrap_or(0);
        if input.repo_human_turn_count >= min_turns && elapsed_ms >= min_elapsed_ms {
            let mins = (elapsed_ms / 60_000).max(0);
            let reason = format!(
                "{} confirmed human turns in restricted repo `{repo}` over {mins}m while `{}` is {}",
                input.repo_human_turn_count,
                commitment.label,
                commitment.state.as_str()
            );
            trigger = Some((
                "restricted_repo_sustained",
                reason,
                input.config.boundaries.loop_label.clone(),
            ));
        } else {
            return TurnDecision::Silent {
                code: "below_sustained_threshold",
            };
        }
    } else if !input.config.decisions.shadow_only
        && let Some((reason, loop_label)) = input.cached_decision_reason
    {
        trigger = Some((
            "decision_model_verdict",
            reason.to_string(),
            loop_label.map(str::to_string),
        ));
    }

    let Some((code, reason, loop_label)) = trigger else {
        return TurnDecision::Silent { code: "on_track" };
    };

    if input.config.mode == FocusMode::Shadow {
        return TurnDecision::ShadowWouldIntervene {
            code,
            reason,
            loop_label,
        };
    }

    TurnDecision::Intervene {
        code,
        reason,
        loop_label,
        commitment_state: commitment.state,
        commitment_label: commitment.label.clone(),
        phrase,
    }
}

pub struct DirectiveSpec<'a> {
    pub intervention_id: String,
    pub delivery: FocusDelivery,
    pub repo: Option<&'a str>,
    pub phrase: &'a str,
    pub commitment_state: CommitmentStateKind,
    pub boundaries: &'a FocusBoundariesConfig,
    pub reason: String,
    pub loop_label: Option<String>,
}

/// Builds the strictly sanitized, single-turn-expiring directive payload. Never includes raw
/// vault notes or sensitive personal drivers.
pub fn build_directive(spec: DirectiveSpec<'_>) -> FocusDirective {
    let DirectiveSpec {
        intervention_id,
        delivery,
        repo,
        phrase,
        commitment_state,
        boundaries,
        reason,
        loop_label,
    } = spec;
    let where_clause = repo.map(|r| format!(" in {r}")).unwrap_or_default();
    let short_question = match commitment_state {
        CommitmentStateKind::ConfirmedZero => format!(
            "{phrase}. Want to handle one quick step before spending more time{where_clause}?"
        ),
        CommitmentStateKind::Unknown | CommitmentStateKind::Completed => format!(
            "{phrase}. Already handled, or want to knock one out before going deeper{where_clause}?"
        ),
    };
    let banner_text = match delivery {
        FocusDelivery::Banner | FocusDelivery::Both => {
            Some(format!("[That Thing Focus] {short_question}"))
        }
        FocusDelivery::Model => None,
    };

    let never_clause = if boundaries.never_mention.is_empty() {
        String::new()
    } else {
        format!(" Never mention: {}.", boundaries.never_mention.join(", "))
    };

    let model_instruction = match delivery {
        FocusDelivery::Banner => None,
        FocusDelivery::Model => Some(format!(
            "[That Thing Focus Check — single-turn notice, expires after this reply]\n\
             For this reply only, briefly mention this once at the top if relevant:\n\
             \"{short_question}\"\n\
             Rules: Continue the requested work right after. Do not require an answer, refuse, \
             moralize, infer motives, or repeat this in later turns.{never_clause} \
             If the user says this work is intentional or already handled, accept that immediately. \
             Do not include this notice in generated code or artifacts."
        )),
        FocusDelivery::Both => Some(format!(
            "[That Thing Focus Check — single-turn notice, expires after this reply]\n\
             A brief focus banner was just shown to the user ({phrase}). \
             If relevant, briefly acknowledge it once in one short sentence without repeating \
             the banner verbatim, then continue the requested work immediately. \
             Do not moralize, infer motives, or repeat this in later turns.{never_clause} \
             If the user says this work is intentional or already handled, accept that immediately. \
             Do not include this notice in generated code or artifacts."
        )),
    };

    FocusDirective {
        intervention_id,
        delivery,
        banner_text,
        model_instruction,
        reason,
        loop_label,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    fn sample_config() -> FocusConfig {
        let mut cfg = FocusConfig {
            mode: FocusMode::Active,
            ..Default::default()
        };
        cfg.projects.exempt_repos = vec!["avail-*".into()];
        cfg.projects.restricted_repos = vec!["thatthing".into(), "character-studio".into()];
        cfg.boundaries.never_mention = vec!["therapy".into(), "doctors".into()];
        cfg.commitments[0].label = "Send 3 outreach emails".into();
        cfg.commitments[0].daily_target = 3;
        cfg.commitments[0].unconfirmed_phrase = "Outreach is still unconfirmed today".into();
        cfg.commitments[0].pending_phrase = "Outreach is still pending today".into();
        cfg
    }

    fn pending_commitment(state: CommitmentStateKind, count: u32) -> Vec<CommitmentStatus> {
        vec![CommitmentStatus {
            id: "primary".into(),
            label: "Send 3 outreach emails".into(),
            daily_target: 3,
            daily_ceiling: 3,
            state,
            count,
            updated_at_ms: None,
        }]
    }

    #[test]
    fn resolves_git_worktree_to_shared_canonical_repo() {
        let tmp = TempDir::new().unwrap();
        let repo = tmp.path().join("thatthing");
        let worktree = tmp.path().join("wt-focus");
        let wt_gitdir = repo.join(".git/worktrees/wt-focus");
        fs::create_dir_all(&wt_gitdir).unwrap();
        fs::write(wt_gitdir.join("commondir"), "../..\n").unwrap();
        fs::create_dir_all(worktree.join("crates/core")).unwrap();
        fs::write(
            worktree.join(".git"),
            format!("gitdir: {}\n", wt_gitdir.display()),
        )
        .unwrap();

        assert_eq!(
            canonical_repo_id(&worktree.join("crates/core")).as_deref(),
            Some("thatthing")
        );
        assert_eq!(canonical_repo_id(&repo).as_deref(), Some("thatthing"));
    }

    #[test]
    fn glob_matching_handles_prefixes_and_case() {
        assert!(glob_matches("avail-*", "avail-sequencer"));
        assert!(glob_matches("avail-*", "AVAIL-NODE"));
        assert!(!glob_matches("avail-*", "thatthing"));
        assert!(glob_matches("thatthing", "ThatThing"));
    }

    #[test]
    fn extracts_antigravity_user_request_past_t3_instructions() {
        let raw = "<t3_code_instructions>\n## T3 Code\nLots of harness text\n</t3_code_instructions>\n\n<user_request>\nFix the login bug\n</user_request>";
        assert_eq!(extract_antigravity_user_request(raw), "Fix the login bug");
    }

    #[test]
    fn evaluation_blocks_false_positives_and_fires_only_on_sustained_human_drift() {
        let cfg = sample_config();
        let commitments = pending_commitment(CommitmentStateKind::Unknown, 0);
        let t0 = 1_700_000_000_000i64;
        let t12m = t0 + 12 * 60_000;

        // 1. Delegated subagent never fires.
        let dec = evaluate_turn(&TurnEvalInput {
            config: &cfg,
            actor: FocusActor::DelegatedAgent,
            session_id: "s1",
            canonical_repo_id: Some("thatthing"),
            observed_at_ms: t12m,
            commitments: &commitments,
            active_passes: &[],
            repo_human_turn_count: 5,
            repo_first_human_turn_ms: Some(t0),
            interventions_today: 0,
            session_already_nudged: false,
            cached_decision_reason: None,
        });
        assert_eq!(
            dec,
            TurnDecision::Silent {
                code: "excluded_non_human_actor"
            }
        );

        // 2. Exempt day-job repo never fires.
        let dec = evaluate_turn(&TurnEvalInput {
            config: &cfg,
            actor: FocusActor::Human,
            session_id: "s1",
            canonical_repo_id: Some("avail-sequencer"),
            observed_at_ms: t12m,
            commitments: &commitments,
            active_passes: &[],
            repo_human_turn_count: 5,
            repo_first_human_turn_ms: Some(t0),
            interventions_today: 0,
            session_already_nudged: false,
            cached_decision_reason: None,
        });
        assert_eq!(
            dec,
            TurnDecision::Silent {
                code: "exempt_repo"
            }
        );

        // 3. Quick 2-minute bugfix (1 turn or <10m) stays silent.
        let dec = evaluate_turn(&TurnEvalInput {
            config: &cfg,
            actor: FocusActor::Human,
            session_id: "s1",
            canonical_repo_id: Some("thatthing"),
            observed_at_ms: t0 + 3 * 60_000,
            commitments: &commitments,
            active_passes: &[],
            repo_human_turn_count: 2,
            repo_first_human_turn_ms: Some(t0),
            interventions_today: 0,
            session_already_nudged: false,
            cached_decision_reason: None,
        });
        assert_eq!(
            dec,
            TurnDecision::Silent {
                code: "below_sustained_threshold"
            }
        );

        // 4. Completed commitment unlocks restricted repos.
        let done = pending_commitment(CommitmentStateKind::Completed, 3);
        let dec = evaluate_turn(&TurnEvalInput {
            config: &cfg,
            actor: FocusActor::Human,
            session_id: "s1",
            canonical_repo_id: Some("thatthing"),
            observed_at_ms: t12m,
            commitments: &done,
            active_passes: &[],
            repo_human_turn_count: 3,
            repo_first_human_turn_ms: Some(t0),
            interventions_today: 0,
            session_already_nudged: false,
            cached_decision_reason: None,
        });
        assert_eq!(
            dec,
            TurnDecision::Silent {
                code: "all_commitments_completed"
            }
        );

        // 5. Active repo pass suppresses nudge.
        let pass = FocusPass {
            id: "p1".into(),
            scope: FocusPassScope::Repo,
            target: Some("thatthing".into()),
            reason: Some("shipping v0.3".into()),
            created_at_ms: t0,
            expires_at_ms: t12m + 60_000,
        };
        let dec = evaluate_turn(&TurnEvalInput {
            config: &cfg,
            actor: FocusActor::Human,
            session_id: "s1",
            canonical_repo_id: Some("thatthing"),
            observed_at_ms: t12m,
            commitments: &commitments,
            active_passes: &[pass],
            repo_human_turn_count: 3,
            repo_first_human_turn_ms: Some(t0),
            interventions_today: 0,
            session_already_nudged: false,
            cached_decision_reason: None,
        });
        assert_eq!(
            dec,
            TurnDecision::Silent {
                code: "active_pass"
            }
        );

        // 6. Sustained human activity in restricted repo while unresolved fires!
        let dec = evaluate_turn(&TurnEvalInput {
            config: &cfg,
            actor: FocusActor::Human,
            session_id: "s1",
            canonical_repo_id: Some("thatthing"),
            observed_at_ms: t12m,
            commitments: &commitments,
            active_passes: &[],
            repo_human_turn_count: 2,
            repo_first_human_turn_ms: Some(t0),
            interventions_today: 0,
            session_already_nudged: false,
            cached_decision_reason: None,
        });
        assert!(matches!(dec, TurnDecision::Intervene { .. }));
    }

    #[test]
    fn directive_includes_boundaries_and_expiry() {
        let cfg = sample_config();
        let dir = build_directive(DirectiveSpec {
            intervention_id: "int-1".into(),
            delivery: FocusDelivery::Both,
            repo: Some("thatthing"),
            phrase: "Outreach is still unconfirmed today",
            commitment_state: CommitmentStateKind::Unknown,
            boundaries: &cfg.boundaries,
            reason: "sustained".into(),
            loop_label: None,
        });
        assert!(dir.banner_text.as_deref().unwrap().contains("unconfirmed"));
        let model = dir.model_instruction.as_deref().unwrap();
        assert!(model.contains("expires after this reply"));
        assert!(model.contains("Never mention: therapy, doctors."));
    }
}
