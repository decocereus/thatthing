use crate::tests::{send_json, test_app_with_state};
use axum::http::StatusCode;
use serde_json::{Value, json};
use std::fs;
use thatthing_core::{RULES_START, VaultPaths};
use thatthing_mcp::audit::{self, AuditEntry};

fn target<'a>(status: &'a Value, harness: &str) -> &'a Value {
    status["targets"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["harness"] == harness)
        .unwrap_or_else(|| panic!("no target {harness} in {status}"))
}

#[tokio::test]
async fn rules_install_status_and_remove_round_trip() {
    let (_tmp, app, _paths, state) = test_app_with_state();
    let home = state.harness_home().unwrap();
    fs::create_dir_all(home.join(".claude")).unwrap();
    fs::create_dir_all(home.join(".codex")).unwrap();
    fs::write(home.join(".claude/CLAUDE.md"), "# Mine\nno newline at end").unwrap();

    let (st, before) = send_json(&app, "GET", "/api/v1/agents/rules", None).await;
    assert_eq!(st, StatusCode::OK, "{before}");
    assert_eq!(before["start_marker"], RULES_START);
    assert!(before["text"].as_str().unwrap().contains("brain_recall"));
    let claude = target(&before, "claude-code");
    assert_eq!(
        (claude["detected"].as_bool(), claude["installed"].as_bool()),
        (Some(true), Some(false))
    );
    assert!(target(&before, "cursor")["paste_into"].is_string());
    assert_eq!(target(&before, "opencode")["detected"], false);

    let (st, installed) =
        send_json(&app, "POST", "/api/agents/rules/install", Some(json!({}))).await;
    assert_eq!(st, StatusCode::OK, "{installed}");
    for (h, want) in [("claude-code", true), ("codex", true), ("opencode", false)] {
        assert_eq!(target(&installed, h)["installed"], want, "{h}: {installed}");
        assert!(target(&installed, h).get("error").is_none());
    }
    let (_, again) = send_json(&app, "POST", "/api/agents/rules/install", None).await;
    assert_eq!(again, installed, "a missing body means every detected app");

    let (st, removed) = send_json(
        &app,
        "POST",
        "/api/agents/rules/remove",
        Some(json!({"harnesses": ["claude-code"]})),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{removed}");
    assert_eq!(target(&removed, "claude-code")["installed"], false);
    assert_eq!(target(&removed, "codex")["installed"], true);
    assert_eq!(
        fs::read_to_string(home.join(".claude/CLAUDE.md")).unwrap(),
        "# Mine\nno newline at end"
    );

    let (st, err) = send_json(
        &app,
        "POST",
        "/api/agents/rules/install",
        Some(json!({"harnesses": ["nope"]})),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "{err}");

    // A file the block cannot be written into is reported on its target, not as a failure.
    fs::write(
        home.join(".codex/AGENTS.md"),
        format!("{RULES_START}\nunfinished\n"),
    )
    .unwrap();
    let (st, partial) = send_json(
        &app,
        "POST",
        "/api/agents/rules/install",
        Some(json!({"harnesses": []})),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert!(
        target(&partial, "codex")["error"]
            .as_str()
            .unwrap()
            .contains("end marker")
    );
    assert_eq!(target(&partial, "claude-code")["installed"], true);
}

#[tokio::test]
async fn hook_install_keeps_other_settings_and_removes_cleanly() {
    let (_tmp, app, paths, state) = test_app_with_state();
    let home = state.harness_home().unwrap();
    let settings_path = home.join(".claude/settings.json");
    fs::create_dir_all(settings_path.parent().unwrap()).unwrap();
    let original = json!({
        "theme": "dark",
        "hooks": {"PreToolUse": [{"matcher": "Bash", "hooks": [{"type": "command", "command": "guard.sh"}]}]}
    });
    fs::write(&settings_path, original.to_string()).unwrap();
    let read =
        || -> Value { serde_json::from_str(&fs::read_to_string(&settings_path).unwrap()).unwrap() };

    let (st, status) = send_json(&app, "GET", "/api/agents/hook", None).await;
    assert_eq!(st, StatusCode::OK, "{status}");
    assert_eq!(status["installed"], false);
    let command = status["command"].as_str().unwrap().to_string();
    assert!(
        command.ends_with(" context --hook session-start"),
        "{command}"
    );
    assert!(
        command.contains(&format!("--vault '{}'", paths.root.display())),
        "{command}"
    );

    let (st, installed) = send_json(&app, "POST", "/api/agents/hook/install", None).await;
    assert_eq!(st, StatusCode::OK, "{installed}");
    assert_eq!(installed["installed"], true);
    send_json(&app, "POST", "/api/v1/agents/hook/install", None).await;
    let s = read();
    assert_eq!(s["theme"], "dark");
    assert_eq!(s["hooks"]["PreToolUse"], original["hooks"]["PreToolUse"]);
    assert_eq!(
        s["hooks"]["SessionStart"],
        json!([{"matcher": "", "hooks": [{"type": "command", "command": command, "timeout": 10}]}])
    );

    let (_, removed) = send_json(&app, "POST", "/api/agents/hook/remove", None).await;
    assert_eq!(removed["installed"], false);
    assert_eq!(read(), original);

    fs::write(&settings_path, "{not json").unwrap();
    let (st, refused) = send_json(&app, "POST", "/api/agents/hook/install", None).await;
    assert_eq!(st, StatusCode::OK);
    assert!(
        refused["error"]
            .as_str()
            .unwrap()
            .contains("not valid JSON"),
        "{refused}"
    );
    assert_eq!(fs::read_to_string(&settings_path).unwrap(), "{not json");
}

#[tokio::test]
async fn activity_feed_shows_a_recall_with_the_saves_it_used() {
    let (_tmp, app, paths, _state) = test_app_with_state();
    let (st, item) = send_json(
        &app,
        "POST",
        "/api/capture",
        Some(json!({
            "content": "Cold open hook list for short videos",
            "intent": "hooks for Tidepool launch",
            "skip_enrich": true
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{item}");
    let id = item["frontmatter"]["id"].as_str().unwrap().to_string();

    let call = json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {
        "name": "brain_recall",
        "arguments": {"context": "write cold open hooks", "project": "Tidepool"}
    }});
    let (st, reply) = send_json(&app, "POST", "/mcp?agent=claude-code", Some(call)).await;
    assert_eq!(st, StatusCode::OK, "{reply}");
    assert!(
        reply["result"]["isError"].as_bool() != Some(true),
        "{reply}"
    );

    // A call from a client that never named itself, touching a save deleted since.
    audit::append(
        &VaultPaths::from_root(&paths.root),
        AuditEntry {
            ts: chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
            profile: "codex".into(),
            trusted: true,
            client: Some("mcp".into()),
            tool: "brain_get".into(),
            class: "read".into(),
            allowed: true,
            reason: None,
            captures: vec!["01GONE".into(), id.clone()],
            query: Some("01GONE".into()),
            project: None,
        },
    )
    .unwrap();

    let (st, feed) = send_json(&app, "GET", "/api/v1/agents/activity", None).await;
    assert_eq!(st, StatusCode::OK, "{feed}");
    let items = feed["items"].as_array().unwrap();
    assert_eq!(items.len(), 2, "{feed}");
    let (get, recall) = (&items[0], &items[1]);
    assert_eq!(
        (get["client"].as_str(), get["tool"].as_str()),
        (Some("Codex"), Some("brain_get"))
    );
    assert_eq!(
        get["captures"].as_array().unwrap().len(),
        1,
        "deleted saves are skipped"
    );

    assert_eq!(recall["tool"], "brain_recall");
    assert_eq!(recall["client"], "Claude Code");
    assert_eq!(recall["query"], "write cold open hooks");
    assert_eq!(recall["project"], "Tidepool");
    assert_eq!(recall["allowed"], true);
    let used = &recall["captures"][0];
    assert_eq!(used["id"], id.as_str());
    assert_eq!(used["intent"], "hooks for Tidepool launch");
    assert!(
        used["title"].as_str().is_some_and(|t| !t.is_empty()),
        "{used}"
    );
    assert!(used["space"].is_string());

    let (_, one) = send_json(&app, "GET", "/api/agents/activity?limit=1", None).await;
    assert_eq!(one["items"].as_array().unwrap().len(), 1);
    let (_, later) = send_json(
        &app,
        "GET",
        "/api/agents/activity?since=2999-01-01T00:00:00Z",
        None,
    )
    .await;
    assert_eq!(later, json!({"items": []}));
    let (_, earlier) = send_json(
        &app,
        "GET",
        "/api/agents/activity?since=2000-01-01T00:00:00%2B00:00",
        None,
    )
    .await;
    assert_eq!(earlier["items"].as_array().unwrap().len(), 2);
    let (st, _) = send_json(&app, "GET", "/api/agents/activity?since=yesterday", None).await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
}
