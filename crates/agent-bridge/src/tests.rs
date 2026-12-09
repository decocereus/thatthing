//! Bridge tests against mock harness CLIs, a mock ACP agent and a mock T3 Code MCP server.
//! Harness lookup is pinned to temp dirs, so host-installed CLIs never matter.
//!
//! Timeouts are generous on paths expected to succeed: macOS scans a freshly written script on
//! its first exec, which takes seconds when many tests start scripts at once.

use super::*;
use crate::handoff::tests::capture;
use axum::{Json, Router, extract::State, http::HeaderMap, response::IntoResponse, routing::post};
use engram_protocol::HarnessAuthState as Auth;
use serde_json::{Value, json};
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use tempfile::TempDir;

/// Write an executable script. `cp` writes the final file in its own process: a write handle
/// held here could leak into a child another test thread is forking, and exec would then fail
/// with ETXTBSY.
fn write_script(dir: &Path, name: &str, body: &str) -> PathBuf {
    let path = dir.join(name);
    let source = dir.join(format!(".{name}.src"));
    std::fs::write(&source, body).unwrap();
    let _ = std::fs::remove_file(&path);
    let ok = std::process::Command::new("/bin/cp")
        .arg(&source)
        .arg(&path)
        .status()
        .unwrap()
        .success();
    assert!(ok, "copy {name}");
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    path
}

fn bridge_for(bin: &Path, vault: &Path, config: AgentBridgeConfig) -> AgentBridge {
    let mut opts = BridgeOptions::new(config, vault);
    opts.search_dirs = Some(vec![bin.to_path_buf()]);
    AgentBridge::new(opts)
}

fn fast_config() -> AgentBridgeConfig {
    AgentBridgeConfig {
        probe_timeout_secs: 15,
        ask_timeout_secs: 30,
        ..Default::default()
    }
}

fn status_of<'a>(all: &'a [HarnessStatus], id: &str) -> &'a HarnessStatus {
    all.iter().find(|h| h.id == id).unwrap()
}

/// A `claude` that is signed in while `<state>/logged_in` exists and answers `-p` with
/// stream-json, saving the prompt it read on stdin.
fn mock_claude(bin: &Path, state: &Path) {
    let s = state.display();
    write_script(
        bin,
        "claude",
        &format!(
            r#"#!/bin/sh
case "$1" in
  --version) echo "2.1.0 (Claude Code)" ;;
  auth)
    if [ -f "{s}/logged_in" ]; then echo '{{"loggedIn": true, "authMethod": "claude.ai", "email": "me@example.com"}}'
    else echo '{{"loggedIn": false}}'; exit 1; fi ;;
  -p)
    printf '%s\n' "$*" > "{s}/args.txt"
    cat > "{s}/prompt.txt"
    if [ ! -f "{s}/logged_in" ]; then
      echo '{{"type":"assistant","error":"authentication_failed","message":{{"content":[{{"type":"text","text":"Invalid API key"}}]}}}}'
      echo '{{"type":"result","subtype":"success","is_error":true,"result":"Invalid API key · Please run /login"}}'
      exit 1
    fi
    echo '{{"type":"system","subtype":"init"}}'
    echo 'not json noise'
    echo '{{"type":"assistant","message":{{"content":[{{"type":"text","text":"Hooks open "}}]}}}}'
    echo '{{"type":"assistant","message":{{"content":[{{"type":"text","text":"on motion."}}]}}}}'
    echo '{{"type":"result","subtype":"success","is_error":false,"result":"Hooks open on motion."}}' ;;
esac
"#
        ),
    );
}

fn mock_codex(bin: &Path, state: &Path) {
    let s = state.display();
    write_script(
        bin,
        "codex",
        &format!(
            r#"#!/bin/sh
case "$1" in
  --version) echo "codex-cli 0.50.0" ;;
  login)
    if [ -f "{s}/codex_in" ]; then echo "Logged in using ChatGPT" >&2; else echo "Not logged in" >&2; exit 1; fi ;;
  exec)
    cat > "{s}/codex_prompt.txt"
    echo '{{"type":"thread.started","thread_id":"t"}}'
    if [ ! -f "{s}/codex_in" ]; then
      echo '{{"type":"turn.failed","error":{{"message":"Not logged in. Run codex login"}}}}'
      exit 1
    fi
    echo '{{"type":"item.completed","item":{{"id":"r","type":"reasoning","text":"thinking"}}}}'
    echo '{{"type":"item.completed","item":{{"id":"m","type":"agent_message","text":"Short name"}}}}'
    echo '{{"type":"turn.completed"}}' ;;
