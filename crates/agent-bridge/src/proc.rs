//! Small helpers for running harness CLIs with bounded time and output.

use std::ffi::OsString;
use std::path::Path;
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::AsyncReadExt;
use tokio::process::{ChildStderr, Command};

/// Bytes of a harness's stderr kept for error messages.
pub(crate) const STDERR_TAIL_BYTES: usize = 4096;
/// Maximum bytes kept per pipe from short-lived CLI commands (probes, PATH lookup).
pub(crate) const MAX_CMD_OUTPUT_BYTES: usize = 256 * 1024;
/// Maximum bytes read for a single JSONL stdout line from a streaming harness.
pub(crate) const MAX_JSONL_LINE_BYTES: usize = 2 * 1024 * 1024;
/// Maximum total answer bytes accumulated from a single Ask session.
pub(crate) const MAX_ASK_ANSWER_BYTES: usize = 2 * 1024 * 1024;

#[derive(Debug)]
pub(crate) struct CmdOutput {
    pub success: bool,
    pub stdout: String,
    pub stderr: String,
}

#[derive(Debug)]
pub(crate) enum RunError {
    Timeout,
    Spawn(String),
}

/// How long pipe readers may keep reading after the child exits. A pipe can stay open past
/// exit when another process inherited its write end: on macOS, `std` sets `FD_CLOEXEC` on
/// new pipes in a separate step, so a child forked concurrently (e.g. a long-running ACP agent
/// from a parallel probe) may hold it. Waiting for EOF would then wait on that other process.
pub(crate) const PIPE_DRAIN_GRACE: Duration = Duration::from_millis(300);

struct AbortOnDrop(tokio::task::AbortHandle);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// Read `src` into a bounded shared buffer in the background, so partial output survives an abort.
fn spawn_collector<R: tokio::io::AsyncRead + Unpin + Send + 'static>(
    src: Option<R>,
) -> (Arc<Mutex<Vec<u8>>>, tokio::task::JoinHandle<()>) {
    let buf = Arc::new(Mutex::new(Vec::new()));
    let sink = buf.clone();
    let handle = tokio::spawn(async move {
        let Some(mut src) = src else { return };
        let mut chunk = [0u8; 4096];
        while let Ok(n) = src.read(&mut chunk).await {
            if n == 0 {
                break;
            }
            let mut guard = sink.lock().unwrap_or_else(|p| p.into_inner());
            let remaining = MAX_CMD_OUTPUT_BYTES.saturating_sub(guard.len());
            if remaining > 0 {
                guard.extend_from_slice(&chunk[..n.min(remaining)]);
            }
            if guard.len() >= MAX_CMD_OUTPUT_BYTES {
                break;
            }
        }
    });
    (buf, handle)
}

/// Read one newline-delimited line from `reader` without exceeding `max_bytes` in memory.
/// If a line is longer than `max_bytes`, the excess bytes up to the next `\n` are discarded.
pub(crate) async fn read_bounded_line<R: tokio::io::AsyncBufRead + Unpin>(
    reader: &mut R,
    max_bytes: usize,
) -> std::io::Result<Option<String>> {
    use tokio::io::AsyncBufReadExt;
    let mut out = Vec::new();
    let mut saw_any = false;
    loop {
        let buf = reader.fill_buf().await?;
        if buf.is_empty() {
            return Ok(saw_any.then(|| String::from_utf8_lossy(&out).into_owned()));
        }
        saw_any = true;
        if let Some(pos) = buf.iter().position(|&b| b == b'\n') {
            let take = pos.min(max_bytes.saturating_sub(out.len()));
            out.extend_from_slice(&buf[..take]);
            reader.consume(pos + 1);
            if out.last() == Some(&b'\r') {
                out.pop();
            }
            return Ok(Some(String::from_utf8_lossy(&out).into_owned()));
        }
        let take = buf.len().min(max_bytes.saturating_sub(out.len()));
        out.extend_from_slice(&buf[..take]);
        let consumed = buf.len();
        reader.consume(consumed);
    }
}

