//! Agent Client Protocol client: newline-delimited JSON-RPC 2.0 over an agent's stdio.
//!
//! Engram is the client. It sends `initialize`, `session/new` and `session/prompt`, streams
//! `session/update` text chunks as [`AskEvent::Delta`], and grants the agent no file or terminal
//! access. The child is killed when the ask finishes, times out, or the receiver goes away.

use crate::ask::AskFailure;
use crate::proc::{
    AbortOnDrop, MAX_ASK_ANSWER_BYTES, MAX_JSONL_LINE_BYTES, ManagedChild, capture_stderr_tail,
    is_auth_error_text, last_lines, read_bounded_line, read_tail, redact, truncate_chars,
};
use engram_protocol::{AskEvent, HarnessAuthState};
use serde_json::{Value, json};
use std::ffi::OsString;
use std::path::Path;
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncWriteExt, BufReader};
use tokio::process::{ChildStdin, ChildStdout, Command};
use tokio::sync::mpsc;

/// ACP protocol version Engram speaks.
pub const ACP_PROTOCOL_VERSION: u64 = 1;
/// JSON-RPC error code ACP agents use for "authentication required".
const ACP_AUTH_REQUIRED: i64 = -32000;

/// How to start an ACP agent.
#[derive(Debug, Clone, Copy)]
pub struct AcpLaunch<'a> {
    pub binary: &'a Path,
    pub args: &'a [&'a str],
    pub cwd: &'a Path,
    pub path_env: &'a OsString,
}

/// Engram's MCP endpoint, offered to agents that accept HTTP MCP servers.
#[derive(Clone)]
pub struct McpEndpoint {
    pub url: String,
    /// Bearer token for the endpoint when one is configured. Sent only to the agent.
    pub bearer: Option<String>,
}

impl std::fmt::Debug for McpEndpoint {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("McpEndpoint")
            .field("url", &self.url)
            .field("bearer", &self.bearer.as_ref().map(|_| "[redacted]"))
            .finish()
    }
}

#[derive(Debug)]
pub enum AcpError {
    Rpc {
        code: i64,
        message: String,
    },
    /// The agent exited or closed stdout. Holds the end of its stderr.
    Closed(String),
    Io(String),
    /// The ask's receiver was dropped.
    Cancelled,
}

impl AcpError {
    pub fn is_auth(&self) -> bool {
        match self {
            Self::Rpc { code, message } => {
                *code == ACP_AUTH_REQUIRED || is_auth_error_text(message)
            }
            Self::Closed(tail) => is_auth_error_text(tail),
            Self::Io(_) | Self::Cancelled => false,
        }
    }
}

impl std::fmt::Display for AcpError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Rpc { code, message } => write!(
                f,
                "agent error {code}: {}",
                truncate_chars(&redact(message), 300)
            ),
            Self::Closed(tail) if tail.is_empty() => write!(f, "agent exited unexpectedly"),
            Self::Closed(tail) => write!(f, "agent exited unexpectedly: {tail}"),
            Self::Io(e) => write!(f, "agent I/O error: {e}"),
            Self::Cancelled => write!(f, "ask cancelled"),
        }
    }
}

impl From<AcpError> for AskFailure {
    fn from(e: AcpError) -> Self {
        AskFailure {
            auth_required: e.is_auth(),
            message: e.to_string(),
        }
    }
}

/// Where text chunks of a `session/prompt` go.
struct Stream<'a> {
    tx: &'a mpsc::Sender<AskEvent>,
    text: &'a mut String,
}

pub struct AcpConnection {
    // Held so the agent's process group is killed when the connection is dropped.
    _child: ManagedChild,
    _stderr_guard: Option<AbortOnDrop>,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
    line_buf: Vec<u8>,
    stderr: Arc<Mutex<Vec<u8>>>,
    next_id: u64,
}

impl AcpConnection {
    pub fn spawn(launch: AcpLaunch<'_>) -> Result<Self, AcpError> {
        let mut cmd = Command::new(launch.binary);
        cmd.args(launch.args)
            .current_dir(launch.cwd)
            .env("PATH", launch.path_env)
            .env("NO_COLOR", "1")
            .env_remove("CLAUDECODE")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = ManagedChild::spawn(&mut cmd).map_err(|e| {
            AcpError::Io(format!("could not start {}: {e}", launch.binary.display()))
        })?;
        let stdin = child
            .take_stdin()
            .ok_or_else(|| AcpError::Io("no stdin".into()))?;
        let stdout = child
            .take_stdout()
            .ok_or_else(|| AcpError::Io("no stdout".into()))?;
        let (stderr, stderr_guard) = capture_stderr_tail(child.take_stderr());
        Ok(Self {
            _child: child,
            _stderr_guard: stderr_guard,
            stdin,
            stdout: BufReader::new(stdout),
            line_buf: Vec::new(),
            stderr,
            next_id: 0,
        })
    }

