//! The `thing` binary migrates an install from before the rename before it opens the vault,
//! for the default vault and for `--vault` with the old path. Each test runs in its own
//! temporary home folder.

use serde_json::{Value, json};
use std::fs;
use std::io::Write;
use std::path::Path;
use std::process::{Command, Output, Stdio};
use tempfile::TempDir;
use thatthing_core::legacy::{
    LEGACY_CONFIG_FILE_NAME, LEGACY_STATE_DIR_NAME, LEGACY_VAULT_DIR_NAME,
};
use thatthing_core::{CONFIG_FILE_NAME, STATE_DIR_NAME};

fn thing(home: &Path) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_thing"));
    cmd.env("HOME", home)
        .env("THATTHING_KEYCHAIN_BACKEND", "none")
        .env_remove("THATTHING_VAULT")
        .env_remove("THATTHING_DAEMON_URL")
        .env_remove("GEMINI_API_KEY")
        .env_remove("TYPESAFE_API_KEY");
    cmd
}

fn ok(out: Output) -> Value {
    assert!(
        out.status.success(),
        "thing failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    serde_json::from_slice(&out.stdout).unwrap()
}

/// Saves a capture into a fresh vault, then lays the vault out under the old names at the
/// old default path.
fn legacy_install(home: &Path) {
    let staging = home.join("staging");
    ok(thing(home)
        .args(["--vault", staging.to_str().unwrap()])
        .args(["capture", "Cut on the downbeat, never between beats"])
        .args([
            "--intent",
            "pacing rule for the trailer edit",
            "--no-enrich",
            "--json",
        ])
        .output()
        .unwrap());
    fs::rename(
        staging.join(CONFIG_FILE_NAME),
        staging.join(LEGACY_CONFIG_FILE_NAME),
    )
    .unwrap();
    fs::rename(
        staging.join(STATE_DIR_NAME),
        staging.join(LEGACY_STATE_DIR_NAME),
    )
    .unwrap();
    fs::rename(&staging, home.join(LEGACY_VAULT_DIR_NAME)).unwrap();
}

fn search(home: &Path, vault: Option<&Path>) -> Value {
    let mut cmd = thing(home);
    if let Some(vault) = vault {
        cmd.args(["--vault", vault.to_str().unwrap()]);
    }
    ok(cmd.args(["search", "downbeat", "--json"]).output().unwrap())
}

#[test]
fn default_vault_moves_and_stays_searchable() {
    let home = TempDir::new().unwrap();
    let home = home.path();
    legacy_install(home);

    let out = thing(home).args(["status", "--json"]).output().unwrap();
    let stderr = String::from_utf8_lossy(&out.stderr).to_string();
    let status = ok(out);
    let new = home.join("ThatThing");
    assert_eq!(status["vault_dir"], new.to_str().unwrap());
    assert_eq!(status["capture_count"], 1);
    assert!(stderr.contains("moved your library"), "{stderr}");
    assert!(fs::symlink_metadata(home.join(LEGACY_VAULT_DIR_NAME)).is_err());
    assert!(new.join(CONFIG_FILE_NAME).is_file());
    assert!(new.join(STATE_DIR_NAME).is_dir());

    let hits = search(home, None);
    assert_eq!(hits.as_array().unwrap().len(), 1, "{hits}");
}

#[test]
fn old_vault_path_keeps_working_after_the_move() {
    let home = TempDir::new().unwrap();
    let home = home.path();
    legacy_install(home);
    let old = home.join(LEGACY_VAULT_DIR_NAME);

    // The first process to start is an agent's `thing --vault <old path> mcp`.
    let mut child = thing(home)
        .args(["--vault", old.to_str().unwrap(), "mcp"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    {
        let mut stdin = child.stdin.take().unwrap();
        for msg in [
            json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"protocolVersion": "2025-03-26"}}),
            json!({"jsonrpc": "2.0", "id": 2, "method": "tools/call", "params": {"name": "brain_search", "arguments": {"query": "downbeat"}}}),
        ] {
            writeln!(stdin, "{msg}").unwrap();
        }
    }
    let out = child.wait_with_output().unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let replies = String::from_utf8_lossy(&out.stdout);
    let search_reply = replies
        .lines()
        .filter_map(|l| serde_json::from_str::<Value>(l).ok())
        .find(|v| v["id"] == 2)
        .expect("brain_search reply");
    assert!(
        search_reply.to_string().contains("downbeat"),
        "{search_reply}"
    );

    assert!(
        !old.exists(),
        "the old folder moved and nothing replaced it"
    );
    let hits = search(home, Some(&old));
    assert_eq!(hits.as_array().unwrap().len(), 1, "{hits}");
    assert!(!old.exists(), "resolving the old path never recreates it");
}