esac
"#
        ),
    );
}

fn python3() -> Option<PathBuf> {
    let current = std::env::var("PATH").unwrap_or_default();
    let dirs: Vec<PathBuf> = std::env::split_paths(&current).collect();
    path::find_binary_in_dirs("python3", &dirs)
}

const ACP_AGENT: &str = r#"
import json, os, sys, time
args = sys.argv[1:]
def opt(name):
    return args[args.index(name) + 1] if name in args else None
log_path = opt("--log")
log = {}
def save():
    if log_path:
        with open(log_path, "w") as f:
            json.dump(log, f)
def send(o):
    sys.stdout.write(json.dumps(o) + "\n")
    sys.stdout.flush()
def read():
    line = sys.stdin.readline()
    if not line:
        sys.exit(0)
    return json.loads(line)
print("acp mock starting", file=sys.stderr)
while True:
    msg = read()
    m, i = msg.get("method"), msg.get("id")
    if m == "initialize":
        log["client"] = msg["params"]["clientInfo"]
        methods = [{"id": "login", "name": "Log in"}] if "--auth-methods" in args else []
        send({"jsonrpc": "2.0", "id": i, "result": {"protocolVersion": 1,
              "agentCapabilities": {"mcpCapabilities": {"http": True}},
              "agentInfo": {"name": "mock", "version": "9.9.9"}, "authMethods": methods}})
    elif m == "session/new":
        log["session_new"] = msg["params"]
        save()
        if "--auth-error" in args:
            send({"jsonrpc": "2.0", "id": i, "error": {"code": -32000, "message": "Authentication required"}})
        else:
            send({"jsonrpc": "2.0", "id": i, "result": {"sessionId": "sess-1"}})
    elif m == "session/prompt":
        log["prompt"] = msg["params"]["prompt"][0]["text"]
        def update(kind, text):
            send({"jsonrpc": "2.0", "method": "session/update", "params": {"sessionId": "sess-1",
                  "update": {"sessionUpdate": kind, "content": {"type": "text", "text": text}}}})
        update("agent_thought_chunk", "secret thoughts")
        send({"jsonrpc": "2.0", "id": "perm-1", "method": "session/request_permission", "params": {
              "sessionId": "sess-1", "toolCall": {"toolCallId": "c1", "kind": "edit", "title": "Write file"},
              "options": [{"optionId": "yes", "name": "Allow", "kind": "allow_once"},
                          {"optionId": "no", "name": "Reject", "kind": "reject_once"}]}})
        log["permission"] = read()
        send({"jsonrpc": "2.0", "id": "fs-1", "method": "fs/write_text_file", "params": {"path": "/tmp/x", "content": "x"}})
        log["fs"] = read()
        save()
        hang = opt("--hang")
        if hang:
            with open(hang + ".tmp", "w") as f:
                f.write(str(os.getpid()))
            os.rename(hang + ".tmp", hang)
        update("agent_message_chunk", "Hello ")
        if hang:
            time.sleep(60)
        update("agent_message_chunk", "world")
        send({"jsonrpc": "2.0", "id": i, "result": {"stopReason": "end_turn"}})
"#;

/// An `opencode` whose `acp` subcommand is the Python mock agent with `flags`.
fn mock_opencode(bin: &Path, state: &Path, python: &Path, flags: &str) {
    let agent = state.join("acp_agent.py");
    std::fs::write(&agent, ACP_AGENT).unwrap();
    write_script(
        bin,
        "opencode",
        &format!(
            "#!/bin/sh\ncase \"$1\" in\n  --version) echo 1.0.0 ;;\n  acp) exec \"{}\" \"{}\" {flags} ;;\nesac\n",
            python.display(),
            agent.display()
        ),
    );
}

async fn collect(mut rx: mpsc::Receiver<AskEvent>) -> Vec<AskEvent> {
    let mut out = Vec::new();
    while let Some(ev) = rx.recv().await {
        out.push(ev);
    }
    out
}

