//! `thing focus` and `thing focus-hook`:
//! - `thing focus-hook <claude|codex|antigravity> <event>` is the fast fail-open hook binary
//!   invoked on turn submission. It classifies `FocusActor`, resolves canonical git repos across
//!   worktrees, POSTs to the local daemon within a 250 ms total budget, and prints harness-exact
//!   JSON (always `{}` on timeout, daemon down, or silence).
//! - `thing focus ...` manages local focus configuration, daily commitment progress, passes,
//!   hooks, and Shadow/Active diagnostics.

use anyhow::{Context, Result, bail};
use clap::{Args, Subcommand};
use serde_json::{Value, json};
use std::io::{IsTerminal, Read};
use std::path::Path;
use std::time::Duration;
use thatthing_core::{
    INTERNAL_RUN_ENV, MAX_SNIPPET_CHARS, VaultPaths, active_focus_config_path, active_remote_vault,
    canonical_repo_id, default_device_label, extract_antigravity_user_request, focus_hooks_status,
    install_focus_hooks, load_focus_config, parse_focus_hook_harnesses, remove_focus_hooks,
    save_focus_config, scrub_snippet,
};
use thatthing_daemon::resolve_stdio_daemon_url;
use thatthing_protocol::{
    FocusActor, FocusConfig, FocusDelivery, FocusDiagnosticsResponse, FocusDirective,
    FocusFeedbackRequest, FocusFeedbackVerdict, FocusHookTargetStatus, FocusLogRequest, FocusMode,
    FocusModeRequest, FocusPass, FocusPassRequest, FocusPassScope, FocusStatusResponse,
    FocusSyncRequest, FocusTurnRequest, FocusTurnResponse,
};

const HOOK_TOTAL_BUDGET: Duration = Duration::from_millis(250);
const HOOK_REMOTE_TOTAL_BUDGET: Duration = Duration::from_millis(800);
const HOOK_CONNECT_TIMEOUT: Duration = Duration::from_millis(50);
const HOOK_REMOTE_CONNECT_TIMEOUT: Duration = Duration::from_millis(350);
const HOOK_REQUEST_TIMEOUT: Duration = Duration::from_millis(200);
const HOOK_REMOTE_REQUEST_TIMEOUT: Duration = Duration::from_millis(700);
const MAX_STDIN_BYTES: u64 = 1 << 20;

struct DaemonTarget {
    base_url: String,
    bearer: Option<String>,
    device_name: Option<String>,
    is_remote: bool,
}

fn resolve_focus_target(vault_root: &Path) -> Option<DaemonTarget> {
    if let Some(remote) = active_remote_vault() {
        return Some(DaemonTarget {
            base_url: remote.normalized_url(),
            bearer: (!remote.token.trim().is_empty()).then(|| remote.token.trim().to_string()),
            device_name: Some(remote.effective_device_name()),
            is_remote: true,
        });
    }
    resolve_stdio_daemon_url(vault_root).map(|base_url| DaemonTarget {
        base_url,
        bearer: None,
        device_name: Some(default_device_label()),
        is_remote: false,
    })
}

fn apply_auth(req: reqwest::RequestBuilder, target: &DaemonTarget) -> reqwest::RequestBuilder {
    match target.bearer.as_deref() {
        Some(tok) if !tok.is_empty() => req.bearer_auth(tok),
        _ => req,
    }
}

#[derive(Args)]
pub struct FocusHookArgs {
    /// Harness slug: claude, codex, or antigravity
    pub harness: String,
    /// Hook event name: user-prompt-submit or pre-invocation
    pub event: String,
}

