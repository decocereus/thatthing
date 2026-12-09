//! Which harnesses are installed, and whether the user is signed in to each.

use crate::acp::{AcpLaunch, probe_acp};
use crate::handoff::{T3McpClient, validate_mcp_url};
use crate::path::find_binary_in_dirs;
use crate::proc::{CmdOutput, RunError, first_line, run_bounded, truncate_chars};
use engram_protocol::{HarnessAuthState, HarnessProtocol, HarnessStatus};
use serde_json::Value;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// Id of the T3 Code handoff target.
pub const T3_CODE_ID: &str = "t3-code";

/// A harness Engram knows how to find and drive.
#[derive(Debug, Clone, Copy)]
pub struct HarnessSpec {
    pub id: &'static str,
    pub name: &'static str,
    /// Executable name looked up on the search dirs (empty for T3 Code, which is reached over HTTP).
    pub binary: &'static str,
    pub protocol: HarnessProtocol,
    /// Prints the version. `None` for bare ACP adapters, which may start serving on any argv.
    pub version_args: Option<&'static [&'static str]>,
    /// Prints whether the user is signed in (CLI harnesses).
    pub auth_args: Option<&'static [&'static str]>,
    /// Starts the harness as an ACP agent on stdio.
    pub acp_args: &'static [&'static str],
    pub login_command: Option<&'static str>,
    pub supports_ask: bool,
    pub supports_handoff: bool,
}

/// Every harness, in the order statuses are reported and defaults are picked.
pub const HARNESSES: &[HarnessSpec] = &[
    HarnessSpec {
        id: "claude",
        name: "Claude Code",
        binary: "claude",
        protocol: HarnessProtocol::ClaudeCli,
        version_args: Some(&["--version"]),
        auth_args: Some(&["auth", "status"]),
        acp_args: &[],
        login_command: Some("claude auth login"),
        supports_ask: true,
        supports_handoff: true,
    },
    HarnessSpec {
        id: "codex",
        name: "Codex",
        binary: "codex",
        protocol: HarnessProtocol::CodexCli,
        version_args: Some(&["--version"]),
        auth_args: Some(&["login", "status"]),
        acp_args: &[],
        login_command: Some("codex login"),
        supports_ask: true,
        supports_handoff: true,
    },
    HarnessSpec {
        id: "opencode",
        name: "OpenCode",
        binary: "opencode",
        protocol: HarnessProtocol::Acp,
        version_args: Some(&["--version"]),
        auth_args: None,
        acp_args: &["acp"],
        login_command: Some("opencode auth login"),
        supports_ask: true,
        supports_handoff: true,
    },
    HarnessSpec {
        id: "claude-agent-acp",
        name: "Claude Code (ACP)",
        binary: "claude-agent-acp",
        protocol: HarnessProtocol::Acp,
        version_args: None,
        auth_args: None,
        acp_args: &[],
        login_command: Some("claude auth login"),
        supports_ask: true,
        supports_handoff: false,
    },
    HarnessSpec {
        id: "codex-acp",
        name: "Codex (ACP)",
        binary: "codex-acp",
        protocol: HarnessProtocol::Acp,
        version_args: None,
        auth_args: None,
        acp_args: &[],
        login_command: Some("codex login"),
        supports_ask: true,
        supports_handoff: false,
    },
    HarnessSpec {
        id: "antigravity-acp",
        name: "Antigravity (ACP)",
        binary: "antigravity-acp",
        protocol: HarnessProtocol::Acp,
        version_args: None,
        auth_args: None,
        acp_args: &[],
        login_command: None,
        supports_ask: true,
        supports_handoff: false,
    },
    HarnessSpec {
        id: T3_CODE_ID,
        name: "T3 Code",
        binary: "",
        protocol: HarnessProtocol::T3Mcp,
        version_args: None,
        auth_args: None,
        acp_args: &[],
        login_command: None,
        supports_ask: false,
        supports_handoff: true,
    },
];

pub fn spec(id: &str) -> Option<&'static HarnessSpec> {
    HARNESSES.iter().find(|s| s.id == id)
}

/// Inputs shared by every probe.
#[derive(Debug, Clone, Copy)]
pub struct ProbeEnv<'a> {
    pub dirs: &'a [PathBuf],
    pub path_env: &'a OsString,
    pub timeout: Duration,
    /// Working directory for ACP agents during `initialize`.
    pub cwd: &'a Path,
    pub t3_url: Option<&'a str>,
}

/// Probe every harness at once; each probe is bounded by `env.timeout`.
pub async fn probe_all(env: ProbeEnv<'_>) -> Vec<HarnessStatus> {
    futures_util::future::join_all(HARNESSES.iter().map(|s| probe_one(s, env))).await
}