fn deltas(events: &[AskEvent]) -> String {
    events
        .iter()
        .filter_map(|e| match e {
            AskEvent::Delta { text } => Some(text.as_str()),
            _ => None,
        })
        .collect()
}

#[tokio::test]
async fn probes_mock_clis_and_recheck_sees_sign_in_changes() {
    let bin = TempDir::new().unwrap();
    let state = TempDir::new().unwrap();
    mock_claude(bin.path(), state.path());
    mock_codex(bin.path(), state.path());
    let bridge = bridge_for(bin.path(), state.path(), fast_config());

    let all = bridge.status().await;
    assert_eq!(all.len(), HARNESSES.len());
    let claude = status_of(&all, "claude");
    assert!(claude.installed);
    assert_eq!(
        claude.binary_path.as_deref(),
        Some(bin.path().join("claude").to_str().unwrap())
    );
    assert_eq!(claude.version.as_deref(), Some("2.1.0 (Claude Code)"));
    assert_eq!(claude.auth_state, Auth::Unauthenticated);
    assert_eq!(claude.login_command.as_deref(), Some("claude auth login"));
    assert_eq!(status_of(&all, "codex").auth_state, Auth::Unauthenticated);
    assert_eq!(
        status_of(&all, "codex").version.as_deref(),
        Some("codex-cli 0.50.0")
    );
    let missing = status_of(&all, "opencode");
    assert!(!missing.installed && missing.binary_path.is_none());
    let t3 = status_of(&all, T3_CODE_ID);
    assert!(!t3.installed && !t3.supports_ask && t3.supports_handoff);

    // Signing in is invisible to the cache until a recheck.
    std::fs::write(state.path().join("logged_in"), "").unwrap();
    std::fs::write(state.path().join("codex_in"), "").unwrap();
    assert_eq!(
        status_of(&bridge.status().await, "claude").auth_state,
        Auth::Unauthenticated
    );
    let rechecked = bridge.recheck().await;
    let claude = status_of(&rechecked, "claude");
    assert_eq!(claude.auth_state, Auth::Authenticated);
    assert_eq!(
        claude.auth_detail.as_deref(),
        Some("signed in (claude.ai)"),
        "no email in details"
    );
    assert_eq!(
        status_of(&rechecked, "codex").auth_state,
        Auth::Authenticated
    );
    assert_eq!(
        status_of(&rechecked, "codex").auth_detail.as_deref(),
        Some("Logged in using ChatGPT")
    );

    // Uninstalling shows up on recheck too.
    std::fs::remove_file(bin.path().join("codex")).unwrap();
    assert!(!status_of(&bridge.recheck().await, "codex").installed);
}

#[tokio::test]
async fn hanging_auth_checks_and_acp_agents_time_out_as_unknown() {
    let bin = TempDir::new().unwrap();
    write_script(bin.path(), "claude", "#!/bin/sh\nexec sleep 30\n");
    // An ACP agent that never answers `initialize`.
    write_script(bin.path(), "codex-acp", "#!/bin/sh\nexec sleep 30\n");
    let bridge = bridge_for(
        bin.path(),
        bin.path(),
        AgentBridgeConfig {
            probe_timeout_secs: 2,
            ..Default::default()
        },
    );
    let started = std::time::Instant::now();
    let all = bridge.status().await;
    assert!(
        started.elapsed() < Duration::from_secs(10),
        "probes run in parallel, each bounded"
    );
    let claude = status_of(&all, "claude");
    assert!(claude.installed);
    assert_eq!(claude.auth_state, Auth::Unknown);
    assert_eq!(claude.version, None);
    assert!(
        claude
            .auth_detail
            .as_deref()
            .unwrap()
            .contains("timed out after 2s"),
        "{claude:?}"
    );
    let acp = status_of(&all, "codex-acp");
    assert!(acp.installed);
    assert_eq!(acp.auth_state, Auth::Unknown);
    assert!(
        acp.auth_detail.as_deref().unwrap().contains("timed out"),
        "{acp:?}"
    );
}

