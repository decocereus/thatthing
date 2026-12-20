//! `thing context`: a short block of the user's profile and saves about the current
//! project, printed for an agent to read. Claude Code runs it as a `SessionStart` hook
//! (`thing context --hook session-start`) and adds whatever it prints to the session.
//!
//! It only asks the running daemon, stays within about two seconds and 6,000 characters,
//! and prints nothing at all when the daemon is down, a request fails or there is
//! nothing to say. Set `THING_CONTEXT_DEBUG=1` to see why on stderr.

use clap::Args;
use serde_json::Value;
use std::io::{IsTerminal, Read};
use std::path::{Path, PathBuf};
use std::time::Duration;
use thatthing_core::{VaultPaths, remote_client_for_token};
use thatthing_daemon::resolve_stdio_daemon_url;
use thatthing_daemon::routes::context::{AgentContext, ContextSave as Save};

/// Most characters printed, about 1,500 tokens.
pub const MAX_CONTEXT_CHARS: usize = 6_000;
const MAX_TITLE_CHARS: usize = 120;
const MAX_INTENT_CHARS: usize = 200;
const MAX_HOOK_INPUT_BYTES: u64 = 1 << 20;
const TOTAL_BUDGET: Duration = Duration::from_secs(2);
const CONNECT_TIMEOUT: Duration = Duration::from_millis(300);
const REQUEST_TIMEOUT: Duration = Duration::from_millis(1_500);
const HEADING: &str =
    "That Thing (the user's personal library). Use brain_recall and brain_search for more.";

#[derive(Args)]
pub struct ContextArgs {
    /// Read a Claude Code hook event from stdin. Only `session-start` is supported.
    #[arg(long)]
    hook: Option<String>,
    /// Project to list saves for (defaults to the git repository of the current folder)
    #[arg(long)]
    project: Option<String>,
}

fn debug(msg: impl std::fmt::Display) {
    if std::env::var_os("THING_CONTEXT_DEBUG").is_some() {
        eprintln!("thing context: {msg}");
    }
}

/// Runs the command. Never fails: problems mean printing nothing.
pub async fn run(vault_root: &Path, args: ContextArgs) {
    let cwd = match args.hook.as_deref() {
        Some("session-start") => {
            let Some(cwd) = read_hook_cwd() else { return };
            Some(cwd)
        }
        Some(_) => {
            debug("unsupported hook");
            return;
        }
        None => None,
    }
    .or_else(|| std::env::current_dir().ok());
    let project = args
        .project
        .map(|p| p.trim().to_string())
        .filter(|p| !p.is_empty())
        .or_else(|| cwd.as_deref().and_then(project_name));
    match tokio::time::timeout(TOTAL_BUDGET, fetch(vault_root, project.as_deref())).await {
        Ok(Some(context)) => {
            let profile = profile_text(&context.profile);
            let block = render(profile.as_deref(), project.as_deref(), &context.saves);
            if !block.is_empty() {
                println!("{block}");
            }
        }
        Ok(None) => debug("no authorized context available"),
        Err(_) => debug("timed out"),
    }
}

/// The `cwd` of the hook event on stdin, if any. Reject missing or malformed events.
fn read_hook_cwd() -> Option<PathBuf> {
    let stdin = std::io::stdin();
    if stdin.is_terminal() {
        return None;
    }
    let mut raw = String::new();
    stdin
        .lock()
        .take(MAX_HOOK_INPUT_BYTES + 1)
        .read_to_string(&mut raw)
        .ok()?;
    if raw.len() as u64 > MAX_HOOK_INPUT_BYTES {
        return None;
    }
    hook_cwd(&raw)
}

pub fn hook_cwd(raw: &str) -> Option<PathBuf> {
    let event: Value = serde_json::from_str(raw).ok()?;
    let cwd = event.get("cwd")?.as_str()?.trim();
    (!cwd.is_empty()).then(|| PathBuf::from(cwd))
}

/// The folder holding `.git` at or above `start` (a file for worktrees and submodules).
pub fn git_root(start: &Path) -> Option<PathBuf> {
    start
        .ancestors()
        .find(|dir| dir.join(".git").exists())
        .map(Path::to_path_buf)
}