fn base_status(spec: &HarnessSpec) -> HarnessStatus {
    let name = engram_protocol::HarnessDescriptor::by_bridge_id(spec.id)
        .map(|d| d.display_name)
        .unwrap_or(spec.name);
    HarnessStatus {
        id: spec.id.into(),
        name: name.into(),
        installed: false,
        binary_path: None,
        version: None,
        protocol: spec.protocol,
        auth_state: HarnessAuthState::Unknown,
        auth_detail: None,
        login_command: spec.login_command.map(str::to_string),
        supports_ask: spec.supports_ask,
        supports_handoff: spec.supports_handoff,
    }
}

pub async fn probe_one(spec: &HarnessSpec, env: ProbeEnv<'_>) -> HarnessStatus {
    let mut status = base_status(spec);
    if spec.protocol == HarnessProtocol::T3Mcp {
        status.installed = env.t3_url.is_some_and(|u| !u.trim().is_empty());
        return probe_t3(status, env).await;
    }
    let Some(bin) = find_binary_in_dirs(spec.binary, env.dirs) else {
        return status;
    };
    status.installed = true;
    status.binary_path = Some(bin.to_string_lossy().into_owned());

    let version = async {
        match spec.version_args {
            Some(args) => run_bounded(&bin, args, env.path_env, env.timeout)
                .await
                .ok()
                .and_then(parse_version),
            None => None,
        }
    };
    let auth = async {
        match (spec.protocol, spec.auth_args) {
            (HarnessProtocol::ClaudeCli, Some(args)) => parse_claude_auth(
                run_bounded(&bin, args, env.path_env, env.timeout).await,
                env.timeout,
            ),
            (HarnessProtocol::CodexCli, Some(args)) => parse_codex_auth(
                run_bounded(&bin, args, env.path_env, env.timeout).await,
                env.timeout,
            ),
            _ => {
                let launch = AcpLaunch {
                    binary: &bin,
                    args: spec.acp_args,
                    cwd: env.cwd,
                    path_env: env.path_env,
                };
                let probe = probe_acp(launch, env.timeout).await;
                (probe.auth_state, probe.detail, probe.version)
            }
        }
    };
    let (version, (state, detail, acp_version)) = tokio::join!(version, auth);
    status.version = version.or(acp_version);
    status.auth_state = state;
    status.auth_detail = detail;
    status
}

/// A configured T3 Code endpoint is "installed"; answering MCP `initialize` makes it `Authenticated`.
async fn probe_t3(mut status: HarnessStatus, env: ProbeEnv<'_>) -> HarnessStatus {
    let Some(raw) = env.t3_url.filter(|_| status.installed) else {
        return status;
    };
    let url = match validate_mcp_url(raw) {
        Ok(url) => url,
        Err(e) => {
            status.auth_detail = Some(e.to_string());
            return status;
        }
    };
    let attempt = async {
        let mut client = T3McpClient::with_timeout(url, env.timeout)?;
        client.initialize().await
    };
    match tokio::time::timeout(env.timeout, attempt).await {
        Ok(Ok(init)) => {
            status.auth_state = HarnessAuthState::Authenticated;
            status.version = init
                .pointer("/serverInfo/version")
                .and_then(Value::as_str)
                .map(|v| truncate_chars(v, 80));
        }
        Ok(Err(e)) => status.auth_detail = Some(truncate_chars(&format!("{e:#}"), 200)),
        Err(_) => {
            status.auth_detail = Some(format!(
                "T3 Code did not answer within {}s",
                env.timeout.as_secs()
            ))
        }
    }
    status
}

fn parse_version(out: CmdOutput) -> Option<String> {
    if !out.success {
        return None;
    }
    first_line(&out.stdout, 80).or_else(|| first_line(&out.stderr, 80))
}

type AuthProbe = (HarnessAuthState, Option<String>, Option<String>);

fn auth_run_failure(err: RunError, timeout: Duration) -> AuthProbe {
    let detail = match err {
        RunError::Timeout => format!("auth check timed out after {}s", timeout.as_secs()),
        RunError::Spawn(e) => format!("could not run auth check: {}", truncate_chars(&e, 160)),
    };
    (HarnessAuthState::Unknown, Some(detail), None)
}

/// Classify sign-in from text output and exit status.
fn classify_auth_text(out: &CmdOutput) -> (HarnessAuthState, Option<String>) {
    let combined = format!("{}\n{}", out.stdout, out.stderr);
    let lower = combined.to_ascii_lowercase();
    let detail = first_line(&combined, 160);
    let signed_out = [
        "not logged in",
        "not authenticated",
        "unauthenticated",
        "logged out",
        "no credentials",
        "not signed in",
    ];
    if signed_out.iter().any(|n| lower.contains(n)) {
        return (HarnessAuthState::Unauthenticated, detail);
    }
    let unsupported = [
        "unknown command",
        "unrecognized",
        "unexpected argument",
        "invalid command",
        "no such command",
    ];
    if unsupported.iter().any(|n| lower.contains(n)) {
        return (HarnessAuthState::Unknown, detail);
    }
    if lower.contains("logged in") || lower.contains("authenticated") || lower.contains("signed in")
    {
        return (HarnessAuthState::Authenticated, detail);
    }
    if out.success {
        (HarnessAuthState::Authenticated, detail)
    } else {
        (HarnessAuthState::Unauthenticated, detail)
    }
}

