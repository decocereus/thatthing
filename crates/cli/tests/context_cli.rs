//! `thing context --hook session-start` against a real daemon, and silence when there is none.

use serde_json::{Value, json};
use std::io::Write;
use std::net::TcpListener;
use std::path::Path;
use std::process::{Child, Command, Output, Stdio};
use std::time::{Duration, Instant};
use tempfile::TempDir;

struct DaemonGuard(Child);

impl Drop for DaemonGuard {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn free_port() -> u16 {
    TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

fn thing(home: &Path) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_thing"));
    cmd.env("HOME", home)
        .env("THATTHING_KEYCHAIN_BACKEND", "none")
        .env_remove("THING_CONTEXT_TOKEN")
        .env_remove("THING_CONTEXT_DEBUG")
        .env_remove("THATTHING_DAEMON_URL")
        .env_remove("GEMINI_API_KEY")
        .env_remove("TYPESAFE_API_KEY");
    cmd
}

fn run_context(home: &Path, vault: &Path, stdin: &str, env: &[(&str, &str)]) -> Output {
    let mut child = thing(home)
        .args([
            "--vault",
            vault.to_str().unwrap(),
            "context",
            "--hook",
            "session-start",
        ])
        .envs(env.iter().copied())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(stdin.as_bytes())
        .unwrap();
    child.wait_with_output().unwrap()
}

async fn start_daemon(home: &Path, vault: &Path) -> (DaemonGuard, String) {
    let bind = format!("127.0.0.1:{}", free_port());
    let base = format!("http://{bind}");
    let child = thing(home)
        .args([
            "--vault",
            vault.to_str().unwrap(),
            "daemon",
            "--bind",
            &bind,
        ])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let guard = DaemonGuard(child);
    let http = reqwest::Client::new();
    for _ in 0..100 {
        if http
            .get(format!("{base}/api/health"))
            .send()
            .await
            .is_ok_and(|r| r.status().is_success())
        {
            return (guard, base);
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    panic!("daemon did not start on {base}");
}

#[tokio::test]
async fn session_start_hook_prints_profile_and_project_saves() {
    let tmp = TempDir::new().unwrap();
    let home = tmp.path().join("home");
    let vault = tmp.path().join("vault");
    std::fs::create_dir_all(&home).unwrap();
    let init = thing(&home)
        .args(["--vault", vault.to_str().unwrap(), "init"])
        .output()
        .unwrap();
    assert!(init.status.success());
    let (_daemon, base) = start_daemon(&home, &vault).await;
    let http = reqwest::Client::new();

    let profile = http
        .put(format!("{base}/api/profile"))
        .json(&json!({"content": "# About Me\n- Builds Tidepool, a tide chart app\n"}))
        .send()
        .await
        .unwrap();
    assert!(
        profile.status().is_success(),
        "{}",
        profile.text().await.unwrap()
    );
    let saved: Value = http
        .post(format!("{base}/api/capture"))
        .json(&json!({
            "content": "Tidepool onboarding sketches",
            "title": "Tidepool onboarding sketches",
            "intent": "layout ideas for the first run",
            "skip_enrich": true
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let id = saved["frontmatter"]["id"].as_str().unwrap().to_string();

    let repo = tmp.path().join("Tidepool");
    std::fs::create_dir_all(repo.join(".git")).unwrap();
    std::fs::create_dir_all(repo.join("src")).unwrap();
    let event = json!({"cwd": repo.join("src"), "session_id": "abc", "source": "startup"});
    let paths = thatthing_core::VaultPaths::from_root(&vault);
    let token = thatthing_core::create_remote_client(&paths, "bench").unwrap();
    let auth = [("THING_CONTEXT_TOKEN", token.as_str())];
    let policy = thatthing_mcp::policy::policy_path(&paths);
    let event = event.to_string();
    let silent = |input: &str, env: &[(&str, &str)]| {
        let out = run_context(&home, &vault, input, env);
        assert!(out.status.success() && out.stdout.is_empty() && out.stderr.is_empty());
    };
    // Neither a missing rule nor a permissive default grants agent startup reads.
    silent(&event, &auth);
    std::fs::write(&policy, "[default]\nread = true").unwrap();
    silent(&event, &auth);
    std::fs::write(&policy, "[profiles.bench]\nread = true").unwrap();
    silent(&event, &[]);
    silent(&event, &[("THING_CONTEXT_TOKEN", "invalid")]);
    silent("not json", &auth);
    silent(r#"{"profile":"bench"}"#, &auth);
    silent(
        &event,
        &[auth[0], ("THATTHING_DAEMON_URL", "http://127.0.0.1:1")],
    );
    let url = format!("{base}/api/context?project=Tidepool&profile=bench");
    for key in ["", "invalid"] {
        let res = http.get(&url).bearer_auth(key).send().await.unwrap();
        assert_eq!(res.status(), 401);
        let body = res.text().await.unwrap();
        assert!(!body.contains("Tidepool"), "{body}");
    }
    let started = Instant::now();
    let out = run_context(&home, &vault, &event, &auth);
    assert!(started.elapsed() < Duration::from_secs(5));
    assert!(out.status.success());
    let stdout = String::from_utf8(out.stdout).unwrap();
    assert!(stdout.starts_with("That Thing"), "{stdout}");
    assert!(
        stdout.contains("- Builds Tidepool, a tide chart app"),
        "{stdout}"
    );
    assert!(stdout.contains("Saves about Tidepool:"), "{stdout}");
    assert!(
        stdout.contains(&format!(
            "- Tidepool onboarding sketches (why: layout ideas for the first run) [{id}]"
        )),
        "{stdout}"
    );
    assert!(stdout.chars().count() <= 6_001);

    let scoped = |rule: &str| {
        std::fs::write(&policy, format!("[profiles.bench]\n{rule}")).unwrap();
        let out = run_context(&home, &vault, &event, &auth);
        assert!(out.status.success());
        String::from_utf8(out.stdout).unwrap()
    };
    let only_profile = scoped("read = false");
    assert!(only_profile.contains("Builds Tidepool") && !only_profile.contains(&id));
    let only_save = scoped(r#"profile = "none""#);
    assert!(!only_save.contains("Builds Tidepool") && only_save.contains(&id));
    let restricted = scoped(r#"spaces = ["lab"]"#);
    assert!(restricted.contains("Builds Tidepool"));
    for hidden in [&id, "onboarding sketches", "layout ideas"] {
        assert!(!restricted.contains(hidden));
    }
    let body = http
        .get(format!(
            "{base}/api/context?project=Tidepool&profile=default"
        ))
        .bearer_auth(&token)
        .send()
        .await
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    assert_eq!(body["saves"], json!([]));
    assert!(
        body["profile"]
            .as_str()
            .unwrap()
            .contains("Builds Tidepool")
    );
    assert!(scoped("spaces = []\nprofile = \"none\"").is_empty());
    assert!(scoped("invalid = true").is_empty());
    assert_eq!(
        http.get(&url)
            .bearer_auth(&token)
            .send()
            .await
            .unwrap()
            .status(),
        403
    );
    assert!(!scoped("read = true").is_empty());
    thatthing_core::revoke_remote_client(&paths, "bench").unwrap();
    silent(&event, &auth);
    assert_eq!(
        http.get(&url)
            .bearer_auth(&token)
            .send()
            .await
            .unwrap()
            .status(),
        401
    );
}

#[test]
fn prints_nothing_and_succeeds_when_the_daemon_is_down() {
    let tmp = TempDir::new().unwrap();
    let url = format!("http://127.0.0.1:{}", free_port());
    let started = Instant::now();
    let out = run_context(
        tmp.path(),
        &tmp.path().join("vault"),
        r#"{"cwd": "/tmp"}"#,
        &[("THATTHING_DAEMON_URL", url.as_str())],
    );
    assert!(started.elapsed() < Duration::from_secs(3));
    assert!(out.status.success());
    assert!(
        out.stdout.is_empty(),
        "{}",
        String::from_utf8_lossy(&out.stdout)
    );
    assert!(
        out.stderr.is_empty(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );

    let no_daemon = run_context(tmp.path(), &tmp.path().join("vault"), "", &[]);
    assert!(no_daemon.status.success() && no_daemon.stdout.is_empty());
}