#[tokio::test]
async fn harness_selection_rules() {
    let bin = TempDir::new().unwrap();
    let state = TempDir::new().unwrap();
    mock_claude(bin.path(), state.path());
    mock_codex(bin.path(), state.path());
    std::fs::write(state.path().join("codex_in"), "").unwrap();
    let bridge = bridge_for(bin.path(), state.path(), fast_config());

    // Signed-in codex beats signed-out claude.
    assert_eq!(bridge.select_ask_harness(None).await.unwrap().id, "codex");
    // The configured default wins when installed.
    bridge.set_config(AgentBridgeConfig {
        default_harness: Some("claude".into()),
        ..fast_config()
    });
    assert_eq!(bridge.select_ask_harness(None).await.unwrap().id, "claude");
    assert_eq!(
        bridge.select_ask_harness(Some("codex")).await.unwrap().id,
        "codex"
    );
    assert!(matches!(
        bridge.select_ask_harness(Some("nope")).await,
        Err(BridgeError::UnknownHarness(_))
    ));
    assert!(matches!(
        bridge.select_ask_harness(Some("opencode")).await,
        Err(BridgeError::NotInstalled(_))
    ));
    assert!(matches!(
        bridge.select_ask_harness(Some(T3_CODE_ID)).await,
        Err(BridgeError::Unsupported { .. })
    ));

    let empty = TempDir::new().unwrap();
    let none = bridge_for(empty.path(), empty.path(), fast_config());
    assert!(matches!(
        none.select_ask_harness(None).await,
        Err(BridgeError::NoHarness(_))
    ));
}

#[tokio::test]
async fn claude_driver_streams_and_reports_auth_errors() {
    let bin = TempDir::new().unwrap();
    let state = TempDir::new().unwrap();
    mock_claude(bin.path(), state.path());
    let bridge = bridge_for(bin.path(), state.path(), fast_config());

    // Signed out: an auth error with the login command, never a partial answer.
    let h = bridge.select_ask_harness(Some("claude")).await.unwrap();
    let (tx, rx) = mpsc::channel(16);
    bridge
        .stream_prompt(&h, "Question: hooks?".into(), tx)
        .await;
    let events = collect(rx).await;
    match events.last().unwrap() {
        AskEvent::Error {
            auth_required,
            login_command,
            message,
        } => {
            assert!(auth_required, "{message}");
            assert_eq!(login_command.as_deref(), Some("claude auth login"));
            assert!(message.contains("Please run /login"));
        }
        other => panic!("expected error, got {other:?}"),
    }
    assert!(deltas(&events).is_empty());

    std::fs::write(state.path().join("logged_in"), "").unwrap();
    let (tx, rx) = mpsc::channel(16);
    bridge
        .stream_prompt(&h, "Question: hooks? it's $(touch pwned)".into(), tx)
        .await;
    let events = collect(rx).await;
    assert_eq!(deltas(&events), "Hooks open \n\non motion.");
    assert!(
        matches!(events.last().unwrap(), AskEvent::Done { harness, .. } if harness == "claude")
    );
    let prompt = std::fs::read_to_string(state.path().join("prompt.txt")).unwrap();
    assert_eq!(
        prompt, "Question: hooks? it's $(touch pwned)",
        "prompt goes through stdin untouched"
    );
    let args = std::fs::read_to_string(state.path().join("args.txt")).unwrap();
    assert!(args.contains("--permission-mode dontAsk"), "{args}");
    assert!(args.contains("--tools "), "{args}");
    assert!(args.contains("--strict-mcp-config"), "{args}");
    assert!(args.contains("--disallowedTools mcp__engram__brain_capture,mcp__engram__brain_update,mcp__engram__brain_delete,mcp__engram__brain_link,mcp__engram__brain_unlink,mcp__engram__brain_space_create,mcp__engram__brain_space_delete,mcp__engram__brain_profile_update,mcp__engram__brain_video_transcript,mcp__engram__brain_video_frames,Bash,Edit,Write,NotebookEdit"), "{args}");
    assert!(
        !args.contains("--mcp-config"),
        "without an MCP endpoint no --mcp-config is passed: {args}"
    );
    assert!(!state.path().join("pwned").exists());

    // With an MCP endpoint configured, Claude receives an Ask-only --mcp-config file and
    // read-only --allowedTools; the bearer token stays out of argv and the temp file is removed.
    let mut opts = BridgeOptions::new(fast_config(), state.path());
    opts.search_dirs = Some(vec![bin.path().to_path_buf()]);
    opts.mcp = Some(McpEndpoint {
        url: "http://127.0.0.1:47821/mcp".into(),
        bearer: Some("secret-tok".into()),
    });
    let mcp_bridge = AgentBridge::new(opts);
    let h = mcp_bridge.select_ask_harness(Some("claude")).await.unwrap();
    let (tx, rx) = mpsc::channel(16);
    mcp_bridge
        .stream_prompt(&h, "Question: hooks?".into(), tx)
        .await;
    let _ = collect(rx).await;
    let args = std::fs::read_to_string(state.path().join("args.txt")).unwrap();
    assert!(args.contains("--strict-mcp-config"), "{args}");
    assert!(args.contains("--mcp-config "), "{args}");
    assert!(
        args.contains("--allowedTools mcp__engram__brain_search"),
        "{args}"
    );
    assert!(
        !args.contains("secret-tok"),
        "bearer token must never appear in argv: {args}"
    );
    let cfg_path = args
        .split_whitespace()
        .skip_while(|a| *a != "--mcp-config")
        .nth(1)
        .expect("mcp config path");
    assert!(
        !std::path::Path::new(cfg_path).exists(),
        "temp MCP config cleaned up: {cfg_path}"
    );
}