#[derive(Subcommand)]
pub enum FocusCommand {
    /// Initialize `.thatthing/focus/config.toml` in Shadow Mode (local-only, never synced)
    Init {
        /// Daily #1 commitment label
        #[arg(long)]
        commitment: Option<String>,
        /// Daily target count (e.g., 3)
        #[arg(long, default_value_t = 1)]
        target: u32,
        /// Conditionally restricted repo globs (repeatable, e.g. --restrict thatthing)
        #[arg(long = "restrict")]
        restricted: Vec<String>,
        /// Always-exempt repo globs (repeatable, e.g. --exempt 'avail-*')
        #[arg(long = "exempt")]
        exempt: Vec<String>,
    },
    /// Show today's focus status, commitments, active passes, and installed hooks
    Status {
        #[arg(long)]
        json: bool,
    },
    /// Set focus mode (`shadow`, `active`, or `paused`)
    Mode {
        mode: String,
        #[arg(long)]
        delivery: Option<String>,
    },
    /// Set nudge delivery style (`model`, `banner`, or `both`)
    Delivery { delivery: String },
    /// Enable or disable cross-device E2EE Focus sync (`on` or `off`)
    Sync {
        /// `on` (moves config & per-device event logs into E2EE-synced `<vault>/focus/`) or `off`
        state: String,
    },
    /// Log completion progress on a daily commitment (idempotent)
    Done {
        /// Commitment ID (defaults to primary)
        commitment_id: Option<String>,
        #[arg(long, default_value_t = 1)]
        delta: u32,
        #[arg(long)]
        note: Option<String>,
    },
    /// Explicitly confirm a commitment is still pending today (`unknown` -> `confirmed_zero`)
    Pending { commitment_id: Option<String> },
    /// Reset a commitment back to `unknown` for today
    Reset { commitment_id: Option<String> },
    /// Grant an intentional pass so restricted repos stay quiet for a window
    Pass {
        /// Scope: `repo`, `day`, or `thread`
        #[arg(long, default_value = "repo")]
        scope: String,
        /// Repo name/glob or session ID (defaults to current folder's canonical git repo for `repo`)
        #[arg(long)]
        target: Option<String>,
        /// Duration in minutes (default 120)
        #[arg(long, default_value_t = 120)]
        mins: u32,
        #[arg(long)]
        reason: Option<String>,
    },
    /// Manage Focus turn hooks across Claude Code, Codex, and Antigravity
    Hooks {
        #[command(subcommand)]
        command: FocusHooksCommand,
    },
    /// Record feedback on an intervention (`helpful`, `false-positive`, `bad-timing`)
    Feedback {
        intervention_id: String,
        verdict: String,
    },
    /// Inspect recent observed turns, excluded non-human turns, and Decision Model scores
    Diagnostics {
        #[arg(short, long, default_value_t = 25)]
        limit: usize,
        #[arg(long)]
        json: bool,
    },
}

#[derive(Subcommand)]
pub enum FocusHooksCommand {
    Status {
        #[arg(long)]
        json: bool,
    },
    Install {
        #[arg(long = "harness")]
        harnesses: Vec<String>,
        #[arg(long)]
        json: bool,
    },
    Remove {
        #[arg(long = "harness")]
        harnesses: Vec<String>,
        #[arg(long)]
        json: bool,
    },
}

fn hook_debug(msg: impl std::fmt::Display) {
    if std::env::var_os("THING_FOCUS_DEBUG").is_some() {
        eprintln!("thing focus-hook: {msg}");
    }
}

fn read_stdin_json() -> Value {
    let stdin = std::io::stdin();
    if stdin.is_terminal() {
        return json!({});
    }
    let mut raw = String::new();
    if stdin
        .lock()
        .take(MAX_STDIN_BYTES)
        .read_to_string(&mut raw)
        .is_err()
    {
        return json!({});
    }
    serde_json::from_str(&raw).unwrap_or_else(|_| json!({}))
}

pub fn classify_actor_from(
    harness: &str,
    stdin: &Value,
    env_get: &dyn Fn(&str) -> Option<String>,
) -> FocusActor {
    if env_get(INTERNAL_RUN_ENV)
        .as_deref()
        .is_some_and(|v| v == "1" || v.eq_ignore_ascii_case("true"))
    {
        return FocusActor::Internal;
    }
    let t3_thread_id = env_get("T3CODE_THREAD_ID");
    if t3_thread_id
        .as_deref()
        .is_some_and(|id| id.starts_with("thread:delegated-task:") || id.starts_with("mcp:launch:"))
    {
        return FocusActor::DelegatedAgent;
    }
    // Outside T3 Code (standalone CLI), `CLAUDE_CODE_CHILD_SESSION=1` or
    // `CLAUDE_CODE_SESSION_ATTENDED=0` identifies unattended/subagent runs.
    // Inside T3 Code, the Claude Agent SDK sets both env vars for *every* session
    // (including top-level human threads), so T3 provenance relies on `T3CODE_THREAD_ID`,
    // `prompt_source`, and inter-thread prompt prefixes instead.
    if t3_thread_id.is_none()
        && (env_get("CLAUDE_CODE_CHILD_SESSION").as_deref() == Some("1")
            || env_get("CLAUDE_CODE_SESSION_ATTENDED").as_deref() == Some("0"))
    {
        return FocusActor::DelegatedAgent;
    }
    if let Some(src) = stdin
        .get("promptSource")
        .or_else(|| stdin.get("prompt_source"))
        .and_then(Value::as_str)
    {
        let s = src.trim().to_ascii_lowercase();
        if matches!(s.as_str(), "scheduled" | "cron" | "timer") {
            return FocusActor::Scheduled;
        }
        if matches!(
            s.as_str(),
            "subagent" | "delegated" | "agent" | "inter_session" | "background"
        ) {
            return FocusActor::DelegatedAgent;
        }
    }
    if let Some(prompt) = stdin.get("prompt").and_then(Value::as_str)
        && prompt
            .trim_start()
            .starts_with("[T3 Code: the agent in T3 thread")
    {
        return FocusActor::DelegatedAgent;
    }
    if harness == "antigravity" {
        let conv = stdin
            .get("conversationId")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let root = stdin
            .get("rootConversationId")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty());
        if let (Some(c), Some(r)) = (conv, root)
            && c != r
        {
            return FocusActor::DelegatedAgent;
        }
    }
    FocusActor::Human
}

