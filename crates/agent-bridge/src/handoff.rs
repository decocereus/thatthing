//! Hand captures to an agent: a T3 Code thread over MCP, or a ready-to-run CLI command.

use crate::proc::{redact, truncate_chars};
use anyhow::{Context, Result, anyhow, bail};
use engram_protocol::{CaptureItem, LinkTargetKind};
use reqwest::header::{ACCEPT, CONTENT_TYPE};
use serde_json::{Value, json};
use std::sync::OnceLock;
use std::time::Duration;
use url::Url;

fn shared_mcp_client() -> Result<&'static reqwest::Client> {
    static CLIENT: OnceLock<std::result::Result<reqwest::Client, String>> = OnceLock::new();
    let res = CLIENT.get_or_init(|| {
        reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(Duration::from_secs(2))
            .build()
            .map_err(|e| e.to_string())
    });
    res.as_ref().map_err(|e| anyhow!("{e}"))
}

/// Body excerpt length per capture in a handoff prompt.
pub const HANDOFF_EXCERPT_CHARS: usize = 1200;
/// Maximum HTTP response bytes buffered from a T3 Code MCP endpoint.
const MAX_MCP_RESPONSE_BYTES: usize = 2 * 1024 * 1024;
/// MCP protocol version Engram sends to T3 Code.
pub const MCP_PROTOCOL_VERSION: &str = "2024-11-05";
/// Thread-creation tools T3 Code may expose, most preferred first.
pub const THREAD_TOOLS: &[&str] = &[
    "t3_thread_create",
    "t3_thread_launch",
    "delegate_task",
    "create_thread",
];

/// The task prompt for a handoff. Always starts with `# Task`, so it can never be read as a
/// command-line flag.
pub fn build_handoff_prompt(instruction: &str, captures: &[CaptureItem]) -> String {
    let mut out = format!(
        "# Task\n\n{}\n\n# Context from Engram\n\n",
        instruction.trim()
    );
    out.push_str(&format!(
        "The user handed off {} capture(s) from their Engram second brain. Each excerpt below is \
         cut short; call Engram's MCP `brain_get` tool with a capture id for its full content.\n",
        captures.len()
    ));
    for (i, item) in captures.iter().enumerate() {
        let fm = &item.frontmatter;
        out.push_str(&format!("\n## {}. {}\n\n", i + 1, fm.title.trim()));
        out.push_str(&format!("- id: {}\n- space: {}\n", fm.id, fm.space));
        if let Some(group) = fm.group.as_deref().filter(|g| !g.is_empty()) {
            out.push_str(&format!("- group: {group}\n"));
        }
        if !fm.intent.trim().is_empty() {
            out.push_str(&format!("- intent: {}\n", fm.intent.trim()));
        }
        if let Some(url) = fm.source_url.as_deref().filter(|u| !u.is_empty()) {
            out.push_str(&format!("- source_url: {url}\n"));
        }
        if !fm.tags.is_empty() {
            out.push_str(&format!("- tags: {}\n", fm.tags.join(", ")));
        }
        if !fm.links.is_empty() {
            let links: Vec<String> = fm
                .links
                .iter()
                .map(|l| {
                    let kind = match l.target_kind {
                        LinkTargetKind::Capture => "capture",
                        LinkTargetKind::Space => "space",
                    };
                    match l.reason.as_deref().filter(|r| !r.is_empty()) {
                        Some(r) => format!("{kind} {} ({r})", l.target),
                        None => format!("{kind} {}", l.target),
                    }
                })
                .collect();
            out.push_str(&format!("- links: {}\n", links.join("; ")));
        }
        let body = item.body.trim();
        if !body.is_empty() {
            out.push_str("\nExcerpt:\n\n");
            for line in truncate_chars(body, HANDOFF_EXCERPT_CHARS).lines() {
                out.push_str("> ");
                out.push_str(line);
                out.push('\n');
            }
        }
    }
    out
}

/// Check an MCP endpoint URL: `http`/`https`, a host, and no embedded credentials.
pub fn validate_mcp_url(raw: &str) -> Result<Url> {
    validate_http_url(raw, "MCP URL")
}

