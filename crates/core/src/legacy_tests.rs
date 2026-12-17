//! Every migration path from a pre-rename install, each in its own temporary home folder.

use super::*;
use crate::adapters::{scan_machine_with_home, unregister_mcp};
use crate::claude_hook::claude_settings_path;
use crate::config::init_vault;
use serde_json::{Value, json};
use tempfile::TempDir;

const BIN: &str = "/Applications/That Thing.app/Contents/Resources/thing";
const CAPTURE: &str =
    "---\nid: 01TEST\ntitle: Pacing reference\n---\n\nKeep cuts under two seconds.\n";

/// A vault laid out the way builds before the rename wrote it, with one capture.
fn legacy_vault(dir: &Path) -> String {
    let cfg = init_vault(dir).unwrap();
    fs::rename(
        dir.join(CONFIG_FILE_NAME),
        dir.join(LEGACY_CONFIG_FILE_NAME),
    )
    .unwrap();
    fs::rename(dir.join(STATE_DIR_NAME), dir.join(LEGACY_STATE_DIR_NAME)).unwrap();
    fs::write(
        dir.join(LEGACY_STATE_DIR_NAME).join("agent-policy.toml"),
        "x = 1\n",
    )
    .unwrap();
    fs::write(dir.join(".gitignore"), ".engram/\n.DS_Store\n").unwrap();
    fs::write(dir.join("captures").join("pacing.md"), CAPTURE).unwrap();
    cfg.device_id
}

fn run(home: &Path, requested: Option<&Path>) -> Migration {
    migrate(
        home,
        requested,
        Some(Path::new(BIN)),
        &SecretStore::Disabled,
    )
}

fn read_json(path: &Path) -> Value {
    serde_json::from_str(&fs::read_to_string(path).unwrap()).unwrap()
}

fn assert_new_layout(root: &Path, device_id: &str) {
    assert!(root.join(CONFIG_FILE_NAME).is_file());
    assert!(!root.join(LEGACY_CONFIG_FILE_NAME).exists());
    assert!(
        root.join(STATE_DIR_NAME)
            .join("agent-policy.toml")
            .is_file()
    );
    assert!(!root.join(LEGACY_STATE_DIR_NAME).exists());
    assert_eq!(
        fs::read_to_string(root.join(".gitignore")).unwrap(),
        ".thatthing/\n.DS_Store\n"
    );
    assert_eq!(
        fs::read_to_string(root.join("captures/pacing.md")).unwrap(),
        CAPTURE
    );
    let raw = fs::read_to_string(root.join(CONFIG_FILE_NAME)).unwrap();
    let doc: toml::Value = toml::from_str(&raw).unwrap();
    assert_eq!(doc["vault_dir"].as_str(), Some(root.to_str().unwrap()));
    let cfg = load_config(&VaultPaths::from_root(root)).unwrap();
    assert_eq!(cfg.device_id, device_id, "same vault, not a new one");
}

#[test]
fn fresh_install_touches_nothing() {
    let home = TempDir::new().unwrap();
    let m = run(home.path(), None);
    assert_eq!(m.root, home.path().join("ThatThing"));
    assert_eq!(
        m,
        Migration {
            root: m.root.clone(),
            ..Migration::default()
        }
    );
    assert_eq!(fs::read_dir(home.path()).unwrap().count(), 0);
}

#[test]
fn legacy_default_vault_moves_once() {
    let home = TempDir::new().unwrap();
    let old = home.path().join(LEGACY_VAULT_DIR_NAME);
    let device = legacy_vault(&old);

    let m = run(home.path(), None);
    let new = home.path().join("ThatThing");
    assert_eq!(m.root, new);
    assert_eq!(m.moved_from.as_deref(), Some(old.as_path()));
    assert!(m.warnings.is_empty(), "{:?}", m.warnings);
    assert!(
        fs::symlink_metadata(&old).is_err(),
        "nothing, not even a symlink, is left at the old path"
    );
    assert_new_layout(&new, &device);

    let again = run(home.path(), None);
    assert_eq!(
        again,
        Migration {
            root: new.clone(),
            ..Migration::default()
        },
        "a second run changes nothing"
    );
    assert_new_layout(&new, &device);
}