pub fn format_hook_output(harness: &str, directive: &FocusDirective) -> Value {
    match harness {
        "claude" | "codex" => {
            let mut out = serde_json::Map::new();
            if let Some(banner) = directive.banner_text.as_deref() {
                out.insert("systemMessage".into(), json!(banner));
            }
            if let Some(model) = directive.model_instruction.as_deref() {
                out.insert(
                    "hookSpecificOutput".into(),
                    json!({
                        "hookEventName": "UserPromptSubmit",
                        "additionalContext": model,
                    }),
                );
            }
            Value::Object(out)
        }
        "antigravity" => {
            // Phase 0 proved T3 Code ACP ignores `metadata.user_markdown` when `systemMessage` is
            // empty, so Antigravity always emits a concise `systemMessage` text step (and adds
            // `user_markdown` when a banner was also requested).
            let model_text = directive
                .model_instruction
                .clone()
                .or_else(|| {
                    directive.banner_text.as_deref().map(|b| {
                        format!(
                            "[That Thing Focus Check — single-turn notice, expires after this reply]\n\
                             Briefly mention once at the top if relevant: \"{b}\"\n\
                             Continue the user's request right after and do not repeat in later turns."
                        )
                    })
                })
                .unwrap_or_default();
            if model_text.is_empty() {
                return json!({});
            }
            let mut step = serde_json::Map::new();
            step.insert("systemMessage".into(), json!(model_text));
            if let Some(banner) = directive.banner_text.as_deref() {
                step.insert("metadata".into(), json!({ "user_markdown": banner }));
            }
            json!({
                "injectSteps": [{ "systemMessage": Value::Object(step) }]
            })
        }
        _ => json!({}),
    }
}