/// Check a service URL: `http`/`https`, a host, no embedded credentials, and no query/fragment.
/// Errors name the URL as `what` and never repeat it.
pub fn validate_http_url(raw: &str, what: &str) -> Result<Url> {
    let url = Url::parse(raw.trim()).map_err(|e| anyhow!("invalid {what}: {e}"))?;
    if !matches!(url.scheme(), "http" | "https") {
        bail!("{what} must use http or https");
    }
    if url.host_str().is_none_or(str::is_empty) {
        bail!("{what} needs a host");
    }
    if !url.username().is_empty() || url.password().is_some() {
        bail!("{what} must not contain credentials");
    }
    if url.query().is_some() || url.fragment().is_some() {
        bail!("{what} must not contain a query string or fragment");
    }
    Ok(url)
}

/// Quote `s` for a POSIX shell: single quotes, with embedded `'` closed and escaped.
pub fn shell_quote(s: &str) -> String {
    format!("'{}'", s.replace('\0', "").replace('\'', r"'\''"))
}

/// A terminal command that opens `harness` with `prompt`, using `binary_path` when known so
/// Terminal.app does not depend on `PATH` containing `~/.local/bin` or `~/.bun/bin`.
pub fn launch_command_with_binary(
    harness: &str,
    binary_path: Option<&str>,
    prompt: &str,
) -> Option<String> {
    let bin = binary_path
        .map(str::trim)
        .filter(|p| !p.is_empty())
        .map(shell_quote);
    let quoted = shell_quote(prompt);
    match harness {
        "claude" => Some(format!("{} {quoted}", bin.as_deref().unwrap_or("claude"))),
        "codex" => Some(format!("{} {quoted}", bin.as_deref().unwrap_or("codex"))),
        "opencode" => Some(format!(
            "{} --prompt {quoted}",
            bin.as_deref().unwrap_or("opencode")
        )),
        _ => None,
    }
}

/// A thread T3 Code created.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ThreadRef {
    pub thread_id: Option<String>,
    pub thread_url: Option<String>,
}

/// Minimal Streamable HTTP MCP client for T3 Code. Never follows redirects.
pub struct T3McpClient {
    http: &'static reqwest::Client,
    timeout: Duration,
    url: Url,
    session: Option<String>,
    next_id: u64,
}

impl T3McpClient {
    pub fn new(url: Url) -> Result<Self> {
        Self::with_timeout(url, Duration::from_secs(10))
    }

    pub fn with_timeout(url: Url, timeout: Duration) -> Result<Self> {
        let http = shared_mcp_client()?;
        Ok(Self {
            http,
            timeout,
            url,
            session: None,
            next_id: 0,
        })
    }

