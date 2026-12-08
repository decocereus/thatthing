//! Streaming Ask through the user's own harness subscription.

use crate::acp::{AcpLaunch, McpEndpoint, run_acp_prompt};
use crate::proc::{
    MAX_ASK_ANSWER_BYTES, MAX_JSONL_LINE_BYTES, PIPE_DRAIN_GRACE, capture_stderr_tail,
    is_auth_error_text, last_lines, read_bounded_line, read_tail, truncate_chars,
};
use async_trait::async_trait;
use engram_protocol::{AskEvent, SearchHit};
use serde_json::Value;
use std::ffi::OsString;
use std::path::PathBuf;
use std::process::Stdio;
use std::time::Duration;
use tokio::io::{AsyncWriteExt, BufReader};
use tokio::process::Command;
use tokio::sync::mpsc;

/// Why an ask produced no answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AskFailure {
    pub message: String,
    /// The harness needs the user to sign in (run the harness's `login_command`).
    pub auth_required: bool,
}

impl AskFailure {
    pub fn new(message: impl Into<String>) -> Self {
        Self { message: message.into(), auth_required: false }
    }

    pub(crate) fn cancelled() -> Self {
        Self::new("ask cancelled")
    }
}

impl std::fmt::Display for AskFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for AskFailure {}

/// Everything a driver needs to run one prompt.
#[derive(Debug, Clone)]
pub struct AskInvocation {
    pub harness_id: String,
    pub binary: PathBuf,
    /// Arguments that start the harness in ACP mode (e.g. `["acp"]` for OpenCode).
    pub acp_args: Vec<&'static str>,
    pub prompt: String,
    pub cwd: PathBuf,
    pub path_env: OsString,
    pub timeout: Duration,
    pub mcp: Option<McpEndpoint>,
}

/// Runs a prompt on one kind of harness. Streams text as [`AskEvent::Delta`] on `tx` and returns
/// the full answer. Must stop (and kill any child) once `tx` is closed.
#[async_trait]
pub trait AskBackend: Send + Sync {
    async fn run(&self, inv: &AskInvocation, tx: &mpsc::Sender<AskEvent>) -> Result<String, AskFailure>;
}

/// Agent Client Protocol agents (OpenCode, claude-agent-acp, codex-acp, ...).
pub struct AcpDriver;

#[async_trait]
impl AskBackend for AcpDriver {
    async fn run(&self, inv: &AskInvocation, tx: &mpsc::Sender<AskEvent>) -> Result<String, AskFailure> {
        let launch = AcpLaunch { binary: &inv.binary, args: &inv.acp_args, cwd: &inv.cwd, path_env: &inv.path_env };
        run_acp_prompt(launch, &inv.prompt, inv.mcp.as_ref(), tx, inv.timeout).await
    }
}

/// Read-only Engram MCP tools that Ask may call to fetch full capture bodies, personal profile, and related context.
const ALLOWED_ENGRAM_ASK_TOOLS: &str = "mcp__engram__brain_search,mcp__engram__brain_recent,mcp__engram__brain_get,mcp__engram__brain_related,mcp__engram__brain_graph,mcp__engram__brain_list_spaces,mcp__engram__brain_profile_get";

/// Engram write/network MCP tools and built-in write/shell tools explicitly denied during Ask,
/// even if previously approved in the user's Claude Code settings.
const DISALLOWED_ENGRAM_ASK_TOOLS: &str = "mcp__engram__brain_capture,mcp__engram__brain_update,mcp__engram__brain_delete,mcp__engram__brain_link,mcp__engram__brain_unlink,mcp__engram__brain_space_create,mcp__engram__brain_space_delete,mcp__engram__brain_profile_update,mcp__engram__brain_video_transcript,mcp__engram__brain_video_frames,Bash,Edit,Write,NotebookEdit";

/// Ephemeral `0600` JSON file holding only the Ask-scoped Engram MCP config so bearer tokens
/// never appear in argv and `--strict-mcp-config` excludes all other MCP servers.
struct TempMcpConfig(PathBuf);