/// Fast, strictly fail-open turn hook entry point (`thing focus-hook <harness> <event>`).
pub async fn run_focus_hook(vault_root: &Path, args: FocusHookArgs) {
    let harness = args.harness.trim().to_ascii_lowercase();
    let event = args.event.trim().to_ascii_lowercase();
    let stdin = read_stdin_json();

    // Antigravity `PreInvocation` fires before every model call in a turn; only evaluate turn start.
    if harness == "antigravity"
        && event == "pre-invocation"
        && stdin
            .get("invocationNum")
            .and_then(Value::as_u64)
            .unwrap_or(0)
            != 0
    {
        println!("{{}}");
        return;
    }

    let Some(target) = resolve_focus_target(vault_root) else {
        hook_debug("no running daemon or remote vault configured");
        println!("{{}}");
        return;
    };

    let observed_at_ms = chrono::Utc::now().timestamp_millis();
    let env_get = |k: &str| std::env::var(k).ok();
    let actor = classify_actor_from(&harness, &stdin, &env_get);

    let cwd_str = stdin
        .get("cwd")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .or_else(|| {
            std::env::current_dir()
                .ok()
                .map(|p| p.to_string_lossy().to_string())
        });
    let canonical_repo = cwd_str
        .as_deref()
        .map(Path::new)
        .and_then(canonical_repo_id);

    let (session_id, root_session_id, turn_id, event_id, model, raw_prompt) = match harness.as_str()
    {
        "antigravity" => {
            let sid = stdin
                .get("conversationId")
                .and_then(Value::as_str)
                .unwrap_or("unknown")
                .to_string();
            let root = stdin
                .get("rootConversationId")
                .and_then(Value::as_str)
                .map(str::to_string);
            let step = stdin
                .get("initialNumSteps")
                .and_then(Value::as_u64)
                .map(|n| n.to_string())
                .unwrap_or_else(|| observed_at_ms.to_string());
            let eid = format!("antigravity:{sid}:{step}");
            let model = stdin
                .get("modelName")
                .and_then(Value::as_str)
                .map(str::to_string);
            let prompt = stdin
                .get("lastUserInput")
                .and_then(Value::as_str)
                .map(extract_antigravity_user_request);
            (sid, root, Some(step), eid, model, prompt)
        }
        "codex" => {
            let sid = stdin
                .get("session_id")
                .or_else(|| stdin.get("thread_id"))
                .and_then(Value::as_str)
                .unwrap_or("unknown")
                .to_string();
            let tid = stdin
                .get("turn_id")
                .or_else(|| stdin.get("prompt_id"))
                .and_then(Value::as_str)
                .map(str::to_string);
            let eid = format!(
                "codex:{sid}:{}",
                tid.as_deref()
                    .map(str::to_string)
                    .unwrap_or_else(|| observed_at_ms.to_string())
            );
            let model = stdin
                .get("model")
                .and_then(Value::as_str)
                .map(str::to_string);
            let prompt = stdin
                .get("prompt")
                .and_then(Value::as_str)
                .map(str::to_string);
            (sid, None, tid, eid, model, prompt)
        }
        _ => {
            let sid = stdin
                .get("session_id")
                .and_then(Value::as_str)
                .unwrap_or("unknown")
                .to_string();
            let pid = stdin
                .get("prompt_id")
                .and_then(Value::as_str)
                .map(str::to_string);
            let eid = format!(
                "claude:{sid}:{}",
                pid.as_deref()
                    .map(str::to_string)
                    .unwrap_or_else(|| observed_at_ms.to_string())
            );
            let prompt = stdin
                .get("prompt")
                .and_then(Value::as_str)
                .map(str::to_string);
            (sid, None, pid, eid, None, prompt)
        }
    };

    let snippet = raw_prompt
        .as_deref()
        .and_then(|p| scrub_snippet(p, MAX_SNIPPET_CHARS));

    let payload = FocusTurnRequest {
        event_id,
        device_name: target.device_name.clone(),
        harness: harness.clone(),
        session_id,
        root_session_id,
        turn_id,
        actor,
        canonical_repo_id: canonical_repo,
        cwd: cwd_str,
        model,
        snippet,
        observed_at_ms,
    };

    let budget = if target.is_remote {
        HOOK_REMOTE_TOTAL_BUDGET
    } else {
        HOOK_TOTAL_BUDGET
    };
    let out = match tokio::time::timeout(budget, post_turn(&target, &payload)).await {
        Ok(Some(resp)) => match resp.directive.as_ref() {
            Some(dir) => format_hook_output(&harness, dir),
            None => json!({}),
        },
        Ok(None) => json!({}),
        Err(_) => {
            hook_debug("timed out waiting for daemon");
            json!({})
        }
    };
    println!(
        "{}",
        serde_json::to_string(&out).unwrap_or_else(|_| "{}".into())
    );
}

async fn post_turn(target: &DaemonTarget, payload: &FocusTurnRequest) -> Option<FocusTurnResponse> {
    let mut builder = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(if target.is_remote {
            HOOK_REMOTE_CONNECT_TIMEOUT
        } else {
            HOOK_CONNECT_TIMEOUT
        })
        .timeout(if target.is_remote {
            HOOK_REMOTE_REQUEST_TIMEOUT
        } else {
            HOOK_REQUEST_TIMEOUT
        });
    if !target.is_remote {
        builder = builder.no_proxy();
    }
    let http = builder.build().ok()?;
    let resp = apply_auth(
        http.post(format!("{}/api/v1/focus/turn", target.base_url)),
        target,
    )
    .json(payload)
    .send()
    .await
    .ok()?;
    if !resp.status().is_success() {
        hook_debug(format!("daemon returned {}", resp.status()));
        return None;
    }
    resp.json::<FocusTurnResponse>().await.ok()
}

fn daemon_http(is_remote: bool) -> Result<reqwest::Client> {
    let mut builder = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(Duration::from_millis(if is_remote { 3000 } else { 500 }))
        .timeout(Duration::from_secs(if is_remote { 15 } else { 5 }));
    if !is_remote {
        builder = builder.no_proxy();
    }
    Ok(builder.build()?)
}

fn require_daemon_target(vault_root: &Path) -> Result<DaemonTarget> {
    resolve_focus_target(vault_root)
        .context("That Thing daemon is not running and no remote vault is configured; start `thing daemon` or run `thing remote connect`")
}