#[test]
fn old_vault_path_resolves_to_the_moved_vault() {
    let home = TempDir::new().unwrap();
    let old = home.path().join(LEGACY_VAULT_DIR_NAME);
    let new = home.path().join("ThatThing");
    let device = legacy_vault(&old);

    // An agent config still passing `--vault ~/Engram` triggers the move itself.
    let first = run(home.path(), Some(&old));
    assert_eq!(first.root, new);
    assert_eq!(first.moved_from.as_deref(), Some(old.as_path()));

    let later = run(home.path(), Some(&old));
    assert_eq!(later.root, new);
    assert!(!later.renamed_files && later.moved_from.is_none());
    assert!(!old.exists(), "resolving never recreates the old folder");
    assert_new_layout(&new, &device);
}

#[test]
fn custom_vault_keeps_its_location() {
    let home = TempDir::new().unwrap();
    let custom = home.path().join("Documents").join("Second Brain");
    let device = legacy_vault(&custom);

    let m = run(home.path(), Some(&custom));
    assert_eq!(m.root, custom);
    assert!(m.moved_from.is_none());
    assert!(m.renamed_files);
    assert_new_layout(&custom, &device);
    assert!(!home.path().join("ThatThing").exists());

    let again = run(home.path(), Some(&custom));
    assert!(!again.renamed_files && again.warnings.is_empty());
}

#[test]
fn already_migrated_install_is_left_alone() {
    let home = TempDir::new().unwrap();
    let new = home.path().join("ThatThing");
    init_vault(&new).unwrap();
    let before = fs::read(new.join(CONFIG_FILE_NAME)).unwrap();
    let m = run(home.path(), None);
    assert_eq!(m.root, new);
    assert!(!m.renamed_files && m.moved_from.is_none() && m.warnings.is_empty());
    assert_eq!(fs::read(new.join(CONFIG_FILE_NAME)).unwrap(), before);
}

#[test]
fn refuses_to_move_onto_a_folder_with_files() {
    let home = TempDir::new().unwrap();
    let old = home.path().join(LEGACY_VAULT_DIR_NAME);
    let new = home.path().join("ThatThing");
    let device = legacy_vault(&old);
    fs::create_dir_all(&new).unwrap();
    fs::write(new.join("notes.txt"), "mine").unwrap();

    let m = run(home.path(), None);
    assert_eq!(m.root, old, "keeps using the old folder where it is");
    assert!(m.moved_from.is_none());
    assert!(
        m.warnings.iter().any(|w| w.contains("refusing to move")),
        "{:?}",
        m.warnings
    );
    assert_eq!(fs::read_to_string(new.join("notes.txt")).unwrap(), "mine");
    assert_eq!(fs::read_dir(&new).unwrap().count(), 1);
    assert_new_layout(&old, &device);

    // Still loud on the next start, and still pointing at the same data.
    let again = run(home.path(), None);
    assert_eq!(again.root, old);
    assert!(!again.warnings.is_empty());
}

#[test]
fn an_empty_new_folder_does_not_block_the_move() {
    let home = TempDir::new().unwrap();
    let old = home.path().join(LEGACY_VAULT_DIR_NAME);
    let new = home.path().join("ThatThing");
    let device = legacy_vault(&old);
    fs::create_dir_all(&new).unwrap();
    fs::write(new.join(".DS_Store"), "finder").unwrap();

    let m = run(home.path(), None);
    assert_eq!(m.root, new);
    assert!(m.moved_from.is_some(), "{:?}", m.warnings);
    assert_new_layout(&new, &device);
}

#[test]
fn a_folder_named_like_the_old_vault_that_is_not_one_stays() {
    let home = TempDir::new().unwrap();
    let old = home.path().join(LEGACY_VAULT_DIR_NAME);
    fs::create_dir_all(&old).unwrap();
    fs::write(old.join("essay.md"), "not a vault").unwrap();
    let m = run(home.path(), None);
    assert_eq!(m.root, home.path().join("ThatThing"));
    assert!(m.moved_from.is_none() && !m.renamed_files);
    assert!(old.join("essay.md").is_file());
}