/// Run `bin args` with stdin closed, killing it if it outlives `timeout`. Returns once the
/// child exits and its output is drained (or [`PIPE_DRAIN_GRACE`] passes).
pub(crate) async fn run_bounded(bin: &Path, args: &[&str], path_env: &OsString, timeout: Duration) -> Result<CmdOutput, RunError> {
    let mut child = Command::new(bin)
        .args(args)
        .env("PATH", path_env)
        .env("NO_COLOR", "1")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .map_err(|e| RunError::Spawn(e.to_string()))?;
    let (out_buf, out_task) = spawn_collector(child.stdout.take());
    let (err_buf, err_task) = spawn_collector(child.stderr.take());
    let _out_guard = AbortOnDrop(out_task.abort_handle());
    let _err_guard = AbortOnDrop(err_task.abort_handle());
    let status = match tokio::time::timeout(timeout, child.wait()).await {
        Err(_) => return Err(RunError::Timeout),
        Ok(Err(e)) => return Err(RunError::Spawn(e.to_string())),
        Ok(Ok(status)) => status,
    };
    let drained = async {
        let _ = out_task.await;
        let _ = err_task.await;
    };
    let _ = tokio::time::timeout(PIPE_DRAIN_GRACE, drained).await;
    let text = |b: &Arc<Mutex<Vec<u8>>>| String::from_utf8_lossy(&b.lock().unwrap_or_else(|p| p.into_inner())).into_owned();
    Ok(CmdOutput { success: status.success(), stdout: text(&out_buf), stderr: text(&err_buf) })
}

/// Keep the last [`STDERR_TAIL_BYTES`] of a child's stderr in the background.
pub(crate) fn capture_stderr_tail(stderr: Option<ChildStderr>) -> Arc<Mutex<String>> {
    let tail = Arc::new(Mutex::new(String::new()));
    if let Some(mut stderr) = stderr {
        let sink = tail.clone();
        tokio::spawn(async move {
            let mut buf = [0u8; 1024];
            while let Ok(n) = stderr.read(&mut buf).await {
                if n == 0 {
                    break;
                }
                let mut t = sink.lock().unwrap_or_else(|p| p.into_inner());
                t.push_str(&String::from_utf8_lossy(&buf[..n]));
                if t.len() > STDERR_TAIL_BYTES {
                    let mut cut = t.len() - STDERR_TAIL_BYTES;
                    while !t.is_char_boundary(cut) {
                        cut += 1;
                    }
                    t.drain(..cut);
                }
            }
        });
    }
    tail
}

pub(crate) fn read_tail(tail: &Arc<Mutex<String>>) -> String {
    tail.lock().unwrap_or_else(|p| p.into_inner()).clone()
}

/// Replace words (and `key=value` / `key:value` values) that look like credentials (API keys,
/// bearer tokens, JWTs) with `[redacted]`, preserving whitespace structure.
pub(crate) fn redact(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while !rest.is_empty() {
        let ws_len = rest.bytes().take_while(|b| b.is_ascii_whitespace()).count();
        if ws_len > 0 {
            out.push_str(&rest[..ws_len]);
            rest = &rest[ws_len..];
            continue;
        }
        let tok_len = rest
            .char_indices()
            .find(|(_, c)| c.is_ascii_whitespace())
            .map(|(i, _)| i)
            .unwrap_or(rest.len());
        let token = &rest[..tok_len];
        rest = &rest[tok_len..];
        if looks_like_secret(token) {
            out.push_str("[redacted]");
        } else if let Some(sep) = token.find(['=', ':']) {
            let (lhs, rhs) = token.split_at(sep + 1);
            if looks_like_secret(rhs) {
                out.push_str(lhs);
                out.push_str("[redacted]");
            } else {
                out.push_str(token);
            }
        } else {
            out.push_str(token);
        }
    }
    out
}