pub async fn run_focus(vault_root: &Path, command: FocusCommand) -> Result<()> {
    let paths = VaultPaths::from_root(vault_root);
    match command {
        FocusCommand::Init {
            commitment,
            target,
            restricted,
            exempt,
        } => {
            let (mut cfg, existed) = load_focus_config(&paths)?;
            if !existed {
                cfg = FocusConfig::default();
            }
            if let Some(label) = commitment {
                let first = cfg.commitments.first_mut().expect("default commitment");
                first.label = label.clone();
                first.unconfirmed_phrase = format!("{label} is still unconfirmed today");
                first.pending_phrase = format!("{label} is still pending today");
            }
            if let Some(first) = cfg.commitments.first_mut() {
                first.daily_target = target.max(1);
                first.daily_ceiling = first.daily_ceiling.max(first.daily_target);
            }
            if !restricted.is_empty() {
                cfg.projects.restricted_repos = restricted;
            }
            if !exempt.is_empty() {
                cfg.projects.exempt_repos = exempt;
            }
            let saved = save_focus_config(&paths, &cfg)?;
            println!("Saved local focus config: {}", saved.display());
            println!(
                "  Mode:       {} (soak first, then run `thing focus mode active`)",
                cfg.mode.as_str()
            );
            println!("  Delivery:   {}", cfg.delivery.as_str());
            if let Some(c) = cfg.commitments.first() {
                println!("  Commitment: {} (target {}/day)", c.label, c.daily_target);
            }
            println!(
                "  Restricted: {}",
                if cfg.projects.restricted_repos.is_empty() {
                    "(none)".into()
                } else {
                    cfg.projects.restricted_repos.join(", ")
                }
            );
            println!(
                "  Exempt:     {}",
                if cfg.projects.exempt_repos.is_empty() {
                    "(none)".into()
                } else {
                    cfg.projects.exempt_repos.join(", ")
                }
            );
        }
        FocusCommand::Status { json } => {
            let target = require_daemon_target(vault_root)?;
            let mut status: FocusStatusResponse = apply_auth(
                daemon_http(target.is_remote)?
                    .get(format!("{}/api/v1/focus/status", target.base_url)),
                &target,
            )
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
            if target.is_remote
                && let (Some(home), Ok(exe), Ok(abs_vault)) = (
                    dirs::home_dir(),
                    std::env::current_exe(),
                    std::path::absolute(vault_root),
                )
            {
                status.hooks =
                    focus_hooks_status(&home, &exe.to_string_lossy(), &abs_vault.to_string_lossy());
            }
            if json {
                println!("{}", serde_json::to_string_pretty(&status)?);
            } else {
                let source = if target.is_remote {
                    target.base_url.clone()
                } else {
                    active_focus_config_path(&paths).display().to_string()
                };
                print_status(&status, &source);
            }
        }
        FocusCommand::Mode { mode, delivery } => {
            let parsed = FocusMode::parse(&mode).with_context(|| {
                format!("invalid mode `{mode}` (use shadow, active, or paused)")
            })?;
            let parsed_del = match delivery {
                Some(d) => Some(FocusDelivery::parse(&d).with_context(|| {
                    format!("invalid delivery `{d}` (use model, banner, or both)")
                })?),
                None => None,
            };
            if let Some(target) = resolve_focus_target(vault_root) {
                let status: FocusStatusResponse = apply_auth(
                    daemon_http(target.is_remote)?
                        .post(format!("{}/api/v1/focus/mode", target.base_url)),
                    &target,
                )
                .json(&FocusModeRequest {
                    mode: parsed,
                    delivery: parsed_del,
                })
                .send()
                .await?
                .error_for_status()?
                .json()
                .await?;
                let source = if target.is_remote {
                    target.base_url.clone()
                } else {
                    active_focus_config_path(&paths).display().to_string()
                };
                print_status(&status, &source);
            } else {
                let (mut cfg, _) = load_focus_config(&paths)?;
                cfg.mode = parsed;
                if let Some(d) = parsed_del {
                    cfg.delivery = d;
                }
                save_focus_config(&paths, &cfg)?;
                println!(
                    "Focus mode set to `{}` (delivery: `{}`).",
                    cfg.mode.as_str(),
                    cfg.delivery.as_str()
                );
            }
        }
        FocusCommand::Delivery { delivery } => {
            let parsed = FocusDelivery::parse(&delivery).with_context(|| {
                format!("invalid delivery `{delivery}` (use model, banner, or both)")
            })?;
            let (mut cfg, _) = load_focus_config(&paths)?;
            cfg.delivery = parsed;
            save_focus_config(&paths, &cfg)?;
            println!("Focus delivery set to `{}`.", cfg.delivery.as_str());
        }
        FocusCommand::Sync { state } => {
            let enabled = match state.trim().to_ascii_lowercase().as_str() {
                "on" | "true" | "1" | "enable" | "enabled" => true,
                "off" | "false" | "0" | "disable" | "disabled" => false,
                other => bail!("invalid sync state `{other}` (use `on` or `off`)"),
            };
            if let Some(target) = resolve_focus_target(vault_root) {
                let status: FocusStatusResponse = apply_auth(
                    daemon_http(target.is_remote)?
                        .post(format!("{}/api/v1/focus/sync", target.base_url)),
                    &target,
                )
                .json(&FocusSyncRequest { enabled })
                .send()
                .await?
                .error_for_status()?
                .json()
                .await?;
                let source = if target.is_remote {
                    target.base_url.clone()
                } else {
                    active_focus_config_path(&paths).display().to_string()
                };
                print_status(&status, &source);
            } else {
                let (mut cfg, _) = load_focus_config(&paths)?;
                cfg.sync_enabled = enabled;
                let saved = save_focus_config(&paths, &cfg)?;
                println!(
                    "Focus E2EE sync {} (config: {}).",
                    if enabled { "enabled" } else { "disabled" },
                    saved.display()
                );
            }
        }
        FocusCommand::Done {
            commitment_id,
            delta,
            note,
        } => {
            let target = require_daemon_target(vault_root)?;
            let status: FocusStatusResponse = apply_auth(
                daemon_http(target.is_remote)?
                    .post(format!("{}/api/v1/focus/log", target.base_url)),
                &target,
            )
            .json(&FocusLogRequest {
                commitment_id,
                action: "done".into(),
                delta: Some(delta.max(1)),
                source: Some("cli".into()),
                note,
                event_id: None,
            })
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
            let source = if target.is_remote {
                target.base_url.clone()
            } else {
                active_focus_config_path(&paths).display().to_string()
            };
            print_status(&status, &source);
        }
        FocusCommand::Pending { commitment_id } => {
            let target = require_daemon_target(vault_root)?;
            let status: FocusStatusResponse = apply_auth(
                daemon_http(target.is_remote)?
                    .post(format!("{}/api/v1/focus/log", target.base_url)),
                &target,
            )
            .json(&FocusLogRequest {
                commitment_id,
                action: "pending".into(),
                delta: None,
                source: Some("cli".into()),
                note: None,
                event_id: None,
            })
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
            let source = if target.is_remote {
                target.base_url.clone()
            } else {
                active_focus_config_path(&paths).display().to_string()
            };
            print_status(&status, &source);
        }
        FocusCommand::Reset { commitment_id } => {
            let target = require_daemon_target(vault_root)?;
            let status: FocusStatusResponse = apply_auth(
                daemon_http(target.is_remote)?
                    .post(format!("{}/api/v1/focus/log", target.base_url)),
                &target,
            )
            .json(&FocusLogRequest {
                commitment_id,
                action: "reset".into(),
                delta: None,
                source: Some("cli".into()),
                note: None,
                event_id: None,
            })
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
            let source = if target.is_remote {
                target.base_url.clone()
            } else {
                active_focus_config_path(&paths).display().to_string()
            };
            print_status(&status, &source);
        }
        FocusCommand::Pass {
            scope,
            target,
            mins,
            reason,
        } => {
            let scope = FocusPassScope::parse(&scope).with_context(|| {
                format!("invalid pass scope `{scope}` (use repo, day, or thread)")
            })?;
            let resolved_target = match scope {
                FocusPassScope::Day => None,
                FocusPassScope::Repo => target.or_else(|| {
                    std::env::current_dir()
                        .ok()
                        .as_deref()
                        .and_then(canonical_repo_id)
                }),
                FocusPassScope::Thread => target,
            };
            let daemon = require_daemon_target(vault_root)?;
            let pass: FocusPass = apply_auth(
                daemon_http(daemon.is_remote)?
                    .post(format!("{}/api/v1/focus/pass", daemon.base_url)),
                &daemon,
            )
            .json(&FocusPassRequest {
                scope,
                target: resolved_target,
                duration_minutes: Some(mins),
                reason,
            })
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
            println!(
                "Granted {} pass ({}) for {}m [{}]",
                pass.scope.as_str(),
                pass.target.as_deref().unwrap_or("all"),
                mins,
                pass.id
            );
        }
        FocusCommand::Hooks { command } => {
            let home = dirs::home_dir().context("could not find home directory")?;
            let bin = std::env::current_exe()?.to_string_lossy().to_string();
            let vault = std::path::absolute(vault_root)?
                .to_string_lossy()
                .to_string();
            let (list, json_out) = match command {
                FocusHooksCommand::Status { json } => {
                    (focus_hooks_status(&home, &bin, &vault), json)
                }
                FocusHooksCommand::Install { harnesses, json } => {
                    let parsed = parse_focus_hook_harnesses(&harnesses)?;
                    (install_focus_hooks(&home, &bin, &vault, &parsed), json)
                }
                FocusHooksCommand::Remove { harnesses, json } => {
                    let parsed = parse_focus_hook_harnesses(&harnesses)?;
                    (remove_focus_hooks(&home, &bin, &vault, &parsed), json)
                }
            };
            if json_out {
                println!("{}", serde_json::to_string_pretty(&list)?);
            } else {
                print_hooks(&list);
            }
            if list.iter().any(|h| h.error.is_some()) {
                bail!("one or more focus hooks could not be updated");
            }
        }
        FocusCommand::Feedback {
            intervention_id,
            verdict,
        } => {
            let parsed = FocusFeedbackVerdict::parse(&verdict).with_context(|| {
                format!("invalid verdict `{verdict}` (use helpful, false-positive, or bad-timing)")
            })?;
            let target = require_daemon_target(vault_root)?;
            let resp: Value = apply_auth(
                daemon_http(target.is_remote)?
                    .post(format!("{}/api/v1/focus/feedback", target.base_url)),
                &target,
            )
            .json(&FocusFeedbackRequest {
                intervention_id: intervention_id.clone(),
                verdict: parsed,
            })
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
            if resp.get("updated").and_then(Value::as_bool) == Some(true) {
                println!(
                    "Recorded `{}` feedback for {intervention_id}.",
                    parsed.as_str()
                );
            } else {
                bail!("intervention `{intervention_id}` not found");
            }
        }
        FocusCommand::Diagnostics { limit, json } => {
            let target = require_daemon_target(vault_root)?;
            let diag: FocusDiagnosticsResponse = apply_auth(
                daemon_http(target.is_remote)?.get(format!(
                    "{}/api/v1/focus/diagnostics?limit={limit}",
                    target.base_url
                )),
                &target,
            )
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
            if json {
                println!("{}", serde_json::to_string_pretty(&diag)?);
            } else {
                print_diagnostics(&diag);
            }
        }
    }
    Ok(())
}