impl TempMcpConfig {
    fn write(mcp: &McpEndpoint) -> Result<Self, AskFailure> {
        use std::io::Write;
        use std::sync::atomic::{AtomicU64, Ordering};
        static COUNTER: AtomicU64 = AtomicU64::new(0);

        let mut server = serde_json::json!({
            "type": "http",
            "url": mcp.url,
        });
        if let Some(tok) = mcp.bearer.as_deref().filter(|s| !s.trim().is_empty()) {
            server["headers"] = serde_json::json!({ "Authorization": format!("Bearer {tok}") });
        }
        let body = serde_json::json!({ "mcpServers": { "engram": server } }).to_string();

        let dir = std::env::temp_dir();
        let pid = std::process::id();
        for _ in 0..32 {
            let n = COUNTER.fetch_add(1, Ordering::Relaxed);
            let nanos = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0);
            let path = dir.join(format!("engram-ask-mcp-{pid}-{nanos}-{n}.json"));
            let mut opts = std::fs::OpenOptions::new();
            opts.create_new(true).write(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                opts.mode(0o600);
            }
            match opts.open(&path) {
                Ok(mut f) => {
                    let guard = Self(path);
                    f.write_all(body.as_bytes())
                        .map_err(|e| AskFailure::new(format!("could not write MCP config: {e}")))?;
                    return Ok(guard);
                }
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(AskFailure::new(format!("could not create MCP config: {e}"))),
            }
        }
        Err(AskFailure::new("could not allocate temporary MCP config"))
    }
}

impl Drop for TempMcpConfig {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

/// `claude -p --output-format stream-json --verbose --permission-mode dontAsk`, prompt on stdin.
/// Restricts built-in tools to none (`--tools ""`), isolates MCP to an Ask-only Engram config
/// (`--strict-mcp-config`), allows only Engram's read-only MCP tools, and explicitly denies
/// Engram's write MCP tools so prior user approvals cannot mutate anything during Ask.
pub struct ClaudeCliDriver;

#[async_trait]
impl AskBackend for ClaudeCliDriver {
    async fn run(&self, inv: &AskInvocation, tx: &mpsc::Sender<AskEvent>) -> Result<String, AskFailure> {
        let mut parser = ClaudeStreamParser::default();
        let temp_mcp = match &inv.mcp {
            Some(mcp) => Some(TempMcpConfig::write(mcp)?),
            None => None,
        };
        let mcp_path = temp_mcp.as_ref().map(|t| t.0.to_string_lossy().into_owned());
        let mut args: Vec<&str> = vec![
            "-p",
            "--output-format",
            "stream-json",
            "--verbose",
            "--permission-mode",
            "dontAsk",
            "--tools",
            "",
            "--strict-mcp-config",
            "--disallowedTools",
            DISALLOWED_ENGRAM_ASK_TOOLS,
        ];
        if let Some(path) = mcp_path.as_deref() {
            args.extend(["--mcp-config", path, "--allowedTools", ALLOWED_ENGRAM_ASK_TOOLS]);
        }
        run_jsonl_cli(inv, &args, tx, |v| parser.parse(v)).await
    }
}

/// `codex exec --json --sandbox read-only --skip-git-repo-check -`, prompt on stdin.
pub struct CodexCliDriver;

#[async_trait]
impl AskBackend for CodexCliDriver {
    async fn run(&self, inv: &AskInvocation, tx: &mpsc::Sender<AskEvent>) -> Result<String, AskFailure> {
        let mut parser = CodexJsonParser::default();
        run_jsonl_cli(
            inv,
            &["exec", "--json", "--sandbox", "read-only", "--skip-git-repo-check", "-"],
            tx,
            |v| parser.parse(v),
        )
        .await
    }
}

/// What one JSONL line of a harness means.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Parsed {
    Delta(String),
    /// The harness's own final answer text.
    Final(String),
    /// The run failed, whatever text came before.
    Fatal(String),
    /// An error the harness may recover from; fails the ask only if no answer arrives.
    Error(String),
}