#[tokio::test]
async fn codex_driver_streams_and_generates_short_text() {
    let bin = TempDir::new().unwrap();
    let state = TempDir::new().unwrap();
    mock_codex(bin.path(), state.path());
    let bridge = bridge_for(bin.path(), state.path(), fast_config());

    let err = bridge
        .generate_short_text("Name this group", Some("codex"))
        .await
        .unwrap_err();
    assert!(err.to_string().contains("Not logged in"), "{err}");

    std::fs::write(state.path().join("codex_in"), "").unwrap();
    let text = bridge
        .generate_short_text("Name this group", Some("codex"))
        .await
        .unwrap();
    assert_eq!(text, "Short name");
    assert_eq!(
        std::fs::read_to_string(state.path().join("codex_prompt.txt")).unwrap(),
        "Name this group"
    );

    let h = bridge.select_ask_harness(Some("codex")).await.unwrap();
    std::fs::remove_file(state.path().join("codex_in")).unwrap();
    let (tx, rx) = mpsc::channel(16);
    bridge.stream_prompt(&h, "q".into(), tx).await;
    match collect(rx).await.last().unwrap() {
        AskEvent::Error {
            auth_required,
            login_command,
            ..
        } => {
            assert!(auth_required);
            assert_eq!(login_command.as_deref(), Some("codex login"));
        }
        other => panic!("expected error, got {other:?}"),
    }
}

#[tokio::test]
async fn acp_agent_full_session_streams_chunks() {
    let Some(python) = python3() else {
        eprintln!("python3 not found; skipping ACP mock test");
        return;
    };
    let bin = TempDir::new().unwrap();
    let state = TempDir::new().unwrap();
    let log = state.path().join("log.json");
    mock_opencode(
        bin.path(),
        state.path(),
        &python,
        &format!("--log \"{}\"", log.display()),
    );
    let mut opts = BridgeOptions::new(fast_config(), state.path());
    opts.search_dirs = Some(vec![bin.path().to_path_buf()]);
    opts.mcp = Some(McpEndpoint {
        url: "http://127.0.0.1:47999/mcp".into(),
        bearer: Some("tok".into()),
    });
    let bridge = AgentBridge::new(opts);

    let opencode = status_of(&bridge.status().await, "opencode").clone();
    assert!(opencode.installed);
    assert_eq!(opencode.protocol, HarnessProtocol::Acp);
    assert_eq!(
        opencode.auth_state,
        Auth::Authenticated,
        "no auth methods advertised"
    );
    assert_eq!(opencode.version.as_deref(), Some("1.0.0"));

    let (tx, rx) = mpsc::channel(16);
    bridge
        .stream_prompt(&opencode, "What did I save about hooks?".into(), tx)
        .await;
    let events = collect(rx).await;
    assert_eq!(
        deltas(&events),
        "Hello world",
        "thought chunks are not part of the answer"
    );
    match events.last().unwrap() {
        AskEvent::Done { full_text, harness } => {
            assert_eq!(full_text, "Hello world");
            assert_eq!(harness, "opencode");
        }
        other => panic!("expected done, got {other:?}"),
    }
    let log: Value = serde_json::from_str(&std::fs::read_to_string(&log).unwrap()).unwrap();
    assert_eq!(log["client"]["name"], "engram");
    assert_eq!(log["prompt"], "What did I save about hooks?");
    assert_eq!(log["session_new"]["cwd"], state.path().to_str().unwrap());
    assert_eq!(
        log["session_new"]["mcpServers"][0]["url"],
        "http://127.0.0.1:47999/mcp"
    );
    assert_eq!(
        log["session_new"]["mcpServers"][0]["headers"][0]["value"],
        "Bearer tok"
    );
    assert_eq!(
        log["permission"]["result"]["outcome"]["optionId"], "no",
        "edits are rejected"
    );
    assert_eq!(log["fs"]["error"]["code"], -32601, "no file access");
}