fn print_status(status: &FocusStatusResponse, cfg_source: &str) {
    println!(
        "Focus [{}] — day {} (delivery: {}, sync: {}, nudges: {}/{}, decisions: {})",
        status.mode.as_str(),
        status.day_key,
        status.delivery.as_str(),
        if status.sync_enabled { "on" } else { "off" },
        status.interventions_today,
        status.max_interventions_per_day,
        status.decisions_provider,
    );
    println!("  Config: {cfg_source}");
    for c in &status.commitments {
        println!(
            "  Commitment [{}]: {} — {} ({}/{})",
            c.id,
            c.label,
            c.state.as_str(),
            c.count,
            c.daily_target
        );
    }
    if !status.active_passes.is_empty() {
        for p in &status.active_passes {
            let rem_mins =
                ((p.expires_at_ms - chrono::Utc::now().timestamp_millis()).max(0)) / 60_000;
            println!(
                "  Pass [{}]: {} {} ({}m left){}",
                p.id,
                p.scope.as_str(),
                p.target.as_deref().unwrap_or("all"),
                rem_mins,
                p.reason
                    .as_deref()
                    .map(|r| format!(" — {r}"))
                    .unwrap_or_default()
            );
        }
    }
    print_hooks(&status.hooks);
}

fn print_hooks(hooks: &[FocusHookTargetStatus]) {
    println!("  Hooks:");
    for h in hooks {
        let state = match (&h.error, h.installed, h.detected) {
            (Some(e), ..) => format!("error: {e}"),
            (None, true, _) => "installed".into(),
            (None, false, true) => "not installed".into(),
            (None, false, false) => "not detected".into(),
        };
        println!(
            "    {:<14} {:<18} {}",
            h.display_name, state, h.settings_file
        );
    }
}