/// The project name for a folder: its git repository's folder name, else its own name.
pub fn project_name(cwd: &Path) -> Option<String> {
    let root = git_root(cwd).unwrap_or_else(|| cwd.to_path_buf());
    let name = root.file_name()?.to_string_lossy().trim().to_string();
    (!name.is_empty()).then_some(name)
}

async fn fetch(root: &Path, project: Option<&str>) -> Option<AgentContext> {
    let token = std::env::var("THING_CONTEXT_TOKEN")
        .ok()
        .filter(|s| !s.is_empty())?;
    // Do not forward a token to a different vault or an environment override.
    // The daemon independently checks the token and named rule on each request.
    let paths = VaultPaths::from_root(root);
    let base = resolve_stdio_daemon_url(root)?;
    if base
        != std::fs::read_to_string(paths.local_state_dir.join("daemon.url"))
            .ok()?
            .trim()
    {
        return None;
    }
    remote_client_for_token(&paths, &token).ok()??;
    let http = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(CONNECT_TIMEOUT)
        .timeout(REQUEST_TIMEOUT)
        .no_proxy()
        .build()
        .ok()?;
    let response = http
        .get(format!("{base}/api/context"))
        .bearer_auth(token)
        .query(&[("project", project)])
        .send()
        .await
        .ok()?;
    if response.status() != reqwest::StatusCode::OK {
        return None;
    }
    response.json().await.ok()
}

/// The saved profile, without blank template bullets.
fn profile_text(content: &str) -> Option<String> {
    let lines: Vec<&str> = content
        .lines()
        .map(str::trim_end)
        .filter(|l| !matches!(l.trim(), "-" | "*"))
        .collect();
    let has_facts = lines
        .iter()
        .any(|l| !l.trim().is_empty() && !l.trim_start().starts_with('#'));
    if !has_facts {
        return None;
    }
    let mut text = lines.join("\n");
    while text.contains("\n\n\n") {
        text = text.replace("\n\n\n", "\n\n");
    }
    Some(text.trim().to_string())
}

fn one_line(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn clip(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        return s.to_string();
    }
    let mut out: String = s.chars().take(max.saturating_sub(1)).collect();
    out.push('…');
    out
}

/// The printed block, at most `MAX_CONTEXT_CHARS` characters; empty when there is
/// nothing to say. The saves come first in the budget; the profile is cut to fit.
pub fn render(profile: Option<&str>, project: Option<&str>, saves: &[Save]) -> String {
    let saves_block = match project {
        Some(project) if !saves.is_empty() => {
            let mut block = format!("Saves about {}:", clip(&one_line(project), 80));
            for s in saves {
                block.push_str("\n- ");
                let title = one_line(&s.title);
                block.push_str(&clip(
                    if title.is_empty() { &s.id } else { &title },
                    MAX_TITLE_CHARS,
                ));
                if !s.intent.is_empty() {
                    block.push_str(&format!(
                        " (why: {})",
                        clip(&one_line(&s.intent), MAX_INTENT_CHARS)
                    ));
                }
                block.push_str(&format!(" [{}]", s.id));
            }
            Some(block)
        }
        _ => None,
    };
    let profile = profile.map(str::trim).filter(|p| !p.is_empty());
    if profile.is_none() && saves_block.is_none() {
        return String::new();
    }
    let fixed =
        HEADING.chars().count() + saves_block.as_deref().map_or(0, |b| b.chars().count() + 2);
    let mut out = HEADING.to_string();
    if let Some(profile) = profile {
        let room = MAX_CONTEXT_CHARS.saturating_sub(fixed + 2);
        if room > 40 {
            out.push_str("\n\n");
            out.push_str(&clip_lines(profile, room));
        }
    }
    if let Some(block) = saves_block {
        out.push_str("\n\n");
        out.push_str(&block);
    }
    clip(&out, MAX_CONTEXT_CHARS)
}