fn looks_like_secret(word: &str) -> bool {
    let w = word.trim_matches(|c: char| matches!(c, '"' | '\'' | ',' | '.' | ';' | '(' | ')' | '[' | ']'));
    let lower = w.to_ascii_lowercase();
    if ["sk-", "sk_", "ghp_", "gho_", "xox", "eyj", "eng_mcp_"].iter().any(|p| lower.starts_with(p)) && w.len() >= 12 {
        return true;
    }
    w.len() >= 32
        && !w.contains('/')
        && w.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '=' | '+'))
        && w.chars().any(|c| c.is_ascii_digit())
        && w.chars().any(|c| c.is_ascii_alphabetic())
}

/// The first non-empty line, redacted and cut to `max` chars.
pub(crate) fn first_line(text: &str, max: usize) -> Option<String> {
    let line = text.lines().map(str::trim).find(|l| !l.is_empty())?;
    Some(truncate_chars(&redact(line), max))
}

/// The last non-empty lines of `text` (redacted), joined with spaces and cut to `max` chars.
pub(crate) fn last_lines(text: &str, n: usize, max: usize) -> Option<String> {
    let lines: Vec<&str> = text.lines().map(str::trim).filter(|l| !l.is_empty()).collect();
    if lines.is_empty() {
        return None;
    }
    let start = lines.len().saturating_sub(n);
    Some(truncate_chars(&redact(&lines[start..].join(" ")), max))
}

pub(crate) fn truncate_chars(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_string();
    }
    let mut out: String = text.chars().take(max.saturating_sub(1)).collect();
    out.push('…');
    out
}

/// Whether an error message says the harness needs the user to sign in.
pub(crate) fn is_auth_error_text(text: &str) -> bool {
    let t = text.to_ascii_lowercase();
    [
        "not logged in",
        "not authenticated",
        "unauthenticated",
        "authentication required",
        "authentication_failed",
        "authentication failed",
        "auth required",
        "unauthorized",
        "please run /login",
        "please log in",
        "please login",
        "log in again",
        "login required",
        "invalid api key",
        "api key not found",
        "missing api key",
        "no credentials",
        "credentials not found",
        "token expired",
        "oauth token has expired",
        "401",
    ]
    .iter()
    .any(|needle| t.contains(needle))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redaction_hides_tokens_but_keeps_words() {
        let line = "Invalid API key sk-ant-api03-abcdefghijklmnop for user; token=AAAAbbbbCCCCdddd1234567890eeeeFFFF ok";
        let out = redact(line);
        assert!(!out.contains("sk-ant"), "{out}");
        assert!(!out.contains("AAAAbbbb"), "{out}");
        assert!(out.contains("Invalid API key"));
        assert!(redact("Bearer eyJhbGciOiJIUzI1NiJ9.payload").contains("[redacted]"));
        assert_eq!(redact("Not logged in"), "Not logged in");
        assert!(redact("tok AAAAbbbbCCCCdddd1234567890eeeeFFFF").ends_with("[redacted]"));
        let kv = redact("err:\tkey=sk-short123456789\ntoken:eng_mcp_secret12345");
        assert!(!kv.contains("sk-short"), "{kv}");
        assert!(!kv.contains("eng_mcp_secret"), "{kv}");
    }

    #[test]
    fn auth_errors_are_recognized() {
        assert!(is_auth_error_text("Invalid API key · Please run /login"));
        assert!(is_auth_error_text("Error: Not logged in"));
        assert!(is_auth_error_text("HTTP 401 Unauthorized"));
        assert!(!is_auth_error_text("rate limited, try again later"));
    }

    #[test]
    fn truncation_is_char_safe() {
        assert_eq!(truncate_chars("héllo wörld", 5), "héll…");
        assert_eq!(first_line("\n\n  first \nsecond", 80).as_deref(), Some("first"));
        assert_eq!(last_lines("a\nb\n\nc\n", 2, 80).as_deref(), Some("b c"));
    }
}