/// Spawn a JSONL-printing CLI with the prompt on stdin (no argv length limit, no flag
/// injection) and turn its lines into deltas with `parse`.
async fn run_jsonl_cli(
    inv: &AskInvocation,
    args: &[&str],
    tx: &mpsc::Sender<AskEvent>,
    mut parse: impl FnMut(&Value) -> Vec<Parsed> + Send,
) -> Result<String, AskFailure> {
    let run = async {
        let mut child = Command::new(&inv.binary)
            .args(args)
            .current_dir(&inv.cwd)
            .env("PATH", &inv.path_env)
            .env("NO_COLOR", "1")
            .env_remove("CLAUDECODE")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .map_err(|e| AskFailure::new(format!("could not start {}: {e}", inv.harness_id)))?;
        let stderr = capture_stderr_tail(child.stderr.take());
        let stdout = child.stdout.take().ok_or_else(|| AskFailure::new("no stdout"))?;
        if let Some(mut stdin) = child.stdin.take() {
            let prompt = inv.prompt.clone();
            tokio::spawn(async move {
                let _ = stdin.write_all(prompt.as_bytes()).await;
                let _ = stdin.shutdown().await;
            });
        }
        let mut reader = BufReader::new(stdout);
        let (mut streamed, mut final_text, mut fatal, mut soft_error) = (String::new(), None, None, None);
        // Read until EOF, or until the child has exited and the drain grace has passed
        // (see `PIPE_DRAIN_GRACE`: a leaked pipe handle can hold EOF back).
        let mut exit: Option<std::process::ExitStatus> = None;
        let mut grace: Option<std::pin::Pin<Box<tokio::time::Sleep>>> = None;
        loop {
            let line = tokio::select! {
                line = read_bounded_line(&mut reader, MAX_JSONL_LINE_BYTES) => match line {
                    Ok(Some(line)) => line,
                    _ => break,
                },
                status = child.wait(), if exit.is_none() => {
                    exit = Some(status.map_err(|e| AskFailure::new(e.to_string()))?);
                    grace = Some(Box::pin(tokio::time::sleep(PIPE_DRAIN_GRACE)));
                    continue;
                }
                _ = async { grace.as_mut().expect("grace is set").await }, if grace.is_some() => break,
            };
            let Ok(v) = serde_json::from_str::<Value>(line.trim()) else {
                continue;
            };
            for parsed in parse(&v) {
                match parsed {
                    Parsed::Delta(text) => {
                        if streamed.len().saturating_add(text.len()) > MAX_ASK_ANSWER_BYTES {
                            return Err(AskFailure::new(format!("{} response exceeded size limit", inv.harness_id)));
                        }
                        streamed.push_str(&text);
                        if tx.send(AskEvent::Delta { text }).await.is_err() {
                            return Err(AskFailure::cancelled());
                        }
                    }
                    Parsed::Final(text) => final_text = Some(text),
                    Parsed::Fatal(m) => fatal = Some(m),
                    Parsed::Error(m) => soft_error = Some(m),
                }
            }
        }
        let status = match exit {
            Some(status) => status,
            None => child.wait().await.map_err(|e| AskFailure::new(e.to_string()))?,
        };
        let tail = read_tail(&stderr);
        let failure = |m: String| AskFailure {
            auth_required: is_auth_error_text(&m) || is_auth_error_text(&tail),
            message: truncate_chars(&crate::proc::redact(&m), 400),
        };
        if let Some(m) = fatal {
            return Err(failure(m));
        }
        if !status.success() {
            let reason = soft_error
                .or_else(|| last_lines(&tail, 3, 300))
                .unwrap_or_else(|| match status.code() {
                    Some(code) => format!("{} exited with status {code}", inv.harness_id),
                    None => format!("{} was stopped before finishing", inv.harness_id),
                });
            return Err(failure(reason));
        }
        let answer = if streamed.trim().is_empty() {
            match final_text.filter(|t| !t.trim().is_empty()) {
                Some(text) => {
                    if text.len() > MAX_ASK_ANSWER_BYTES {
                        return Err(AskFailure::new(format!("{} response exceeded size limit", inv.harness_id)));
                    }
                    if tx.send(AskEvent::Delta { text: text.clone() }).await.is_err() {
                        return Err(AskFailure::cancelled());
                    }
                    text
                }
                None => String::new(),
            }
        } else {
            streamed
        };
        if !answer.is_empty() {
            return Ok(answer);
        }
        let reason = soft_error
            .or_else(|| last_lines(&tail, 3, 300))
            .unwrap_or_else(|| format!("{} exited with no answer", inv.harness_id));
        Err(failure(reason))
    };
    tokio::select! {
        res = tokio::time::timeout(inv.timeout, run) => res.unwrap_or_else(|_| {
            Err(AskFailure::new(format!("{} did not finish within {}s", inv.harness_id, inv.timeout.as_secs())))
        }),
        _ = tx.closed() => Err(AskFailure::cancelled()),
    }
}