/// `claude auth status`: JSON (`loggedIn` / `authenticated`) or text, then the exit status.
/// The detail never includes the account email, only how the user signed in.
pub(crate) fn parse_claude_auth(out: Result<CmdOutput, RunError>, timeout: Duration) -> AuthProbe {
    let out = match out {
        Ok(out) => out,
        Err(e) => return auth_run_failure(e, timeout),
    };
    let json = out
        .stdout
        .find('{')
        .zip(out.stdout.rfind('}'))
        .and_then(|(a, b)| serde_json::from_str::<Value>(&out.stdout[a..=b]).ok());
    if let Some(v) = json {
        let flag = v
            .get("loggedIn")
            .or_else(|| v.get("authenticated"))
            .and_then(Value::as_bool);
        if let Some(signed_in) = flag {
            let method = ["authMethod", "apiProvider", "subscriptionType"]
                .iter()
                .find_map(|k| v.get(*k).and_then(Value::as_str))
                .map(|m| truncate_chars(m, 40));
            return if signed_in {
                let detail = Some(match method {
                    Some(m) => format!("signed in ({m})"),
                    None => "signed in".to_string(),
                });
                (HarnessAuthState::Authenticated, detail, None)
            } else {
                (
                    HarnessAuthState::Unauthenticated,
                    Some("not signed in".into()),
                    None,
                )
            };
        }
    }
    let (state, detail) = classify_auth_text(&out);
    (state, detail, None)
}

/// `codex login status`: "Logged in using ..." / "Not logged in" on stdout or stderr.
pub(crate) fn parse_codex_auth(out: Result<CmdOutput, RunError>, timeout: Duration) -> AuthProbe {
    match out {
        Ok(out) => {
            let (state, detail) = classify_auth_text(&out);
            (state, detail, None)
        }
        Err(e) => auth_run_failure(e, timeout),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn out(success: bool, stdout: &str, stderr: &str) -> Result<CmdOutput, RunError> {
        Ok(CmdOutput {
            success,
            stdout: stdout.into(),
            stderr: stderr.into(),
        })
    }
    const T: Duration = Duration::from_secs(5);

    #[test]
    fn claude_auth_parsing() {
        let (s, d, _) = parse_claude_auth(
            out(
                true,
                r#"{"loggedIn": true, "authMethod": "claude.ai", "email": "me@x.com"}"#,
                "",
            ),
            T,
        );
        assert_eq!(s, HarnessAuthState::Authenticated);
        assert_eq!(d.as_deref(), Some("signed in (claude.ai)"));
        let (s, _, _) = parse_claude_auth(out(false, r#"{"loggedIn": false}"#, ""), T);
        assert_eq!(s, HarnessAuthState::Unauthenticated);
        let (s, _, _) = parse_claude_auth(out(true, r#"{"authenticated": true}"#, ""), T);
        assert_eq!(s, HarnessAuthState::Authenticated);
        let (s, _, _) =
            parse_claude_auth(out(false, "", "Not logged in. Run claude auth login"), T);
        assert_eq!(s, HarnessAuthState::Unauthenticated);
        let (s, _, _) = parse_claude_auth(out(true, "Logged in as someone", ""), T);
        assert_eq!(s, HarnessAuthState::Authenticated);
        let (s, _, _) = parse_claude_auth(out(false, "", "error: unknown command 'auth'"), T);
        assert_eq!(s, HarnessAuthState::Unknown);
        let (s, _, _) = parse_claude_auth(out(false, "", ""), T);
        assert_eq!(s, HarnessAuthState::Unauthenticated);
        let (s, d, _) = parse_claude_auth(Err(RunError::Timeout), T);
        assert_eq!(s, HarnessAuthState::Unknown);
        assert!(d.unwrap().contains("timed out"));
    }

    #[test]
    fn codex_auth_parsing() {
        let (s, d, _) = parse_codex_auth(out(true, "", "Logged in using ChatGPT\n"), T);
        assert_eq!(s, HarnessAuthState::Authenticated);
        assert_eq!(d.as_deref(), Some("Logged in using ChatGPT"));
        let (s, _, _) = parse_codex_auth(out(false, "Not logged in\n", ""), T);
        assert_eq!(s, HarnessAuthState::Unauthenticated);
        let (_, d, _) = parse_codex_auth(
            out(
                true,
                "Logged in using an API key - sk-proj-abcdefghijklmnop",
                "",
            ),
            T,
        );
        assert!(!d.unwrap().contains("sk-proj"), "keys are redacted");
    }
}