    async fn post(&mut self, body: Value) -> Result<Option<Value>> {
        let mut req = self
            .http
            .post(self.url.clone())
            .timeout(self.timeout)
            .header(ACCEPT, "application/json, text/event-stream")
            .json(&body);
        if let Some(sid) = &self.session {
            req = req.header("Mcp-Session-Id", sid);
        }
        let resp = req
            .send()
            .await
            .context("T3 Code MCP endpoint is unreachable")?;
        let status = resp.status();
        if status.is_redirection() {
            bail!(
                "T3 Code MCP endpoint answered with a redirect ({status}); redirects are not followed"
            );
        }
        if !status.is_success() {
            bail!("T3 Code MCP endpoint returned {status}");
        }
        if let Some(sid) = resp
            .headers()
            .get("mcp-session-id")
            .and_then(|v| v.to_str().ok())
        {
            self.session = Some(sid.to_string());
        }
        let is_sse = resp
            .headers()
            .get(CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .is_some_and(|ct| {
                ct.trim()
                    .to_ascii_lowercase()
                    .starts_with("text/event-stream")
            });
        let id = body.get("id").cloned();
        if is_sse {
            return read_sse_rpc_reply(resp, id.as_ref()).await;
        }
        let text = read_bounded_body(resp).await?;
        if text.trim().is_empty() {
            return Ok(None);
        }
        Ok(Some(
            serde_json::from_str(&text).context("T3 Code MCP endpoint returned invalid JSON")?,
        ))
    }

    async fn rpc(&mut self, method: &str, params: Value) -> Result<Value> {
        self.next_id += 1;
        let reply = self
            .post(
                json!({ "jsonrpc": "2.0", "id": self.next_id, "method": method, "params": params }),
            )
            .await?
            .ok_or_else(|| anyhow!("T3 Code returned no reply to {method}"))?;
        if let Some(err) = reply.get("error") {
            let msg = err
                .get("message")
                .and_then(Value::as_str)
                .unwrap_or("unknown error");
            bail!(
                "T3 Code {method} failed: {}",
                truncate_chars(&redact(msg), 300)
            );
        }
        Ok(reply.get("result").cloned().unwrap_or(Value::Null))
    }

    /// `initialize` plus the `notifications/initialized` notification.
    pub async fn initialize(&mut self) -> Result<Value> {
        let result = self
            .rpc(
                "initialize",
                json!({
                    "protocolVersion": MCP_PROTOCOL_VERSION,
                    "capabilities": {},
                    "clientInfo": { "name": "engram", "version": env!("CARGO_PKG_VERSION") },
                }),
            )
            .await?;
        // Servers that do not expect the notification may reject it; the session still works.
        let _ = self
            .post(json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }))
            .await;
        Ok(result)
    }

    pub async fn list_tools(&mut self) -> Result<Vec<Value>> {
        let result = self.rpc("tools/list", json!({})).await?;
        Ok(result
            .get("tools")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default())
    }

    pub async fn call_tool(&mut self, name: &str, arguments: Value) -> Result<Value> {
        let result = self
            .rpc(
                "tools/call",
                json!({ "name": name, "arguments": arguments }),
            )
            .await?;
        if result.get("isError").and_then(Value::as_bool) == Some(true) {
            let text = content_texts(&result).join(" ");
            bail!(
                "T3 Code {name} failed: {}",
                truncate_chars(&redact(text.trim()), 300)
            );
        }
        Ok(result)
    }

    /// Create a thread that starts on `prompt`, using the best thread tool T3 Code offers.
    pub async fn create_thread(
        &mut self,
        title: &str,
        prompt: &str,
        project_id: Option<&str>,
    ) -> Result<ThreadRef> {
        self.initialize().await?;
        let tools = self.list_tools().await.unwrap_or_default();
        let find = |name: &str| {
            tools
                .iter()
                .find(|t| t.get("name").and_then(Value::as_str) == Some(name))
        };
        let (tool, schema) = THREAD_TOOLS
            .iter()
            .find_map(|name| {
                find(name).map(|t| (*name, t.pointer("/inputSchema/properties").cloned()))
            })
            .unwrap_or((THREAD_TOOLS[0], None));
        let has = |key: &str| schema.as_ref().and_then(|p| p.get(key)).is_some();
        let prompt_key = if has("task") || (schema.is_none() && tool == "delegate_task") {
            "task"
        } else {
            "prompt"
        };
        let mut args = json!({ prompt_key: prompt });
        if schema.is_none() || has("title") {
            args["title"] = json!(title);
        }
        if let Some(project) = project_id.filter(|p| !p.trim().is_empty()) {
            if has("projectId") || schema.is_none() {
                args["projectId"] = json!(project);
            } else if has("project_id") {
                args["project_id"] = json!(project);
            } else if schema
                .as_ref()
                .and_then(|p| p.pointer("/target/properties/projectId"))
                .is_some()
            {
                args["target"] = json!({ "projectId": project });
            }
        }
        let result = self.call_tool(tool, args).await?;
        Ok(parse_thread_result(&result))
    }
}

async fn read_bounded_body(mut resp: reqwest::Response) -> Result<String> {
    let mut buf = Vec::new();
    while let Some(chunk) = resp.chunk().await? {
        if buf.len().saturating_add(chunk.len()) > MAX_MCP_RESPONSE_BYTES {
            bail!("T3 Code MCP response exceeded size limit");
        }
        buf.extend_from_slice(&chunk);
    }
    Ok(String::from_utf8_lossy(&buf).into_owned())
}