#[tokio::test]
async fn acp_auth_methods_and_auth_errors() {
    let Some(python) = python3() else {
        return;
    };
    let bin = TempDir::new().unwrap();
    let state = TempDir::new().unwrap();
    mock_opencode(
        bin.path(),
        state.path(),
        &python,
        "--auth-methods --auth-error",
    );
    let bridge = bridge_for(bin.path(), state.path(), fast_config());
    let opencode = status_of(&bridge.status().await, "opencode").clone();
    assert_eq!(opencode.auth_state, Auth::Unknown);
    assert!(opencode.auth_detail.as_deref().unwrap().contains("Log in"));

    let (tx, rx) = mpsc::channel(16);
    bridge.stream_prompt(&opencode, "q".into(), tx).await;
    match collect(rx).await.last().unwrap() {
        AskEvent::Error {
            auth_required,
            login_command,
            ..
        } => {
            assert!(auth_required);
            assert_eq!(login_command.as_deref(), Some("opencode auth login"));
        }
        other => panic!("expected auth error, got {other:?}"),
    }
}

fn process_gone(pid: &str) -> bool {
    let out = std::process::Command::new("/bin/ps")
        .args(["-o", "stat=", "-p", pid])
        .output()
        .unwrap();
    let stat = String::from_utf8_lossy(&out.stdout);
    stat.trim().is_empty() || stat.trim().starts_with('Z')
}