/// Claude Code `stream-json` lines: partial `stream_event` text deltas when present, otherwise
/// whole `assistant` message text blocks, then a `result` line.
#[derive(Default)]
pub(crate) struct ClaudeStreamParser {
    saw_partial: bool,
    messages: usize,
}

impl ClaudeStreamParser {
    pub(crate) fn parse(&mut self, v: &Value) -> Vec<Parsed> {
        match v.get("type").and_then(Value::as_str) {
            Some("stream_event") => {
                let ev = &v["event"];
                if ev.get("type").and_then(Value::as_str) == Some("content_block_delta")
                    && ev.pointer("/delta/type").and_then(Value::as_str) == Some("text_delta")
                    && let Some(t) = ev.pointer("/delta/text").and_then(Value::as_str)
                {
                    self.saw_partial = true;
                    return vec![Parsed::Delta(t.to_string())];
                }
                Vec::new()
            }
            Some("assistant") => {
                if let Some(err) = v.get("error").filter(|e| !e.is_null()) {
                    let msg = err
                        .as_str()
                        .or_else(|| err.get("message").and_then(Value::as_str))
                        .unwrap_or("claude assistant error");
                    return vec![Parsed::Error(msg.to_string())];
                }
                if self.saw_partial {
                    return Vec::new();
                }
                let text: String = v
                    .pointer("/message/content")
                    .and_then(Value::as_array)
                    .map(|blocks| {
                        blocks
                            .iter()
                            .filter(|b| b.get("type").and_then(Value::as_str) == Some("text"))
                            .filter_map(|b| b.get("text").and_then(Value::as_str))
                            .collect()
                    })
                    .unwrap_or_default();
                if text.is_empty() {
                    return Vec::new();
                }
                self.messages += 1;
                let sep = if self.messages > 1 { "\n\n" } else { "" };
                vec![Parsed::Delta(format!("{sep}{text}"))]
            }
            Some("result") => {
                let text = v.get("result").and_then(Value::as_str).unwrap_or("").to_string();
                let failed = v.get("is_error").and_then(Value::as_bool) == Some(true)
                    || v.get("subtype").and_then(Value::as_str).is_some_and(|s| s != "success");
                if failed {
                    let reason = if text.trim().is_empty() {
                        v.get("subtype").and_then(Value::as_str).unwrap_or("claude reported an error").to_string()
                    } else {
                        text
                    };
                    vec![Parsed::Fatal(reason)]
                } else {
                    vec![Parsed::Final(text)]
                }
            }
            _ => Vec::new(),
        }
    }
}

/// `codex exec --json` lines, current (`item.completed`) and older (`msg`) shapes.
#[derive(Default)]
pub(crate) struct CodexJsonParser {
    saw_delta: bool,
    messages: usize,
}

impl CodexJsonParser {
    fn message(&mut self, text: &str) -> Vec<Parsed> {
        if text.is_empty() {
            return Vec::new();
        }
        self.messages += 1;
        let sep = if self.messages > 1 { "\n\n" } else { "" };
        vec![Parsed::Delta(format!("{sep}{text}"))]
    }