#[test]
fn state_folders_merge_without_overwriting() {
    let home = TempDir::new().unwrap();
    let custom = home.path().join("vault");
    legacy_vault(&custom);
    fs::create_dir_all(custom.join(STATE_DIR_NAME)).unwrap();
    fs::write(
        custom.join(STATE_DIR_NAME).join("agent-policy.toml"),
        "new = 1\n",
    )
    .unwrap();

    let m = run(home.path(), Some(&custom));
    assert!(m.renamed_files);
    assert!(custom.join(STATE_DIR_NAME).join("config.lock").exists());
    assert_eq!(
        fs::read_to_string(custom.join(STATE_DIR_NAME).join("agent-policy.toml")).unwrap(),
        "new = 1\n"
    );
    assert_eq!(
        fs::read_to_string(custom.join(LEGACY_STATE_DIR_NAME).join("agent-policy.toml")).unwrap(),
        "x = 1\n",
        "the clashing old file is kept, not deleted"
    );
    assert!(m.warnings.iter().any(|w| w.contains("agent-policy.toml")));
}

#[test]
fn processes_starting_together_migrate_once() {
    let home = TempDir::new().unwrap();
    let old = home.path().join(LEGACY_VAULT_DIR_NAME);
    let device = legacy_vault(&old);
    let results: Vec<Migration> = std::thread::scope(|s| {
        let handles: Vec<_> = (0..6).map(|_| s.spawn(|| run(home.path(), None))).collect();
        handles.into_iter().map(|h| h.join().unwrap()).collect()
    });
    let new = home.path().join("ThatThing");
    assert_eq!(results.iter().filter(|m| m.moved_from.is_some()).count(), 1);
    assert!(
        results
            .iter()
            .all(|m| m.root == new && m.warnings.is_empty())
    );
    assert_new_layout(&new, &device);
}

/// Agent configs as builds before the rename left them: our server under the old name in
/// several formats, plus entries the user made, which must survive byte for byte.
fn legacy_agent_configs(home: &Path, old_vault: &Path) {
    let old_vault = old_vault.to_str().unwrap();
    let ours =
        json!({"command": BIN, "args": ["--vault", old_vault, "mcp", "--profile", "claude-code"]});
    fs::create_dir_all(home.join(".claude")).unwrap();
    fs::write(
        home.join(".claude.json"),
        serde_json::to_string_pretty(&json!({
            "theme": "dark",
            "mcpServers": {"engram": ours, "linear": {"type": "http", "url": "https://mcp.linear.app"}}
        }))
        .unwrap(),
    )
    .unwrap();
    fs::write(
        claude_settings_path(home),
        serde_json::to_string_pretty(&json!({
            "model": "opus",
            "hooks": {"SessionStart": [{"matcher": "", "hooks": [
                {"type": "command", "command": "other-tool start"},
                {"type": "command", "command": claude_hook_command(BIN, old_vault), "timeout": 10}
            ]}]}
        }))
        .unwrap(),
    )
    .unwrap();

    // Cursor: a current entry pointing at the old folder, and an HTTP entry the user named
    // with the old name, which is not ours to touch.
    fs::create_dir_all(home.join(".cursor")).unwrap();
    fs::write(
        home.join(".cursor/mcp.json"),
        serde_json::to_string_pretty(&json!({"mcpServers": {
            "thatthing": {"command": BIN, "args": ["--vault", old_vault, "mcp", "--profile", "cursor"]},
            "engram": {"url": "http://127.0.0.1:47821/mcp"}
        }}))
        .unwrap(),
    )
    .unwrap();

    fs::create_dir_all(home.join(".codex")).unwrap();
    fs::write(
        home.join(".codex/config.toml"),
        format!(
            "# my codex config\nmodel = \"o4\"\n\n[mcp_servers.node_repl]\ncommand = \"node\" # keep me\n\n[mcp_servers.engram]\ncommand = \"/Applications/Engram.app/Contents/Resources/engram\"\nargs = [\"--vault\", \"{old_vault}\", \"mcp\"]\n"
        ),
    )
    .unwrap();

    fs::create_dir_all(home.join(".config/opencode")).unwrap();
    fs::write(
        home.join(".config/opencode/opencode.json"),
        serde_json::to_string_pretty(&json!({"mcp": {
            "engram": {"type": "local", "command": [BIN, "--vault", old_vault, "mcp"], "enabled": true}
        }}))
        .unwrap(),
    )
    .unwrap();

    // Antigravity has both names, as a reconnect half-way through the rename left it.
    fs::create_dir_all(home.join(".gemini/config")).unwrap();
    fs::write(
        home.join(".gemini/config/mcp_config.json"),
        serde_json::to_string_pretty(&json!({"mcpServers": {
            "engram": {"command": BIN, "args": ["--vault", old_vault, "mcp"]},
            "thatthing": {"command": BIN, "args": ["--vault", old_vault, "mcp", "--profile", "antigravity"]}
        }}))
        .unwrap(),
    )
    .unwrap();

    // Windsurf: a user's own server that only shares the old name.
    fs::create_dir_all(home.join(".codeium/windsurf")).unwrap();
    fs::write(
        home.join(".codeium/windsurf/mcp_config.json"),
        r#"{"mcpServers":{"engram":{"command":"node","args":["engram-notes.js"]}}}"#,
    )
    .unwrap();
}