    async fn write(&mut self, msg: &Value) -> Result<(), AcpError> {
        let mut line = serde_json::to_vec(msg).map_err(|e| AcpError::Io(e.to_string()))?;
        line.push(b'\n');
        if self.stdin.write_all(&line).await.is_err() || self.stdin.flush().await.is_err() {
            return Err(self.closed());
        }
        Ok(())
    }

    fn closed(&self) -> AcpError {
        AcpError::Closed(last_lines(&read_tail(&self.stderr), 3, 300).unwrap_or_default())
    }

    /// Send a request and read messages until its response, answering agent requests and
    /// streaming `session/update` text chunks into `stream` on the way.
    async fn request(
        &mut self,
        method: &str,
        params: Value,
        mut stream: Option<Stream<'_>>,
    ) -> Result<Value, AcpError> {
        self.next_id += 1;
        let id = self.next_id;
        self.write(&json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params }))
            .await?;
        loop {
            let line =
                match read_bounded_line(&mut self.stdout, &mut self.line_buf, MAX_JSONL_LINE_BYTES)
                    .await
                {
                    Ok(Some(line)) => line,
                    Ok(None) => return Err(self.closed()),
                    Err(e) => return Err(AcpError::Io(e.to_string())),
                };
            let Ok(msg) = serde_json::from_str::<Value>(line.trim()) else {
                continue; // agents sometimes log to stdout
            };
            match (msg.get("method").and_then(Value::as_str), msg.get("id")) {
                (Some(m), Some(req_id)) => {
                    let reply = agent_request_reply(m, msg.get("params").unwrap_or(&Value::Null));
                    let mut out = json!({ "jsonrpc": "2.0", "id": req_id });
                    match reply {
                        Ok(result) => out["result"] = result,
                        Err((code, message)) => {
                            out["error"] = json!({ "code": code, "message": message })
                        }
                    }
                    self.write(&out).await?;
                }
                (Some("session/update"), None) => {
                    if let (Some(s), Some(chunk)) = (stream.as_mut(), message_chunk(&msg["params"]))
                    {
                        if s.text.len().saturating_add(chunk.len()) > MAX_ASK_ANSWER_BYTES {
                            return Err(AcpError::Io("agent response exceeded size limit".into()));
                        }
                        s.text.push_str(&chunk);
                        if s.tx.send(AskEvent::Delta { text: chunk }).await.is_err() {
                            return Err(AcpError::Cancelled);
                        }
                    }
                }
                (Some(_), None) => {}
                (None, Some(resp_id)) if resp_id.as_u64() == Some(id) => {
                    if let Some(err) = msg.get("error") {
                        return Err(AcpError::Rpc {
                            code: err.get("code").and_then(Value::as_i64).unwrap_or(0),
                            message: err
                                .get("message")
                                .and_then(Value::as_str)
                                .unwrap_or("unknown error")
                                .to_string(),
                        });
                    }
                    return Ok(msg.get("result").cloned().unwrap_or(Value::Null));
                }
                (None, _) => {}
            }
        }
    }

    pub async fn initialize(&mut self) -> Result<Value, AcpError> {
        self.request(
            "initialize",
            json!({
                "protocolVersion": ACP_PROTOCOL_VERSION,
                "clientCapabilities": { "fs": { "readTextFile": false, "writeTextFile": false }, "terminal": false },
                "clientInfo": { "name": "engram", "version": env!("CARGO_PKG_VERSION") },
            }),
            None,
        )
        .await
    }
}

/// Text of an `agent_message_chunk` update (`params.update.content.text`, `params.update.delta`
/// or `params.content.text`). Other update kinds (thoughts, tool calls, plans) give `None`.
pub fn message_chunk(params: &Value) -> Option<String> {
    let update = params.get("update");
    if let Some(kind) = update
        .and_then(|u| u.get("sessionUpdate"))
        .and_then(Value::as_str)
        && kind != "agent_message_chunk"
    {
        return None;
    }
    let text = update
        .and_then(|u| u.pointer("/content/text"))
        .or_else(|| {
            update.and_then(|u| u.get("delta")).and_then(|d| {
                if d.is_string() {
                    Some(d)
                } else {
                    d.get("text")
                }
            })
        })
        .or_else(|| params.pointer("/content/text"))?;
    text.as_str().filter(|t| !t.is_empty()).map(str::to_string)
}

