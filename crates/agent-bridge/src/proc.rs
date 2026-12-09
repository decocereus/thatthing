//! Small helpers for running harness CLIs with bounded time and output.

use std::ffi::OsString;
use std::io;
use std::path::Path;
use std::process::{ExitStatus, Stdio};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::AsyncReadExt;
use tokio::process::{Child, ChildStderr, ChildStdin, ChildStdout, Command};

#[cfg(unix)]
unsafe extern "C" {
    fn kill(pid: i32, sig: i32) -> i32;
}

/// Child process placed in its own Unix process group so dropping on cancel/timeout kills
/// the child AND any grandchildren it spawned.
pub(crate) struct ManagedChild {
    child: Child,
    reaped: bool,
}

impl ManagedChild {
    pub(crate) fn spawn(cmd: &mut Command) -> io::Result<Self> {
        #[cfg(unix)]
        cmd.process_group(0);
        cmd.kill_on_drop(true);
        Ok(Self {
            child: cmd.spawn()?,
            reaped: false,
        })
    }

    pub(crate) fn take_stdin(&mut self) -> Option<ChildStdin> {
        self.child.stdin.take()
    }

    pub(crate) fn take_stdout(&mut self) -> Option<ChildStdout> {
        self.child.stdout.take()
    }

    pub(crate) fn take_stderr(&mut self) -> Option<ChildStderr> {
        self.child.stderr.take()
    }

    pub(crate) async fn wait(&mut self) -> io::Result<ExitStatus> {
        let status = self.child.wait().await?;
        self.reaped = true;
        Ok(status)
    }
}

impl Drop for ManagedChild {
    fn drop(&mut self) {
        if !self.reaped {
            #[cfg(unix)]
            if let Some(pid) = self.child.id() {
                if let Ok(pgid) = i32::try_from(pid) {
                    // SAFETY: POSIX `kill(-pgid, SIGKILL)` terminates the child's process group.
                    unsafe {
                        kill(-pgid, 9);
                    }
                }
            }
            let _ = self.child.start_kill();
            let _ = self.child.try_wait();
        }
    }
}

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

pub(crate) struct AbortOnDrop(pub(crate) tokio::task::AbortHandle);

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

/// Read one newline-delimited line from `reader` into caller-owned `buf` without exceeding
/// `max_bytes`. Because `buf` lives across calls, this future is **cancel-safe** inside
/// `tokio::select!`. Returns `InvalidData` if a single line exceeds `max_bytes`.
pub(crate) async fn read_bounded_line<R: tokio::io::AsyncBufRead + Unpin>(
    reader: &mut R,
    buf: &mut Vec<u8>,
    max_bytes: usize,
) -> io::Result<Option<String>> {
    use tokio::io::AsyncBufReadExt;
    loop {
        let avail = reader.fill_buf().await?;
        if avail.is_empty() {
            if buf.is_empty() {
                return Ok(None);
            }
            let line = String::from_utf8_lossy(buf).into_owned();
            buf.clear();
            return Ok(Some(line));
        }
        if let Some(pos) = avail.iter().position(|&b| b == b'\n') {
            if buf.len().saturating_add(pos) > max_bytes {
                reader.consume(pos + 1);
                buf.clear();
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "line exceeded size limit",
                ));
            }
            buf.extend_from_slice(&avail[..pos]);
            reader.consume(pos + 1);
            if buf.last() == Some(&b'\r') {
                buf.pop();
            }
            let line = String::from_utf8_lossy(buf).into_owned();
            buf.clear();
            return Ok(Some(line));
        }
        if buf.len().saturating_add(avail.len()) > max_bytes {
            let n = avail.len();
            reader.consume(n);
            buf.clear();
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "line exceeded size limit",
            ));
        }
        let n = avail.len();
        buf.extend_from_slice(avail);
        reader.consume(n);
    }
}