/// Cuts `text` to `max` characters at a line break where possible, ending in "…".
fn clip_lines(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_string();
    }
    let cut = clip(text, max);
    let body = cut.trim_end_matches('…');
    match body.rfind('\n') {
        Some(i) if i > max / 2 => format!("{}\n…", body[..i].trim_end()),
        _ => cut,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    fn save(n: usize) -> Save {
        Save {
            id: format!("01ID{n}"),
            title: format!("Title {n}"),
            intent: format!("reason {n}"),
        }
    }

    #[test]
    fn renders_heading_profile_and_saves() {
        let out = render(
            Some("# About Me\n- Builds That Thing\n"),
            Some("thatthing"),
            &[save(1), save(2)],
        );
        assert_eq!(
            out,
            format!(
                "{HEADING}\n\n# About Me\n- Builds That Thing\n\nSaves about thatthing:\n- Title 1 (why: reason 1) [01ID1]\n- Title 2 (why: reason 2) [01ID2]"
            )
        );
        let no_intent = Save {
            intent: String::new(),
            ..save(3)
        };
        assert!(render(None, Some("p"), &[no_intent]).ends_with("- Title 3 [01ID3]"));
        assert_eq!(render(None, Some("p"), &[]), "");
        assert_eq!(
            render(Some("  "), None, &[save(1)]),
            "",
            "saves need a project"
        );
    }

    #[test]
    fn output_is_bounded_and_keeps_the_saves() {
        let profile = "- a long fact about me that repeats\n".repeat(1_000);
        let long = Save {
            title: "t".repeat(5_000),
            intent: "i".repeat(5_000),
            ..save(1)
        };
        let out = render(
            Some(&profile),
            Some("proj"),
            &[long, save(2), save(3), save(4), save(5)],
        );
        assert!(
            out.chars().count() <= MAX_CONTEXT_CHARS,
            "{}",
            out.chars().count()
        );
        assert!(
            out.contains("\n…\n\nSaves about proj:"),
            "profile cut at a line"
        );
        assert!(out.ends_with("[01ID5]"));
    }

    #[test]
    fn profile_skips_the_empty_template() {
        assert_eq!(profile_text(thatthing_core::DEFAULT_PROFILE_TEMPLATE), None);
        assert_eq!(profile_text(""), None);
        assert_eq!(
            profile_text("# About Me\n- That Thing\n- \n").as_deref(),
            Some("# About Me\n- That Thing")
        );
    }

    #[test]
    fn saves_are_single_line_with_a_title_fallback() {
        let out = render(
            None,
            Some("p"),
            &[Save {
                title: " ".into(),
                intent: "for\nthe intro".into(),
                id: "B".into(),
            }],
        );
        assert!(out.ends_with("- B (why: for the intro) [B]"));
    }

    #[test]
    fn finds_the_git_root_and_project_name() {
        let tmp = TempDir::new().unwrap();
        let repo = tmp.path().join("tidepool");
        let deep = repo.join("src/ui");
        std::fs::create_dir_all(&deep).unwrap();
        std::fs::create_dir_all(repo.join(".git")).unwrap();
        assert_eq!(git_root(&deep).as_deref(), Some(repo.as_path()));
        assert_eq!(project_name(&deep).as_deref(), Some("tidepool"));

        let worktree = tmp.path().join("wt");
        std::fs::create_dir_all(&worktree).unwrap();
        std::fs::write(worktree.join(".git"), "gitdir: elsewhere").unwrap();
        assert_eq!(project_name(&worktree).as_deref(), Some("wt"));

        let plain = tmp.path().join("notes");
        std::fs::create_dir_all(&plain).unwrap();
        assert_eq!(project_name(&plain).as_deref(), Some("notes"));
        assert_eq!(project_name(Path::new("/")), None);
    }

    #[test]
    fn hook_input_is_tolerated() {
        assert_eq!(
            hook_cwd(r#"{"cwd": "/w/x", "session_id": "s", "source": "startup"}"#),
            Some(PathBuf::from("/w/x"))
        );
        assert_eq!(hook_cwd(r#"{"session_id": "s"}"#), None);
        assert_eq!(hook_cwd("not json"), None);
        assert_eq!(hook_cwd(""), None);
    }
}