/// Read-only Engram MCP tools that Ask sessions may invoke without user approval.
/// Mutating tools (`brain_delete`, `brain_update`, `brain_capture`, `brain_link`) are excluded.
const READ_ONLY_ENGRAM_TOOLS: &[&str] = &[
    "brain_search",
    "brain_recent",
    "brain_get",
    "brain_list_spaces",
    "brain_related",
    "brain_graph",
    "brain_profile_get",
    "setup_status",
];

fn is_read_only_engram_tool_name(raw: &str, require_prefix: bool) -> bool {
    let candidate = raw.trim().to_ascii_lowercase();
    let prefixed = candidate
        .strip_prefix("mcp__engram__")
        .or_else(|| candidate.strip_prefix("engram:"))
        .or_else(|| candidate.strip_prefix("engram/"))
        .or_else(|| candidate.strip_prefix("engram."));
    let stripped = match (prefixed, require_prefix) {
        (Some(s), _) => s,
        (None, true) => return false,
        (None, false) => candidate.as_str(),
    };
    READ_ONLY_ENGRAM_TOOLS.contains(&stripped)
}

fn is_read_only_engram_tool(tool: &Value) -> bool {
    // Prefer canonical machine tool identifiers; fall back to `title` only when explicitly prefixed.
    let explicit = ["name", "toolName"]
        .iter()
        .filter_map(|k| tool.get(*k).and_then(Value::as_str))
        .next();
    match explicit {
        Some(name) => is_read_only_engram_tool_name(name, false),
        None => tool
            .get("title")
            .and_then(Value::as_str)
            .is_some_and(|t| is_read_only_engram_tool_name(t, true)),
    }
}

/// Answer a request the agent sends to Engram. Ask is strictly read-only and vault-scoped:
/// only `think` or exact read-only Engram MCP tools are allowed once. Arbitrary filesystem
/// `read`/`search`, mutating kinds (`execute`, `edit`, `delete`, `move`, `fetch`), and mutating
/// Engram tools (`brain_delete`, `brain_update`, `brain_capture`, `brain_link`) are always rejected.
fn agent_request_reply(method: &str, params: &Value) -> Result<Value, (i64, String)> {
    if method != "session/request_permission" {
        return Err((-32601, format!("{method} is not supported by Engram")));
    }
    let tool = &params["toolCall"];
    let kind = tool.get("kind").and_then(Value::as_str).unwrap_or("");
    let allow = kind == "think"
        || (matches!(kind, "" | "other" | "read" | "search") && is_read_only_engram_tool(tool));
    let wanted = if allow { "allow_once" } else { "reject_once" };
    let options = params
        .get("options")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let pick = options
        .iter()
        .find(|o| o.get("kind").and_then(Value::as_str) == Some(wanted))
        .or_else(|| {
            (!allow).then(|| {
                options.iter().find(|o| {
                    o.get("kind")
                        .and_then(Value::as_str)
                        .is_some_and(|k| k.starts_with("reject"))
                })
            })?
        })
        .and_then(|o| o.get("optionId").cloned());
    Ok(match pick {
        Some(option_id) => json!({ "outcome": { "outcome": "selected", "optionId": option_id } }),
        None => json!({ "outcome": { "outcome": "cancelled" } }),
    })
}

/// Result of [`probe_acp`].
#[derive(Debug, Clone)]
pub struct AcpProbe {
    pub auth_state: HarnessAuthState,
    pub detail: Option<String>,
    pub version: Option<String>,
}