    pub(crate) fn parse(&mut self, v: &Value) -> Vec<Parsed> {
        if let Some(msg) = v.get("msg").filter(|m| m.is_object()) {
            return match msg.get("type").and_then(Value::as_str) {
                Some("agent_message_delta") => {
                    self.saw_delta = true;
                    msg.get("delta").and_then(Value::as_str).map(|d| vec![Parsed::Delta(d.to_string())]).unwrap_or_default()
                }
                Some("agent_message") if !self.saw_delta => {
                    let text = msg.get("message").and_then(Value::as_str).unwrap_or("").to_string();
                    self.message(&text)
                }
                Some("error") => vec![Parsed::Fatal(msg.get("message").and_then(Value::as_str).unwrap_or("codex error").to_string())],
                _ => Vec::new(),
            };
        }
        match v.get("type").and_then(Value::as_str) {
            Some("item.completed") => {
                let item = &v["item"];
                let kind = item.get("type").or_else(|| item.get("item_type")).and_then(Value::as_str);
                if matches!(kind, Some("agent_message" | "assistant_message")) && !self.saw_delta {
                    let text = item.get("text").and_then(Value::as_str).unwrap_or("").to_string();
                    return self.message(&text);
                }
                Vec::new()
            }
            Some(t)
                if t.ends_with("delta")
                    && !t.contains("reasoning")
                    && !t.contains("command")
                    && !t.contains("tool")
                    && !t.contains("function")
                    && (t.contains("agent_message")
                        || t.contains("assistant_message")
                        || t.contains("output_text")) =>
            {
                let d = v.get("delta").and_then(|d| if d.is_string() { Some(d) } else { d.get("text") });
                match d.and_then(Value::as_str) {
                    Some(text) => {
                        self.saw_delta = true;
                        vec![Parsed::Delta(text.to_string())]
                    }
                    None => Vec::new(),
                }
            }
            Some("turn.failed") => vec![Parsed::Fatal(
                v.pointer("/error/message").and_then(Value::as_str).unwrap_or("codex turn failed").to_string(),
            )],
            Some("error") => vec![Parsed::Error(v.get("message").and_then(Value::as_str).unwrap_or("codex error").to_string())],
            _ => Vec::new(),
        }
    }
}

/// Snippet length per source in the Ask prompt.
const SOURCE_SNIPPET_CHARS: usize = 600;

