use serde_json::{Value, json};
use std::io::Write;
use std::process::{Command, Stdio};
use tempfile::TempDir;
use thatthing_core::{VaultPaths, load_focus_config, save_focus_config};
use thatthing_daemon::build_app;
use thatthing_daemon::state::DaemonState;
use thatthing_protocol::{FocusDelivery, FocusMode};

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn focus_hook_and_cli_work_end_to_end_and_exclude_delegated_runs() {
    let tmp = TempDir::new().unwrap();
    let home = tmp.path().join("home");
    let vault = tmp.path().join("vault");
    let repo = tmp.path().join("thatthing");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(repo.join(".git")).unwrap();

    // 1. Initialize vault and local focus config via CLI (never touches real HOME or ~/ThatThing).
    let bin = std::path::Path::new(env!("CARGO_BIN_EXE_thing"));
    assert!(
        Command::new(bin)
            .env("HOME", &home)
            .env("THATTHING_KEYCHAIN_BACKEND", "none")
            .args(["--vault", vault.to_str().unwrap(), "init"])
            .status()
            .unwrap()
            .success()
    );

    assert!(
        Command::new(bin)
            .env("HOME", &home)
            .env("THATTHING_KEYCHAIN_BACKEND", "none")
            .args([
                "--vault",
                vault.to_str().unwrap(),
                "focus",
                "init",
                "--commitment",
                "Send 3 outreach emails",
                "--target",
                "3",
                "--restrict",
                "thatthing",
                "--exempt",
                "avail-*",
            ])
            .status()
            .unwrap()
            .success()
    );

    let paths = VaultPaths::from_root(&vault);
    let (mut cfg, existed) = load_focus_config(&paths).unwrap();
    assert!(existed);
    assert_eq!(cfg.mode, FocusMode::Shadow);
    // Switch to active with 0m elapsed threshold for fast E2E test execution (min 2 turns).
    cfg.mode = FocusMode::Active;
    cfg.delivery = FocusDelivery::Both;
    cfg.sustained_activity.min_human_turns = 2;
    cfg.sustained_activity.min_elapsed_minutes = 0;
    save_focus_config(&paths, &cfg).unwrap();

    // 2. When daemon is NOT running, focus-hook must fail open with `{}`.
    let out = run_hook_stdin(
        bin,
        &home,
        &vault,
        None,
        &[],
        &["focus-hook", "claude", "user-prompt-submit"],
        &json!({"session_id": "s0", "prompt_id": "p0", "cwd": repo, "prompt": "hi"}),
    );
    assert_eq!(out, json!({}));

    // 3. Spin up an isolated daemon on an ephemeral loopback port.
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let daemon_url = format!("http://{addr}");
    let state = DaemonState::new(vault.clone(), None);
    let app = build_app(state);
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    // 4. Delegated T3 task MUST be excluded and return `{}` even after multiple turns.
    for i in 1..=3 {
        let resp = run_hook_stdin(
            bin,
            &home,
            &vault,
            Some(&daemon_url),
            &[(
                "T3CODE_THREAD_ID",
                "thread:delegated-task:command%3Amcp%3A123",
            )],
            &["focus-hook", "antigravity", "pre-invocation"],
            &json!({
                "conversationId": "c-del",
                "rootConversationId": "c-del",
                "invocationNum": 0,
                "initialNumSteps": i,
                "cwd": repo,
                "lastUserInput": "<t3_code_instructions>rules</t3_code_instructions><user_request>review code</user_request>"
            }),
        );
        assert_eq!(resp, json!({}), "delegated turn {i} must never nudge");
    }

    // 5. Human Turn 1 in restricted repo stays silent (below 2-turn threshold).
    let turn1 = run_hook_stdin(
        bin,
        &home,
        &vault,
        Some(&daemon_url),
        &[("T3CODE_THREAD_ID", "3ac85c66-1973-4692-a2e0-e58c600fa1b2")],
        &["focus-hook", "claude", "user-prompt-submit"],
        &json!({"session_id": "s-human", "prompt_id": "p1", "cwd": repo, "prompt": "polish layout"}),
    );
    assert_eq!(turn1, json!({}));

    // 6. Human Turn 2 in restricted repo fires `both` (banner + model context).
    let turn2 = run_hook_stdin(
        bin,
        &home,
        &vault,
        Some(&daemon_url),
        &[("T3CODE_THREAD_ID", "3ac85c66-1973-4692-a2e0-e58c600fa1b2")],
        &["focus-hook", "claude", "user-prompt-submit"],
        &json!({"session_id": "s-human", "prompt_id": "p2", "cwd": repo, "prompt": "tweak colors"}),
    );
    assert!(
        turn2["systemMessage"]
            .as_str()
            .is_some_and(|s| s.contains("Send 3 outreach emails")),
        "expected banner in {turn2}"
    );
    assert!(
        turn2["hookSpecificOutput"]["additionalContext"]
            .as_str()
            .is_some_and(|s| s.contains("expires after this reply")),
        "expected single-turn model instruction in {turn2}"
    );

    // 7. Human Turn 3 in a new session hits the 1/day budget cap -> `{}`.
    let turn3 = run_hook_stdin(
        bin,
        &home,
        &vault,
        Some(&daemon_url),
        &[("T3CODE_THREAD_ID", "4bd96d77-1973-4692-a2e0-e58c600fa1b2")],
        &["focus-hook", "claude", "user-prompt-submit"],
        &json!({"session_id": "s-human-2", "prompt_id": "p3", "cwd": repo, "prompt": "more polish"}),
    );
    assert_eq!(turn3, json!({}));

    // 8. Mark commitment done via CLI and check status JSON.
    let done_out = Command::new(bin)
        .env("HOME", &home)
        .env("THATTHING_KEYCHAIN_BACKEND", "none")
        .env("THATTHING_DAEMON_URL", &daemon_url)
        .args([
            "--vault",
            vault.to_str().unwrap(),
            "focus",
            "done",
            "--delta",
            "3",
        ])
        .output()
        .unwrap();
    assert!(done_out.status.success());

    let status_out = Command::new(bin)
        .env("HOME", &home)
        .env("THATTHING_KEYCHAIN_BACKEND", "none")
        .env("THATTHING_DAEMON_URL", &daemon_url)
        .args([
            "--vault",
            vault.to_str().unwrap(),
            "focus",
            "status",
            "--json",
        ])
        .output()
        .unwrap();
    assert!(status_out.status.success());
    let status_json: Value = serde_json::from_slice(&status_out.stdout).unwrap();
    assert_eq!(status_json["commitments"][0]["state"], "completed");
    assert_eq!(status_json["commitments"][0]["count"], 3);
    assert_eq!(status_json["interventions_today"], 1);

    server.abort();
}