fn print_diagnostics(diag: &FocusDiagnosticsResponse) {
    println!(
        "Focus Diagnostics — day {} (mode: {})",
        diag.day_key,
        diag.mode.as_str()
    );
    println!("  Recent turns ({}):", diag.recent_turns.len());
    for t in &diag.recent_turns {
        let dev = t.device_name.as_deref().unwrap_or("local");
        println!(
            "    {:12} {:11} {:15} repo={:<18} -> {}",
            dev,
            t.harness,
            t.actor.as_str(),
            t.canonical_repo_id.as_deref().unwrap_or("-"),
            t.decision
        );
    }
    if !diag.recent_interventions.is_empty() {
        println!(
            "  Recent interventions ({}):",
            diag.recent_interventions.len()
        );
        for i in &diag.recent_interventions {
            println!(
                "    [{}] {:10} {:11} repo={:<16} {}",
                i.id,
                i.status,
                i.harness,
                i.canonical_repo_id.as_deref().unwrap_or("-"),
                i.reason
            );
        }
    }
    if !diag.recent_decision_evals.is_empty() {
        println!(
            "  Decision Model evals ({}):",
            diag.recent_decision_evals.len()
        );
        for e in &diag.recent_decision_evals {
            println!(
                "    {} intent={:<28} refuge={:.2} stall={:.2} exc={:.2} score={:.1} nudge={}",
                e.provider,
                e.activity_intent.as_deref().unwrap_or("-"),
                e.p_refuge.unwrap_or(0.0),
                e.p_stalling.unwrap_or(0.0),
                e.p_exception.unwrap_or(0.0),
                e.nudge_score.unwrap_or(0.0),
                e.would_nudge
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    #[test]
    fn classifies_t3_delegated_and_internal_runs_as_non_human() {
        let mut env = HashMap::new();
        env.insert(
            "T3CODE_THREAD_ID",
            "thread:delegated-task:command%3Amcp%3Aabc",
        );
        let actor = classify_actor_from(
            "antigravity",
            &json!({"conversationId": "a", "rootConversationId": "a"}),
            &|k| env.get(k).map(|s| (*s).to_string()),
        );
        assert_eq!(actor, FocusActor::DelegatedAgent);

        let mut env2 = HashMap::new();
        env2.insert(INTERNAL_RUN_ENV, "1");
        assert_eq!(
            classify_actor_from("claude", &json!({}), &|k| env2
                .get(k)
                .map(|s| (*s).to_string())),
            FocusActor::Internal
        );

        assert_eq!(
            classify_actor_from(
                "antigravity",
                &json!({"conversationId": "child", "rootConversationId": "root"}),
                &|_| None
            ),
            FocusActor::DelegatedAgent
        );

        assert_eq!(
            classify_actor_from("claude", &json!({"prompt": "help me ship"}), &|_| None),
            FocusActor::Human
        );

        // Top-level T3 Code Claude threads run under Claude Agent SDK with CHILD_SESSION=1 and
        // SESSION_ATTENDED=0; they must still classify as Human when T3CODE_THREAD_ID is a normal UUID.
        let mut t3_human = HashMap::new();
        t3_human.insert("T3CODE_THREAD_ID", "80a3dbb8-d966-499a-bcfc-5f52d7676e16");
        t3_human.insert("CLAUDE_CODE_CHILD_SESSION", "1");
        t3_human.insert("CLAUDE_CODE_SESSION_ATTENDED", "0");
        assert_eq!(
            classify_actor_from("claude", &json!({"prompt": "check git status"}), &|k| {
                t3_human.get(k).map(|s| (*s).to_string())
            }),
            FocusActor::Human
        );

        // Remote delegated T3 threads (`mcp:launch:...`) remain DelegatedAgent.
        let mut t3_remote_child = HashMap::new();
        t3_remote_child.insert("T3CODE_THREAD_ID", "mcp:launch:67fff6aa3b99885e");
        assert_eq!(
            classify_actor_from("claude", &json!({"prompt": "run deploy"}), &|k| {
                t3_remote_child.get(k).map(|s| (*s).to_string())
            }),
            FocusActor::DelegatedAgent
        );
    }

    #[test]
    fn formats_claude_both_and_antigravity_strict_protojson() {
        let dir = FocusDirective {
            intervention_id: "i1".into(),
            delivery: FocusDelivery::Both,
            banner_text: Some("[That Thing Focus] Outreach unconfirmed".into()),
            model_instruction: Some("Mention once.".into()),
            reason: "test".into(),
            loop_label: None,
        };
        let claude = format_hook_output("claude", &dir);
        assert_eq!(
            claude["systemMessage"],
            "[That Thing Focus] Outreach unconfirmed"
        );
        assert_eq!(
            claude["hookSpecificOutput"]["additionalContext"],
            "Mention once."
        );

        let agy = format_hook_output("antigravity", &dir);
        assert_eq!(
            agy["injectSteps"][0]["systemMessage"]["systemMessage"],
            "Mention once."
        );
        assert_eq!(
            agy["injectSteps"][0]["systemMessage"]["metadata"]["user_markdown"],
            "[That Thing Focus] Outreach unconfirmed"
        );
    }
}