#[test]
fn agent_configs_follow_the_moved_vault() {
    let home = TempDir::new().unwrap();
    let h = home.path();
    let old = h.join(LEGACY_VAULT_DIR_NAME);
    legacy_vault(&old);
    legacy_agent_configs(h, &old);
    let windsurf_before = fs::read(h.join(".codeium/windsurf/mcp_config.json")).unwrap();

    let m = run(h, None);
    let new = h.join("ThatThing");
    let vault = new.to_str().unwrap();
    assert!(m.warnings.is_empty(), "{:?}", m.warnings);
    let mut updated: Vec<&str> = m.agents_updated.iter().map(HarnessId::as_str).collect();
    updated.sort_unstable();
    assert_eq!(
        updated,
        ["antigravity", "claude-code", "codex", "cursor", "opencode"]
    );
    assert!(m.hook_updated);

    let ours = |v: &Value| {
        assert_eq!(v["command"], BIN);
        assert_eq!(v["args"][1], vault, "{v}");
        assert_eq!(v["args"][2], "mcp");
    };
    let claude = read_json(&h.join(".claude.json"));
    assert!(claude["mcpServers"].get("engram").is_none());
    ours(&claude["mcpServers"]["thatthing"]);
    assert_eq!(
        claude["mcpServers"]["linear"]["url"],
        "https://mcp.linear.app"
    );
    assert_eq!(claude["theme"], "dark");

    let cursor = read_json(&h.join(".cursor/mcp.json"));
    ours(&cursor["mcpServers"]["thatthing"]);
    assert_eq!(
        cursor["mcpServers"]["engram"]["url"], "http://127.0.0.1:47821/mcp",
        "the user's HTTP entry stays"
    );

    let codex = fs::read_to_string(h.join(".codex/config.toml")).unwrap();
    assert!(codex.starts_with("# my codex config\nmodel = \"o4\"\n"));
    assert!(codex.contains("command = \"node\" # keep me"));
    assert!(!codex.contains("[mcp_servers.engram]"), "{codex}");
    assert!(codex.contains("[mcp_servers.thatthing]"));
    assert!(codex.contains(&format!("\"{vault}\"")));

    let opencode = read_json(&h.join(".config/opencode/opencode.json"));
    assert!(opencode["mcp"].get("engram").is_none());
    assert_eq!(opencode["mcp"]["thatthing"]["command"][2], vault);

    let antigravity = read_json(&h.join(".gemini/config/mcp_config.json"));
    let servers = antigravity["mcpServers"].as_object().unwrap();
    assert_eq!(servers.keys().collect::<Vec<_>>(), ["thatthing"]);
    ours(&servers["thatthing"]);

    assert_eq!(
        fs::read(h.join(".codeium/windsurf/mcp_config.json")).unwrap(),
        windsurf_before,
        "a server that is not ours is never rewritten"
    );
    assert!(
        !h.join("Library").exists(),
        "Claude Desktop was not installed"
    );

    let settings = read_json(&claude_settings_path(h));
    let hooks = settings["hooks"]["SessionStart"][0]["hooks"]
        .as_array()
        .unwrap();
    assert_eq!(hooks[0]["command"], "other-tool start");
    assert_eq!(hooks[1]["command"], claude_hook_command(BIN, vault));
    assert_eq!(settings["model"], "opus");

    let report = scan_machine_with_home(h).unwrap();
    for id in ["claude-code", "cursor", "codex", "opencode", "antigravity"] {
        let harness = report
            .harnesses
            .iter()
            .find(|r| r.id.as_str() == id)
            .unwrap();
        assert!(harness.connected, "{id}");
    }
    let windsurf = report
        .harnesses
        .iter()
        .find(|r| r.id == HarnessId::Windsurf)
        .unwrap();
    assert!(
        !windsurf.connected,
        "a user's server under the old name is not ours"
    );

    let again = run(h, None);
    assert!(again.agents_updated.is_empty() && !again.hook_updated);
}