fn run_hook_stdin(
    bin: &std::path::Path,
    home: &std::path::Path,
    vault: &std::path::Path,
    daemon_url: Option<&str>,
    extra_env: &[(&str, &str)],
    subargs: &[&str],
    payload: &Value,
) -> Value {
    let mut cmd = std::process::Command::new(bin);
    cmd.env("HOME", home)
        .env("THATTHING_KEYCHAIN_BACKEND", "none")
        .env_remove("T3CODE_THREAD_ID")
        .env_remove("CLAUDE_CODE_CHILD_SESSION")
        .env_remove("CLAUDE_CODE_SESSION_ATTENDED")
        .env_remove("THATTHING_INTERNAL_RUN")
        .arg("--vault")
        .arg(vault)
        .args(subargs)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if let Some(url) = daemon_url {
        cmd.env("THATTHING_DAEMON_URL", url);
    } else {
        cmd.env_remove("THATTHING_DAEMON_URL");
    }
    for (k, v) in extra_env {
        cmd.env(k, v);
    }
    let mut child = cmd.spawn().unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(payload.to_string().as_bytes())
        .unwrap();
    let output = child.wait_with_output().unwrap();
    assert!(
        output.status.success(),
        "hook exited non-zero: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).unwrap_or_else(|e| {
        panic!(
            "hook output not JSON ({e}): {}",
            String::from_utf8_lossy(&output.stdout)
        )
    })
}
