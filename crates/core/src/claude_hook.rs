//! The Claude Code `SessionStart` hook that runs `thing context --hook session-start`, so
//! each session starts with the user's profile and saves about the current project.
//!
//! The hook lives in `~/.claude/settings.json` under `hooks.SessionStart`. Installing
//! keeps every other key, hook and matcher, and updates the command in place when the
//! binary or vault moved. Removing drops only our hook, plus the matcher group, the
//! `SessionStart` array and the `hooks` object when removing it left them empty.
//! A settings file that is not valid JSON is never written.
//!
//! `serde_json` here does not keep key order, so a rewrite sorts the file's keys.
//! Values are untouched. Nothing is written when nothing changes.

use crate::fs_util::{SymlinkPolicy, atomic_write};
use anyhow::{Context, Result, bail};
use serde_json::{Map, Value, json};
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use thatthing_protocol::HookStatus;

/// Every command containing this is ours.
pub const HOOK_MARKER: &str = " context --hook session-start";
const HOOK_TIMEOUT_SECS: u64 = 10;
const EVENT: &str = "SessionStart";

pub fn claude_settings_path(home: &Path) -> PathBuf {
    home.join(".claude").join("settings.json")
}

/// Wraps `s` in single quotes for a POSIX shell.
pub fn shell_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', r"'\''"))
}

/// The command the hook runs for this binary and vault.
pub fn claude_hook_command(bin: &str, vault: &str) -> String {
    format!(
        "{} --vault {}{HOOK_MARKER}",
        shell_quote(bin),
        shell_quote(vault)
    )
}

fn read_settings(path: &Path) -> Result<Option<Value>> {
    let raw = match fs::read_to_string(path) {
        Ok(raw) => raw,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e).with_context(|| format!("failed to read {}", path.display())),
    };
    if raw.trim().is_empty() {
        return Ok(Some(json!({})));
    }
    let value: Value = serde_json::from_str(&raw)
        .with_context(|| format!("{} is not valid JSON; fix it first", path.display()))?;
    if !value.is_object() {
        bail!("{} must hold a JSON object", path.display());
    }
    Ok(Some(value))
}

fn write_settings(path: &Path, root: &Value) -> Result<()> {
    let mut text = serde_json::to_string_pretty(root)?;
    text.push('\n');
    atomic_write(path, text.as_bytes(), None, SymlinkPolicy::Follow)
}

fn is_ours(hook: &Value) -> bool {
    hook.get("command")
        .and_then(Value::as_str)
        .is_some_and(|c| c.contains(HOOK_MARKER))
}

fn session_start_hooks(root: &Value) -> impl Iterator<Item = &Value> {
    root.pointer("/hooks/SessionStart")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|group| group.get("hooks").and_then(Value::as_array))
        .flatten()
}

fn status_of(path: &Path, command: &str, root: Option<&Value>) -> HookStatus {
    HookStatus {
        installed: root.is_some_and(|r| session_start_hooks(r).any(is_ours)),
        settings_file: path.to_string_lossy().to_string(),
        command: command.to_string(),
        error: None,
    }
}

/// Whether the hook is in Claude Code's settings. `command` is the one That Thing would
/// install; an invalid settings file is reported in `error`.
pub fn claude_hook_status(home: &Path, command: &str) -> HookStatus {
    let path = claude_settings_path(home);
    match read_settings(&path) {
        Ok(root) => status_of(&path, command, root.as_ref()),
        Err(e) => HookStatus {
            error: Some(format!("{e:#}")),
            ..status_of(&path, command, None)
        },
    }
}

/// Adds the hook, or points an existing one at `command`. Creates the settings file when
/// missing. Fails without writing when the file is not a valid JSON object.
pub fn install_claude_hook(home: &Path, command: &str) -> Result<HookStatus> {
    let path = claude_settings_path(home);
    let existing = read_settings(&path)?;
    let mut root = existing.clone().unwrap_or_else(|| json!({}));
    let hooks = object_entry(&mut root, "hooks")?;
    let groups = hooks
        .entry(EVENT)
        .or_insert_with(|| json!([]))
        .as_array_mut()
        .context("hooks.SessionStart in Claude Code settings must be an array")?;
    let mut found = false;
    for group in groups.iter_mut() {
        let Some(list) = group.get_mut("hooks").and_then(Value::as_array_mut) else {
            continue;
        };
        for hook in list.iter_mut().filter(|h| is_ours(h)) {
            found = true;
            hook["command"] = json!(command);
            if hook.get("type").is_none() {
                hook["type"] = json!("command");
            }
            if hook.get("timeout").is_none() {
                hook["timeout"] = json!(HOOK_TIMEOUT_SECS);
            }
        }
    }
    if !found {
        groups.push(json!({
            "matcher": "",
            "hooks": [{"type": "command", "command": command, "timeout": HOOK_TIMEOUT_SECS}]
        }));
    }
    if existing.as_ref() != Some(&root) {
        write_settings(&path, &root)?;
    }
    Ok(status_of(&path, command, Some(&root)))
}

fn object_entry<'a>(root: &'a mut Value, key: &str) -> Result<&'a mut Map<String, Value>> {
    root.as_object_mut()
        .context("Claude Code settings must be a JSON object")?
        .entry(key)
        .or_insert_with(|| json!({}))
        .as_object_mut()
        .with_context(|| format!("{key} in Claude Code settings must be an object"))
}