/// Start the agent, send `initialize`, and read its auth methods. No session is created.
///
/// An agent that lists no `authMethods` needs no sign-in (`Authenticated`). One that lists some
/// may or may not be signed in, which only a session reveals (`Unknown`). An auth error from
/// `initialize` itself means `Unauthenticated`.
pub async fn probe_acp(launch: AcpLaunch<'_>, timeout: Duration) -> AcpProbe {
    let attempt = async {
        let mut conn = AcpConnection::spawn(launch)?;
        conn.initialize().await
    };
    let unknown = |detail: String| AcpProbe {
        auth_state: HarnessAuthState::Unknown,
        detail: Some(detail),
        version: None,
    };
    match tokio::time::timeout(timeout, attempt).await {
        Err(_) => unknown(format!(
            "ACP initialize timed out after {}s",
            timeout.as_secs()
        )),
        Ok(Err(e)) if e.is_auth() => AcpProbe {
            auth_state: HarnessAuthState::Unauthenticated,
            detail: Some(e.to_string()),
            version: None,
        },
        Ok(Err(e)) => unknown(e.to_string()),
        Ok(Ok(init)) => {
            let version = init
                .pointer("/agentInfo/version")
                .and_then(Value::as_str)
                .map(|v| truncate_chars(v, 80));
            let methods: Vec<String> = init
                .get("authMethods")
                .and_then(Value::as_array)
                .map(|a| {
                    a.iter()
                        .filter_map(|m| {
                            m.get("name")
                                .or_else(|| m.get("id"))
                                .and_then(Value::as_str)
                        })
                        .map(str::to_string)
                        .collect()
                })
                .unwrap_or_default();
            if methods.is_empty() {
                AcpProbe {
                    auth_state: HarnessAuthState::Authenticated,
                    detail: None,
                    version,
                }
            } else {
                AcpProbe {
                    auth_state: HarnessAuthState::Unknown,
                    detail: Some(truncate_chars(
                        &format!(
                            "sign-in is checked on first use (auth methods: {})",
                            methods.join(", ")
                        ),
                        200,
                    )),
                    version,
                }
            }
        }
    }
}