/// Run `bin args` with stdin closed, killing its process group if it outlives `timeout`.
pub(crate) async fn run_bounded(
    bin: &Path,
    args: &[&str],
    path_env: &OsString,
    timeout: Duration,
) -> Result<CmdOutput, RunError> {
    let mut cmd = Command::new(bin);
    cmd.args(args)
        .env("PATH", path_env)
        .env("NO_COLOR", "1")
        .env_remove("CLAUDECODE")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = ManagedChild::spawn(&mut cmd).map_err(|e| RunError::Spawn(e.to_string()))?;
    let (out_buf, out_task) = spawn_collector(child.take_stdout());
    let (err_buf, err_task) = spawn_collector(child.take_stderr());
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
    let text = |b: &Arc<Mutex<Vec<u8>>>| {
        String::from_utf8_lossy(&b.lock().unwrap_or_else(|p| p.into_inner())).into_owned()
    };
    Ok(CmdOutput {
        success: status.success(),
        stdout: text(&out_buf),
        stderr: text(&err_buf),
    })
}

/// Keep the last [`STDERR_TAIL_BYTES`] raw bytes of a child's stderr in the background,
/// aborting the collector task when the returned guard drops.
pub(crate) fn capture_stderr_tail(
    stderr: Option<ChildStderr>,
) -> (Arc<Mutex<Vec<u8>>>, Option<AbortOnDrop>) {
    let tail = Arc::new(Mutex::new(Vec::new()));
    let guard = stderr.map(|mut stderr| {
        let sink = tail.clone();
        let handle = tokio::spawn(async move {
            let mut buf = [0u8; 1024];
            while let Ok(n) = stderr.read(&mut buf).await {
                if n == 0 {
                    break;
                }
                let mut t = sink.lock().unwrap_or_else(|p| p.into_inner());
                t.extend_from_slice(&buf[..n]);
                if t.len() > STDERR_TAIL_BYTES {
                    let drop_n = t.len() - STDERR_TAIL_BYTES;
                    t.drain(..drop_n);
                }
            }
        });
        AbortOnDrop(handle.abort_handle())
    });
    (tail, guard)
}

pub(crate) fn read_tail(tail: &Arc<Mutex<Vec<u8>>>) -> String {
    let bytes = tail.lock().unwrap_or_else(|p| p.into_inner());
    String::from_utf8_lossy(&bytes).into_owned()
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
    let w = word
        .trim_matches(|c: char| matches!(c, '"' | '\'' | ',' | '.' | ';' | '(' | ')' | '[' | ']'));
    let lower = w.to_ascii_lowercase();
    if ["sk-", "sk_", "ghp_", "gho_", "xox", "eyj", "eng_mcp_"]
        .iter()
        .any(|p| lower.starts_with(p))
        && w.len() >= 12
    {
        return true;
    }
    w.len() >= 32
        && !w.contains('/')
        && w.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '=' | '+'))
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
    let lines: Vec<&str> = text
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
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
        assert_eq!(
            first_line("\n\n  first \nsecond", 80).as_deref(),
            Some("first")
        );
        assert_eq!(last_lines("a\nb\n\nc\n", 2, 80).as_deref(), Some("b c"));
    }

    #[tokio::test]
    async fn read_bounded_line_is_cancel_safe_and_rejects_oversized_lines() {
        use tokio::io::{AsyncWriteExt, BufReader};
        let (mut tx, rx) = tokio::io::duplex(64);
        let mut reader = BufReader::with_capacity(16, rx);
        let mut buf = Vec::new();
        let big = "a".repeat(12_000);
        let expected = big.clone();
        let writer = tokio::spawn(async move {
            tx.write_all(&big.as_bytes()[..5000]).await.unwrap();
            tokio::time::sleep(Duration::from_millis(20)).await;
            tx.write_all(&big.as_bytes()[5000..]).await.unwrap();
            tx.write_all(b"\n").await.unwrap();
        });
        let mut woke = false;
        let line = loop {
            tokio::select! {
                res = read_bounded_line(&mut reader, &mut buf, 64 * 1024) => break res.unwrap().unwrap(),
                _ = tokio::time::sleep(Duration::from_millis(5)), if !woke => { woke = true; }
            }
        };
        writer.await.unwrap();
        assert!(woke, "select branch cancelled read mid-line");
        assert_eq!(line.len(), expected.len());
        assert_eq!(line, expected);

        // Oversized line returns an error instead of silently truncating.
        let mut small_reader = BufReader::new(&b"0123456789abcdef\n"[..]);
        let mut small_buf = Vec::new();
        assert!(
            read_bounded_line(&mut small_reader, &mut small_buf, 8)
                .await
                .is_err()
        );
    }
}