/// Read an SSE response incrementally from raw UTF-8 byte buffers so multi-byte characters
/// split across TCP chunks decode intact, returning as soon as `expected_id` arrives.
async fn read_sse_rpc_reply(
    mut resp: reqwest::Response,
    expected_id: Option<&Value>,
) -> Result<Option<Value>> {
    let mut pending: Vec<u8> = Vec::new();
    let mut data_lines: Vec<String> = Vec::new();
    let mut total_bytes = 0usize;

    let parse_block = |lines: &mut Vec<String>| -> Option<Value> {
        if lines.is_empty() {
            return None;
        }
        let payload = lines.join("\n");
        lines.clear();
        let v = serde_json::from_str::<Value>(payload.trim()).ok()?;
        (expected_id.is_none() || v.get("id") == expected_id).then_some(v)
    };

    while let Some(chunk) = resp.chunk().await? {
        total_bytes = total_bytes.saturating_add(chunk.len());
        if total_bytes > MAX_MCP_RESPONSE_BYTES {
            bail!("T3 Code MCP SSE response exceeded size limit");
        }
        pending.extend_from_slice(&chunk);
        while let Some(nl) = pending.iter().position(|&b| b == b'\n') {
            let line_bytes = if nl > 0 && pending[nl - 1] == b'\r' {
                &pending[..nl - 1]
            } else {
                &pending[..nl]
            };
            let raw_line = String::from_utf8_lossy(line_bytes).into_owned();
            pending.drain(..=nl);
            if raw_line.is_empty() {
                if let Some(found) = parse_block(&mut data_lines) {
                    return Ok(Some(found));
                }
            } else if let Some(d) = raw_line.strip_prefix("data:") {
                data_lines.push(d.strip_prefix(' ').unwrap_or(d).to_string());
            }
        }
    }
    if !pending.is_empty() {
        let trimmed = pending.strip_suffix(b"\r").unwrap_or(&pending);
        let raw_line = String::from_utf8_lossy(trimmed);
        if let Some(d) = raw_line.strip_prefix("data:") {
            data_lines.push(d.strip_prefix(' ').unwrap_or(d).to_string());
        }
    }
    Ok(parse_block(&mut data_lines))
}