#[test]
fn agent_configs_are_left_alone_without_a_binary() {
    let home = TempDir::new().unwrap();
    let h = home.path();
    let old = h.join(LEGACY_VAULT_DIR_NAME);
    legacy_vault(&old);
    legacy_agent_configs(h, &old);
    let before = fs::read(h.join(".claude.json")).unwrap();
    let m = migrate(h, None, None, &SecretStore::Disabled);
    assert!(m.moved_from.is_some());
    assert!(m.agents_updated.is_empty());
    assert!(m.warnings.iter().any(|w| w.contains("Reconnect")));
    assert_eq!(fs::read(h.join(".claude.json")).unwrap(), before);
}

#[test]
fn disconnecting_removes_our_old_entry_but_not_the_users() {
    let home = TempDir::new().unwrap();
    let h = home.path();
    legacy_agent_configs(h, &h.join(LEGACY_VAULT_DIR_NAME));
    assert!(unregister_mcp(h, &HarnessId::ClaudeCode).unwrap().removed);
    let claude = read_json(&h.join(".claude.json"));
    assert!(claude["mcpServers"].get("engram").is_none());
    assert!(claude["mcpServers"].get("linear").is_some());

    assert!(unregister_mcp(h, &HarnessId::Cursor).unwrap().removed);
    let cursor = read_json(&h.join(".cursor/mcp.json"));
    assert!(cursor["mcpServers"].get("thatthing").is_none());
    assert!(cursor["mcpServers"].get("engram").is_some());

    assert!(!unregister_mcp(h, &HarnessId::Windsurf).unwrap().removed);
}

#[test]
fn sync_token_moves_only_when_sync_is_on() {
    for enabled in [true, false] {
        let home = TempDir::new().unwrap();
        let old = home.path().join(LEGACY_VAULT_DIR_NAME);
        legacy_vault(&old);
        let config = old.join(LEGACY_CONFIG_FILE_NAME);
        let mut cfg: thatthing_protocol::ThatThingConfig =
            toml::from_str(&fs::read_to_string(&config).unwrap()).unwrap();
        cfg.sync.enabled = enabled;
        fs::write(&config, toml::to_string(&cfg).unwrap()).unwrap();
        let vault_id = cfg.sync.vault_id.clone().unwrap();
        let account = format!("{vault_id}:{}", cfg.device_id);
        let store_path = home.path().join("secrets.json");
        fs::write(
            &store_path,
            json!({ format!("{LEGACY_SYNC_TOKEN_SERVICE}/{account}"): "eng_tok" }).to_string(),
        )
        .unwrap();

        let store = SecretStore::File(store_path.clone());
        let m = migrate(home.path(), None, Some(Path::new(BIN)), &store);
        assert_eq!(m.sync_token_moved, enabled);
        let map = read_json(&store_path);
        if enabled {
            assert_eq!(
                map[format!("{}/{account}", crate::keychain::SYNC_TOKEN_SERVICE)],
                "eng_tok"
            );
            assert!(
                map.get(format!("{LEGACY_SYNC_TOKEN_SERVICE}/{account}"))
                    .is_none()
            );
            assert_eq!(
                store
                    .load_sync_token(&vault_id, &cfg.device_id)
                    .unwrap()
                    .as_deref(),
                Some("eng_tok")
            );
        } else {
            assert_eq!(
                map[format!("{LEGACY_SYNC_TOKEN_SERVICE}/{account}")],
                "eng_tok"
            );
        }
    }
}