/// The prompt for a grounded Ask: the question plus numbered Engram sources.
pub fn build_ask_prompt(query: &str, hits: &[SearchHit]) -> String {
    let mut out = String::from(
        "You are answering a question from the user's Engram second brain (their saved captures).\n\
         Answer from the sources below and cite them inline by number, like [1]. If the sources do \
         not answer the question, say so in one sentence, then answer from general knowledge and \
         label that part. Be concise. Do not edit files or run commands.\n\n",
    );
    out.push_str("Question: ");
    out.push_str(query.trim());
    out.push_str("\n\n");
    if hits.is_empty() {
        out.push_str("Sources: none matched.\n");
        return out;
    }
    out.push_str("Sources:\n");
    for (i, h) in hits.iter().enumerate() {
        out.push_str(&format!("\n[{}] {} (id: {}, space: {})\n", i + 1, h.title, h.id, h.space));
        if !h.intent.trim().is_empty() {
            out.push_str(&format!("Why saved: {}\n", h.intent.trim()));
        }
        if let Some(url) = h.source_url.as_deref().filter(|u| !u.is_empty()) {
            out.push_str(&format!("URL: {url}\n"));
        }
        let snippet = h.summary.as_deref().filter(|s| !s.trim().is_empty()).unwrap_or(&h.snippet);
        if !snippet.trim().is_empty() {
            out.push_str(&format!("Excerpt: {}\n", truncate_chars(snippet.trim(), SOURCE_SNIPPET_CHARS)));
        }
    }
    out.push_str("\nFull capture text is available through Engram's MCP `brain_get` tool if you have it.\n");
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn claude_parser_prefers_partials_and_reports_errors() {
        let mut p = ClaudeStreamParser::default();
        assert!(p.parse(&json!({"type":"system","subtype":"init"})).is_empty());
        assert_eq!(
            p.parse(&json!({"type":"assistant","message":{"content":[{"type":"text","text":"Hello"},{"type":"tool_use"}]}})),
            vec![Parsed::Delta("Hello".into())]
        );
        assert_eq!(
            p.parse(&json!({"type":"assistant","message":{"content":[{"type":"text","text":"Again"}]}})),
            vec![Parsed::Delta("\n\nAgain".into())]
        );
        assert_eq!(p.parse(&json!({"type":"result","subtype":"success","is_error":false,"result":"Hello\n\nAgain"})), vec![Parsed::Final("Hello\n\nAgain".into())]);

        let mut partial = ClaudeStreamParser::default();
        let d = json!({"type":"stream_event","event":{"type":"content_block_delta","delta":{"type":"text_delta","text":"He"}}});
        assert_eq!(partial.parse(&d), vec![Parsed::Delta("He".into())]);
        assert!(partial.parse(&json!({"type":"assistant","message":{"content":[{"type":"text","text":"Hello"}]}})).is_empty());

        let mut err = ClaudeStreamParser::default();
        assert_eq!(
            err.parse(&json!({"type":"assistant","error":"authentication_failed","message":{"content":[{"type":"text","text":"Invalid API key"}]}})),
            vec![Parsed::Error("authentication_failed".into())]
        );
        assert_eq!(
            err.parse(&json!({"type":"result","subtype":"success","is_error":true,"result":"Invalid API key · Please run /login"})),
            vec![Parsed::Fatal("Invalid API key · Please run /login".into())]
        );
        let mut null_err = ClaudeStreamParser::default();
        assert_eq!(
            null_err.parse(&json!({"type":"assistant","error":null,"message":{"content":[{"type":"text","text":"Still works"}]}})),
            vec![Parsed::Delta("Still works".into())]
        );
    }

    #[test]
    fn codex_parser_handles_new_and_legacy_events() {
        let mut p = CodexJsonParser::default();
        assert!(p.parse(&json!({"type":"thread.started","thread_id":"t"})).is_empty());
        assert!(p.parse(&json!({"type":"response.reasoning_summary_text.delta","delta":"internal thought"})).is_empty());
        assert!(p.parse(&json!({"type":"item.completed","item":{"type":"reasoning","text":"thinking"}})).is_empty());
        assert_eq!(p.parse(&json!({"type":"item.completed","item":{"id":"i","type":"agent_message","text":"Answer"}})), vec![Parsed::Delta("Answer".into())]);
        assert_eq!(
            p.parse(&json!({"type":"turn.failed","error":{"message":"Not logged in"}})),
            vec![Parsed::Fatal("Not logged in".into())]
        );
        assert_eq!(p.parse(&json!({"type":"error","message":"reconnecting"})), vec![Parsed::Error("reconnecting".into())]);

        let mut legacy = CodexJsonParser::default();
        assert_eq!(legacy.parse(&json!({"id":"0","msg":{"type":"agent_message_delta","delta":"Hi"}})), vec![Parsed::Delta("Hi".into())]);
        assert!(legacy.parse(&json!({"id":"0","msg":{"type":"agent_message","message":"Hi"}})).is_empty());
    }

    #[test]
    fn ask_prompt_numbers_sources() {
        let hit: SearchHit = serde_json::from_value(json!({
            "id":"01ABC","type":"note","title":"Hooks that work","space":"video-editing","intent":"pacing ideas",
            "tags":[],"source_url":"https://example.com/h","captured_at":"2026-01-01T00:00:00Z","confidence":0.9,
            "status":"active","score":1.0,"snippet":"Open on motion"
        }))
        .unwrap();
        let p = build_ask_prompt("  what hooks? ", &[hit]);
        assert!(p.contains("Question: what hooks?\n"));
        assert!(p.contains("[1] Hooks that work (id: 01ABC, space: video-editing)"));
        assert!(p.contains("URL: https://example.com/h"));
        assert!(p.contains("Excerpt: Open on motion"));
        assert!(build_ask_prompt("q", &[]).contains("Sources: none matched."));
    }
}