fn content_texts(result: &Value) -> Vec<String> {
    result
        .get("content")
        .and_then(Value::as_array)
        .map(|blocks| {
            blocks
                .iter()
                .filter_map(|b| b.get("text").and_then(Value::as_str))
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default()
}

/// Thread id and URL from a `tools/call` result: `structuredContent`, or JSON in a text block.
pub fn parse_thread_result(result: &Value) -> ThreadRef {
    let mut objects: Vec<Value> = Vec::new();
    if let Some(sc) = result.get("structuredContent").filter(|v| v.is_object()) {
        objects.push(sc.clone());
    }
    objects.extend(
        content_texts(result)
            .iter()
            .filter_map(|t| serde_json::from_str::<Value>(t.trim()).ok())
            .filter(Value::is_object),
    );
    objects.push(result.clone());
    let nested: Vec<Value> = objects
        .iter()
        .filter_map(|o| o.get("thread").filter(|t| t.is_object()).cloned())
        .collect();
    objects.extend(nested);

    let pick = |keys: &[&str]| -> Option<String> {
        objects.iter().find_map(|o| {
            keys.iter().find_map(|k| {
                o.get(*k)
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
            })
        })
    };
    ThreadRef {
        thread_id: pick(&["threadId", "thread_id", "childThreadId", "id"]),
        thread_url: pick(&["threadUrl", "thread_url", "link", "url"]),
    }
}

/// Thread title for a handoff: the instruction's first line, shortened.
pub fn handoff_title(instruction: &str) -> String {
    let first = instruction
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .unwrap_or("Engram handoff");
    truncate_chars(first, 80)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use engram_protocol::{CaptureFrontmatter, CaptureLink, CaptureType, LinkSource};

    pub(crate) fn capture(id: &str, title: &str, body: &str) -> CaptureItem {
        CaptureItem {
            frontmatter: CaptureFrontmatter {
                id: id.into(),
                capture_type: CaptureType::Note,
                title: title.into(),
                author: None,
                source_url: Some("https://example.com/a".into()),
                attachment_path: None,
                captured_at: chrono::Utc::now(),
                space: "building".into(),
                intent: "agent ideas".into(),
                tags: vec!["rust".into()],
                confidence: 1.0,
                status: "active".into(),
                domain: None,
                thumbnail_url: None,
                duration_secs: None,
                word_count: None,
                summary: None,
                pinned: false,
                enrichment_status: None,
                group: None,
                media_category: None,
                links: vec![CaptureLink {
                    target: "01OTHER".into(),
                    target_kind: LinkTargetKind::Capture,
                    reason: Some("same topic".into()),
                    source: LinkSource::User,
                    weight: 1.0,
                }],
                handoffs: vec![],
            },
            body: body.into(),
            rel_path: format!("captures/{id}.md"),
        }
    }

    #[test]
    fn handoff_prompt_lists_each_capture_with_a_bounded_excerpt() {
        let long = "x".repeat(HANDOFF_EXCERPT_CHARS * 2);
        let p = build_handoff_prompt(
            "Build a prototype\nusing these",
            &[
                capture("01A", "First", "line one\nline two"),
                capture("01B", "Second", &long),
            ],
        );
        assert!(p.starts_with("# Task\n\nBuild a prototype\nusing these\n"));
        assert!(p.contains("## 1. First"));
        assert!(p.contains("- id: 01A"));
        assert!(p.contains("- space: building"));
        assert!(p.contains("- intent: agent ideas"));
        assert!(p.contains("- source_url: https://example.com/a"));
        assert!(p.contains("- links: capture 01OTHER (same topic)"));
        assert!(p.contains("> line one\n> line two\n"));
        assert!(p.contains("`brain_get`"));
        assert!(
            p.len() < HANDOFF_EXCERPT_CHARS * 2 + 2000,
            "excerpt is bounded"
        );
    }

    #[test]
    fn mcp_urls_are_validated() {
        assert!(validate_mcp_url("http://127.0.0.1:3773/mcp").is_ok());
        assert!(validate_mcp_url("https://t3.example/mcp").is_ok());
        for bad in [
            "file:///etc/passwd",
            "ftp://x/mcp",
            "http://user:pw@127.0.0.1/mcp",
            "http://user@host/mcp",
            "not a url",
            "unix:/tmp/sock",
        ] {
            assert!(validate_mcp_url(bad).is_err(), "{bad} should be rejected");
        }
    }

    #[test]
    fn launch_commands_are_shell_safe() {
        let prompt = "# Task\n\nit's $(rm -rf ~) `x`";
        let cmd = launch_command_with_binary("claude", None, prompt).unwrap();
        assert_eq!(cmd, "claude '# Task\n\nit'\\''s $(rm -rf ~) `x`'");
        let out = std::process::Command::new("/bin/sh")
            .arg("-c")
            .arg(format!("printf %s {}", shell_quote(prompt)))
            .output()
            .unwrap();
        assert_eq!(String::from_utf8(out.stdout).unwrap(), prompt);
        assert!(
            launch_command_with_binary("opencode", None, "p")
                .unwrap()
                .starts_with("opencode --prompt '")
        );
        assert!(launch_command_with_binary("codex-acp", None, "p").is_none());
        let with_bin =
            launch_command_with_binary("claude", Some("/Users/a b/.local/bin/claude"), "hi")
                .unwrap();
        assert_eq!(with_bin, "'/Users/a b/.local/bin/claude' 'hi'");
        let opencode_bin =
            launch_command_with_binary("opencode", Some("/Users/u/.bun/bin/opencode"), "hi")
                .unwrap();
        assert_eq!(opencode_bin, "'/Users/u/.bun/bin/opencode' --prompt 'hi'");
        assert_eq!(
            launch_command_with_binary("codex", Some("   "), "hi").unwrap(),
            "codex 'hi'"
        );
    }

    #[test]
    fn thread_results_parse_from_structured_or_text_content() {
        let a = json!({"structuredContent":{"threadId":"t1","threadUrl":"t3://thread/t1"},"content":[]});
        assert_eq!(
            parse_thread_result(&a),
            ThreadRef {
                thread_id: Some("t1".into()),
                thread_url: Some("t3://thread/t1".into())
            }
        );
        let b = json!({"content":[{"type":"text","text":"{\"childThreadId\":\"c9\",\"link\":\"https://t3/c9\"}"}]});
        assert_eq!(
            parse_thread_result(&b),
            ThreadRef {
                thread_id: Some("c9".into()),
                thread_url: Some("https://t3/c9".into())
            }
        );
        let c = json!({"content":[{"type":"text","text":"{\"thread\":{\"thread_id\":\"n1\"}}"}]});
        assert_eq!(parse_thread_result(&c).thread_id.as_deref(), Some("n1"));
        assert_eq!(
            parse_thread_result(&json!({"content":[{"type":"text","text":"started"}]})),
            ThreadRef::default()
        );
        assert_eq!(handoff_title("\n  Ship it  \nmore"), "Ship it");
    }
}