/// Removes only That Thing's hook. Containers that removing it left empty go too; ones
/// that were already empty stay.
pub fn remove_claude_hook(home: &Path, command: &str) -> Result<HookStatus> {
    let path = claude_settings_path(home);
    let Some(mut root) = read_settings(&path)? else {
        return Ok(status_of(&path, command, None));
    };
    let mut changed = false;
    if let Some(hooks) = root.get_mut("hooks").and_then(Value::as_object_mut) {
        if let Some(groups) = hooks.get_mut(EVENT).and_then(Value::as_array_mut) {
            groups.retain_mut(|group| {
                let Some(list) = group.get_mut("hooks").and_then(Value::as_array_mut) else {
                    return true;
                };
                let before = list.len();
                list.retain(|h| !is_ours(h));
                if list.len() == before {
                    return true;
                }
                changed = true;
                !list.is_empty()
            });
            if changed && groups.is_empty() {
                hooks.remove(EVENT);
            }
        }
        if changed && hooks.is_empty() {
            root.as_object_mut().map(|r| r.remove("hooks"));
        }
    }
    if changed {
        write_settings(&path, &root)?;
    }
    Ok(status_of(&path, command, Some(&root)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    const CMD: &str =
        "'/Apps/That Thing/thing' --vault '/Users/me/ThatThing' context --hook session-start";

    fn settings(home: &Path) -> Value {
        serde_json::from_str(&fs::read_to_string(claude_settings_path(home)).unwrap()).unwrap()
    }

    fn other_hooks() -> Value {
        json!({
            "model": "opus",
            "permissions": {"allow": ["Bash(ls:*)"]},
            "hooks": {
                "PreToolUse": [{"matcher": "Bash", "hooks": [{"type": "command", "command": "guard.sh"}]}],
                "SessionStart": [{"matcher": "", "hooks": [{"type": "command", "command": "other-tool start"}]}]
            }
        })
    }

    #[test]
    fn command_quotes_paths() {
        assert_eq!(
            claude_hook_command("/a b/thing", "/v/it's"),
            r"'/a b/thing' --vault '/v/it'\''s' context --hook session-start"
        );
    }

    #[test]
    fn install_keeps_other_settings_and_is_idempotent() {
        let tmp = TempDir::new().unwrap();
        let home = tmp.path();
        let path = claude_settings_path(home);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, serde_json::to_string_pretty(&other_hooks()).unwrap()).unwrap();

        let st = install_claude_hook(home, CMD).unwrap();
        assert!(st.installed);
        let once = fs::read(&path).unwrap();
        install_claude_hook(home, CMD).unwrap();
        assert_eq!(fs::read(&path).unwrap(), once, "install twice == once");

        let s = settings(home);
        assert_eq!(s["model"], "opus");
        assert_eq!(s["permissions"], other_hooks()["permissions"]);
        assert_eq!(
            s["hooks"]["PreToolUse"],
            other_hooks()["hooks"]["PreToolUse"]
        );
        let groups = s["hooks"]["SessionStart"].as_array().unwrap();
        assert_eq!(groups.len(), 2);
        assert_eq!(groups[0], other_hooks()["hooks"]["SessionStart"][0]);
        assert_eq!(
            groups[1],
            json!({"matcher": "", "hooks": [{"type": "command", "command": CMD, "timeout": 10}]})
        );

        let moved = "'/new/thing' --vault '/v' context --hook session-start";
        install_claude_hook(home, moved).unwrap();
        let s = settings(home);
        assert_eq!(s["hooks"]["SessionStart"].as_array().unwrap().len(), 2);
        assert_eq!(
            s["hooks"]["SessionStart"][1]["hooks"][0]["command"], moved,
            "updated in place"
        );

        let st = remove_claude_hook(home, CMD).unwrap();
        assert!(!st.installed);
        assert_eq!(settings(home), other_hooks());
        assert!(!claude_hook_status(home, CMD).installed);
    }

    #[test]
    fn creates_the_file_and_removes_what_it_created() {
        let tmp = TempDir::new().unwrap();
        let home = tmp.path();
        assert!(!claude_hook_status(home, CMD).installed);
        install_claude_hook(home, CMD).unwrap();
        assert!(claude_hook_status(home, CMD).installed);
        remove_claude_hook(home, CMD).unwrap();
        assert_eq!(settings(home), json!({}));
    }

    #[test]
    fn remove_keeps_containers_that_were_already_empty() {
        let tmp = TempDir::new().unwrap();
        let home = tmp.path();
        let path = claude_settings_path(home);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let original = json!({"hooks": {"Stop": []}});
        fs::write(&path, original.to_string()).unwrap();
        install_claude_hook(home, CMD).unwrap();
        remove_claude_hook(home, CMD).unwrap();
        assert_eq!(settings(home), original);

        let shared = json!({"hooks": {"SessionStart": [{"matcher": "", "hooks": [
            {"type": "command", "command": "other-tool start"},
            {"type": "command", "command": CMD}
        ]}]}});
        fs::write(&path, shared.to_string()).unwrap();
        install_claude_hook(home, CMD).unwrap();
        assert_eq!(
            settings(home)["hooks"]["SessionStart"]
                .as_array()
                .unwrap()
                .len(),
            1,
            "no second entry when ours shares a group"
        );
        remove_claude_hook(home, CMD).unwrap();
        assert_eq!(
            settings(home),
            json!({"hooks": {"SessionStart": [{"matcher": "", "hooks": [
                {"type": "command", "command": "other-tool start"}
            ]}]}})
        );
    }

    #[test]
    fn invalid_json_is_refused_without_writing() {
        let tmp = TempDir::new().unwrap();
        let home = tmp.path();
        let path = claude_settings_path(home);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        for bad in ["{\"model\": ", "[1, 2]"] {
            fs::write(&path, bad).unwrap();
            assert!(install_claude_hook(home, CMD).is_err());
            assert!(remove_claude_hook(home, CMD).is_err());
            assert_eq!(fs::read_to_string(&path).unwrap(), bad);
            let st = claude_hook_status(home, CMD);
            assert!(!st.installed && st.error.is_some());
        }
    }
}