/// Run one prompt in a new ACP session and return the full answer. Text chunks are sent as
/// [`AskEvent::Delta`] while they arrive. The agent is killed on return, on `timeout`, and as
/// soon as `tx` is closed.
pub async fn run_acp_prompt(
    launch: AcpLaunch<'_>,
    prompt: &str,
    mcp: Option<&McpEndpoint>,
    tx: &mpsc::Sender<AskEvent>,
    timeout: Duration,
) -> Result<String, AskFailure> {
    let session = async {
        let mut conn = AcpConnection::spawn(launch)?;
        let init = conn.initialize().await?;
        let http_mcp = init
            .pointer("/agentCapabilities/mcpCapabilities/http")
            .and_then(Value::as_bool)
            == Some(true);
        let servers: Vec<Value> = match mcp.filter(|_| http_mcp) {
            Some(ep) => {
                let headers: Vec<Value> = ep
                    .bearer
                    .iter()
                    .map(|t| json!({ "name": "Authorization", "value": format!("Bearer {t}") }))
                    .collect();
                vec![json!({ "type": "http", "name": "engram", "url": ep.url, "headers": headers })]
            }
            None => Vec::new(),
        };
        let created = conn
            .request(
                "session/new",
                json!({ "cwd": launch.cwd.to_string_lossy(), "mcpServers": servers }),
                None,
            )
            .await?;
        let session_id = created
            .get("sessionId")
            .and_then(Value::as_str)
            .ok_or_else(|| AcpError::Io("session/new returned no sessionId".into()))?
            .to_string();
        let mut text = String::new();
        let result = conn
            .request(
                "session/prompt",
                json!({ "sessionId": session_id, "prompt": [{ "type": "text", "text": prompt }] }),
                Some(Stream {
                    tx,
                    text: &mut text,
                }),
            )
            .await?;
        if result.get("stopReason").and_then(Value::as_str) == Some("refusal")
            && text.trim().is_empty()
        {
            return Err(AcpError::Io("the agent refused to answer".into()));
        }
        Ok::<String, AcpError>(text)
    };
    tokio::select! {
        res = tokio::time::timeout(timeout, session) => match res {
            Ok(Ok(text)) => Ok(text),
            Ok(Err(e)) => Err(e.into()),
            Err(_) => Err(AskFailure::new(format!("the agent did not finish within {}s", timeout.as_secs()))),
        },
        _ = tx.closed() => Err(AcpError::Cancelled.into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chunk_extraction_handles_all_shapes() {
        let a = json!({"sessionId":"s","update":{"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"hi"}}});
        assert_eq!(message_chunk(&a).as_deref(), Some("hi"));
        let b = json!({"update":{"delta":"yo"}});
        assert_eq!(message_chunk(&b).as_deref(), Some("yo"));
        let c = json!({"content":{"text":"c"}});
        assert_eq!(message_chunk(&c).as_deref(), Some("c"));
        let thought =
            json!({"update":{"sessionUpdate":"agent_thought_chunk","content":{"text":"hmm"}}});
        assert_eq!(message_chunk(&thought), None);
    }

    #[test]
    fn permission_policy_is_read_only() {
        let opts = json!([
            {"optionId":"a1","name":"Allow","kind":"allow_once"},
            {"optionId":"aa","name":"Always","kind":"allow_always"},
            {"optionId":"r1","name":"Reject","kind":"reject_once"}
        ]);
        // Arbitrary filesystem read must be rejected; only think & exact read-only Engram MCP tools pass.
        let read = agent_request_reply(
            "session/request_permission",
            &json!({"toolCall":{"kind":"read","title":"Read ~/.ssh/id_rsa"},"options":opts}),
        )
        .unwrap();
        assert_eq!(
            read["outcome"]["optionId"], "r1",
            "arbitrary file reads must be rejected"
        );
        let think = agent_request_reply(
            "session/request_permission",
            &json!({"toolCall":{"kind":"think","title":"Reasoning"},"options":opts}),
        )
        .unwrap();
        assert_eq!(think["outcome"]["optionId"], "a1");
        let spoofed = agent_request_reply("session/request_permission", &json!({"toolCall":{"kind":"other","name":"bash","title":"mcp__engram__brain_search"},"options":opts})).unwrap();
        assert_eq!(
            spoofed["outcome"]["optionId"], "r1",
            "title must not override explicit tool name"
        );
        let edit = agent_request_reply(
            "session/request_permission",
            &json!({"toolCall":{"kind":"edit","title":"Write"},"options":opts}),
        )
        .unwrap();
        assert_eq!(edit["outcome"]["optionId"], "r1");
        let brain = agent_request_reply("session/request_permission", &json!({"toolCall":{"kind":"other","title":"mcp__engram__brain_search"},"options":opts})).unwrap();
        assert_eq!(brain["outcome"]["optionId"], "a1");
        let profile_get = agent_request_reply("session/request_permission", &json!({"toolCall":{"kind":"other","title":"mcp__engram__brain_profile_get"},"options":opts})).unwrap();
        assert_eq!(profile_get["outcome"]["optionId"], "a1");
        let profile_upd = agent_request_reply("session/request_permission", &json!({"toolCall":{"kind":"other","title":"mcp__engram__brain_profile_update"},"options":opts})).unwrap();
        assert_eq!(
            profile_upd["outcome"]["optionId"], "r1",
            "brain_profile_update must be rejected in Ask"
        );
        let brain_delete = agent_request_reply("session/request_permission", &json!({"toolCall":{"kind":"other","title":"mcp__engram__brain_delete"},"options":opts})).unwrap();
        assert_eq!(
            brain_delete["outcome"]["optionId"], "r1",
            "mutating Engram MCP tools must be rejected"
        );
        let exec_engram = agent_request_reply(
            "session/request_permission",
            &json!({"toolCall":{"kind":"execute","title":"Run curl @engram.toml"},"options":opts}),
        )
        .unwrap();
        assert_eq!(
            exec_engram["outcome"]["optionId"], "r1",
            "execute mentioning engram must be rejected"
        );
        let edit_engram = agent_request_reply(
            "session/request_permission",
            &json!({"toolCall":{"kind":"edit","title":"Edit engram.toml"},"options":opts}),
        )
        .unwrap();
        assert_eq!(
            edit_engram["outcome"]["optionId"], "r1",
            "edit mentioning engram must be rejected"
        );
        let none = agent_request_reply(
            "session/request_permission",
            &json!({"toolCall":{"kind":"execute"},"options":[]}),
        )
        .unwrap();
        assert_eq!(none["outcome"]["outcome"], "cancelled");
        assert!(agent_request_reply("fs/write_text_file", &json!({})).is_err());

        let ep = McpEndpoint {
            url: "http://127.0.0.1:47821/mcp".into(),
            bearer: Some("super-secret-token".into()),
        };
        let dbg = format!("{ep:?}");
        assert!(
            !dbg.contains("super-secret-token"),
            "bearer leaked in Debug: {dbg}"
        );
    }

    #[test]
    fn auth_errors_from_rpc_codes_and_text() {
        assert!(
            AcpError::Rpc {
                code: -32000,
                message: "Authentication required".into()
            }
            .is_auth()
        );
        assert!(
            AcpError::Rpc {
                code: -32603,
                message: "Not logged in".into()
            }
            .is_auth()
        );
        assert!(
            !AcpError::Rpc {
                code: -32603,
                message: "boom".into()
            }
            .is_auth()
        );
        assert!(AcpError::Closed("Please run /login".into()).is_auth());
    }
}