#[tokio::test]
async fn dropping_the_receiver_kills_the_acp_agent() {
    let Some(python) = python3() else {
        return;
    };
    let bin = TempDir::new().unwrap();
    let state = TempDir::new().unwrap();
    let pid_file = state.path().join("agent.pid");
    mock_opencode(
        bin.path(),
        state.path(),
        &python,
        &format!("--hang \"{}\"", pid_file.display()),
    );
    let bridge = Arc::new(bridge_for(bin.path(), state.path(), fast_config()));
    let h = bridge.select_ask_harness(Some("opencode")).await.unwrap();

    let (tx, mut rx) = mpsc::channel(16);
    let runner = {
        let bridge = bridge.clone();
        tokio::spawn(async move { bridge.stream_prompt(&h, "q".into(), tx).await })
    };
    let first = tokio::time::timeout(Duration::from_secs(10), rx.recv())
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(first, AskEvent::Delta { ref text } if text == "Hello "));
    let pid = std::fs::read_to_string(&pid_file).unwrap();
    assert!(!process_gone(&pid), "agent is running mid-answer");

    drop(rx);
    tokio::time::timeout(Duration::from_secs(5), runner)
        .await
        .expect("ask stops once the client leaves")
        .unwrap();
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while !process_gone(&pid) {
        assert!(
            std::time::Instant::now() < deadline,
            "agent {pid} still running"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

#[tokio::test]
async fn ask_times_out_and_kills_a_silent_cli() {
    let bin = TempDir::new().unwrap();
    write_script(
        bin.path(),
        "claude",
        "#!/bin/sh\nif [ \"$1\" = -p ]; then exec sleep 30; fi\necho '{\"loggedIn\": true}'\n",
    );
    let bridge = bridge_for(
        bin.path(),
        bin.path(),
        AgentBridgeConfig {
            ask_timeout_secs: 1,
            ..fast_config()
        },
    );
    let h = bridge.select_ask_harness(Some("claude")).await.unwrap();
    let (tx, rx) = mpsc::channel(16);
    let started = std::time::Instant::now();
    bridge.stream_prompt(&h, "q".into(), tx).await;
    assert!(started.elapsed() < Duration::from_secs(5));
    match collect(rx).await.last().unwrap() {
        AskEvent::Error {
            message,
            auth_required,
            ..
        } => {
            assert!(message.contains("within 1s"), "{message}");
            assert!(!auth_required);
        }
        other => panic!("expected timeout error, got {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// T3 Code MCP mock
// ---------------------------------------------------------------------------

/// `(Mcp-Session-Id header, tools/call params)` per call.
type T3Calls = Arc<std::sync::Mutex<Vec<(Option<String>, Value)>>>;

#[derive(Clone, Default)]
struct T3Mock {
    calls: T3Calls,
}

async fn t3_mcp(
    State(mock): State<T3Mock>,
    headers: HeaderMap,
    Json(req): Json<Value>,
) -> axum::response::Response {
    let session = headers
        .get("mcp-session-id")
        .and_then(|v| v.to_str().ok())
        .map(str::to_string);
    let id = req.get("id").cloned();
    let result = match req["method"].as_str().unwrap_or("") {
        "initialize" => {
            json!({"protocolVersion": "2024-11-05", "serverInfo": {"name": "t3", "version": "0.9.0"}, "capabilities": {"tools": {}}})
        }
        "notifications/initialized" => return axum::http::StatusCode::ACCEPTED.into_response(),
        "tools/list" => json!({"tools": [
            {"name": "t3_thread_read", "inputSchema": {"type": "object", "properties": {}}},
            {"name": "t3_thread_create", "inputSchema": {"type": "object", "properties": {"title": {}, "prompt": {}, "projectId": {}}}}
        ]}),
        "tools/call" => {
            mock.calls
                .lock()
                .unwrap()
                .push((session, req["params"].clone()));
            json!({"content": [{"type": "text", "text": "{\"threadId\":\"thr_1\",\"threadUrl\":\"t3code://thread/thr_1\"}"}]})
        }
        _ => {
            return Json(
                json!({"jsonrpc": "2.0", "id": id, "error": {"code": -32601, "message": "nope"}}),
            )
            .into_response();
        }
    };
    (
        [("mcp-session-id", "sess-42")],
        Json(json!({"jsonrpc": "2.0", "id": id, "result": result})),
    )
        .into_response()
}

async fn spawn_t3_mock() -> (String, T3Mock) {
    let mock = T3Mock::default();
    let app = Router::new()
        .route("/mcp", post(t3_mcp))
        .route(
            "/redirect",
            post(|| async { axum::response::Redirect::temporary("/mcp") }),
        )
        .with_state(mock.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (base, mock)
}

#[tokio::test]
async fn t3_handoff_creates_a_thread_over_mcp() {
    let (base, mock) = spawn_t3_mock().await;
    let empty = TempDir::new().unwrap();
    let config = AgentBridgeConfig {
        t3_code_mcp_url: Some(format!("{base}/mcp")),
        ..fast_config()
    };
    let bridge = bridge_for(empty.path(), empty.path(), config);

    let t3 = status_of(&bridge.status().await, T3_CODE_ID).clone();
    assert!(t3.installed);
    assert_eq!(t3.auth_state, Auth::Authenticated);
    assert_eq!(t3.version.as_deref(), Some("0.9.0"));

    let req = HandoffRequest {
        capture_ids: vec!["01A".into()],
        instruction: "Prototype this idea".into(),
        harness: None,
        project_id: Some("proj-7".into()),
    };
    let resp = bridge
        .handoff(&req, &[capture("01A", "Agent memory", "body text")])
        .await
        .unwrap();
    assert_eq!(resp.harness, T3_CODE_ID);
    assert!(resp.launched);
    assert_eq!(resp.thread_id.as_deref(), Some("thr_1"));
    assert_eq!(resp.thread_url.as_deref(), Some("t3code://thread/thr_1"));
    assert!(resp.launch_command.is_none());

    let calls = mock.calls.lock().unwrap().clone();
    assert_eq!(calls.len(), 1);
    let (session, params) = &calls[0];
    assert_eq!(
        session.as_deref(),
        Some("sess-42"),
        "session id from initialize is sent back"
    );
    assert_eq!(params["name"], "t3_thread_create");
    assert_eq!(params["arguments"]["title"], "Prototype this idea");
    assert_eq!(params["arguments"]["projectId"], "proj-7");
    let prompt = params["arguments"]["prompt"].as_str().unwrap();
    assert!(prompt.contains("- id: 01A") && prompt.contains("body text"));
}

#[tokio::test]
async fn t3_redirects_bad_urls_and_unreachable_endpoints_are_refused() {
    let (base, _mock) = spawn_t3_mock().await;
    let empty = TempDir::new().unwrap();
    let req = HandoffRequest {
        capture_ids: vec!["01A".into()],
        instruction: "go".into(),
        harness: Some(T3_CODE_ID.into()),
        project_id: None,
    };
    let items = [capture("01A", "A", "b")];

    let redirecting = bridge_for(
        empty.path(),
        empty.path(),
        AgentBridgeConfig {
            t3_code_mcp_url: Some(format!("{base}/redirect")),
            ..fast_config()
        },
    );
    let err = redirecting.handoff(&req, &items).await.unwrap_err();
    assert!(err.to_string().contains("redirect"), "{err}");

    for bad in ["file:///tmp/mcp", "http://user:secret@127.0.0.1/mcp"] {
        let b = bridge_for(
            empty.path(),
            empty.path(),
            AgentBridgeConfig {
                t3_code_mcp_url: Some(bad.into()),
                ..fast_config()
            },
        );
        let err = b.handoff(&req, &items).await.unwrap_err();
        assert!(matches!(err, BridgeError::InvalidUrl(_)), "{bad}: {err}");
        assert!(!err.to_string().contains("secret"));
        let t3 = status_of(&b.status().await, T3_CODE_ID).clone();
        assert!(t3.installed && t3.auth_state == Auth::Unknown);
    }

    let closed = {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        l.local_addr().unwrap().port()
    };
    let down = bridge_for(
        empty.path(),
        empty.path(),
        AgentBridgeConfig {
            t3_code_mcp_url: Some(format!("http://127.0.0.1:{closed}/mcp")),
            ..fast_config()
        },
    );
    let t3 = status_of(&down.status().await, T3_CODE_ID).clone();
    assert!(t3.installed);
    assert_eq!(t3.auth_state, Auth::Unknown);
    assert!(
        t3.auth_detail.as_deref().unwrap().contains("unreachable"),
        "{t3:?}"
    );

    let unconfigured = bridge_for(empty.path(), empty.path(), fast_config());
    assert!(matches!(
        unconfigured.handoff(&req, &items).await,
        Err(BridgeError::T3NotConfigured)
    ));
}

#[tokio::test]
async fn cli_handoff_returns_a_quoted_launch_command() {
    let bin = TempDir::new().unwrap();
    let state = TempDir::new().unwrap();
    mock_claude(bin.path(), state.path());
    let bridge = bridge_for(bin.path(), state.path(), fast_config());
    let req = HandoffRequest {
        capture_ids: vec!["01A".into()],
        instruction: "Don't break it".into(),
        harness: None,
        project_id: None,
    };
    let resp = bridge
        .handoff(&req, &[capture("01A", "A", "b")])
        .await
        .unwrap();
    assert_eq!(resp.harness, "claude");
    assert!(!resp.launched);
    let cmd = resp.launch_command.unwrap();
    let expected_bin = crate::handoff::shell_quote(bin.path().join("claude").to_str().unwrap());
    assert!(cmd.starts_with(&format!("{expected_bin} '# Task")), "{cmd}");
    assert!(cmd.contains(r"Don'\''t break it"));

    let req = HandoffRequest {
        harness: Some("codex".into()),
        ..req
    };
    assert!(matches!(
        bridge.handoff(&req, &[]).await,
        Err(BridgeError::NotInstalled(_))
    ));
}
