//! Multi-harness Focus hook installer/remover/status for:
//! - Claude Code (`~/.claude/settings.json` -> `hooks.UserPromptSubmit`)
//! - Codex (`~/.codex/hooks.json` -> `hooks.UserPromptSubmit`)
//! - Antigravity (`~/.gemini/config/hooks.json` -> `"thatthing-focus".PreInvocation`)
//!
//! Every writer preserves all unrelated keys and hooks, validates JSON before touching disk,
//! follows symlinks cleanly, and removes empty containers only when it emptied them itself.

use crate::adapters::harness_detected;
use crate::claude_hook::shell_quote;
use crate::fs_util::{SymlinkPolicy, atomic_write};
use anyhow::{Context, Result, bail};
use serde_json::{Map, Value, json};
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use thatthing_protocol::{FocusHookTargetStatus, HarnessId};

pub const FOCUS_HOOK_MARKER: &str = " focus-hook ";
const FOCUS_HOOK_TIMEOUT_SECS: u64 = 5;
const ANTIGRAVITY_HOOK_KEY: &str = "thatthing-focus";

const FOCUS_HARNESSES: [HarnessId; 3] = [
    HarnessId::ClaudeCode,
    HarnessId::Codex,
    HarnessId::Antigravity,
];

pub fn focus_hook_command(bin: &str, vault: &str, harness: &HarnessId) -> Option<String> {
    let (h_slug, event) = match harness {
        HarnessId::ClaudeCode => ("claude", "user-prompt-submit"),
        HarnessId::Codex => ("codex", "user-prompt-submit"),
        HarnessId::Antigravity => ("antigravity", "pre-invocation"),
        _ => return None,
    };
    Some(format!(
        "{} --vault {}{FOCUS_HOOK_MARKER}{h_slug} {event}",
        shell_quote(bin),
        shell_quote(vault)
    ))
}

pub fn focus_hook_settings_path(home: &Path, harness: &HarnessId) -> Option<PathBuf> {
    match harness {
        HarnessId::ClaudeCode => Some(home.join(".claude").join("settings.json")),
        HarnessId::Codex => Some(home.join(".codex").join("hooks.json")),
        HarnessId::Antigravity => Some(home.join(".gemini").join("config").join("hooks.json")),
        _ => None,
    }
}

pub fn parse_focus_hook_harnesses(slugs: &[String]) -> Result<Vec<HarnessId>> {
    slugs
        .iter()
        .map(|s| {
            let h = HarnessId::parse(s);
            if FOCUS_HARNESSES.contains(&h) {
                Ok(h)
            } else {
                bail!("focus hooks support claude-code, codex, and antigravity (got `{s}`)")
            }
        })
        .collect()
}

fn read_json_object(path: &Path) -> Result<Option<Value>> {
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

fn write_json_object(path: &Path, root: &Value) -> Result<()> {
    let mut text = serde_json::to_string_pretty(root)?;
    text.push('\n');
    atomic_write(path, text.as_bytes(), None, SymlinkPolicy::Follow)
}

fn is_our_focus_hook(hook: &Value) -> bool {
    hook.get("command")
        .and_then(Value::as_str)
        .is_some_and(|c| c.contains(FOCUS_HOOK_MARKER))
}

fn object_entry<'a>(
    root: &'a mut Value,
    key: &str,
    label: &str,
) -> Result<&'a mut Map<String, Value>> {
    root.as_object_mut()
        .with_context(|| format!("{label} must be a JSON object"))?
        .entry(key)
        .or_insert_with(|| json!({}))
        .as_object_mut()
        .with_context(|| format!("{key} in {label} must be an object"))
}

fn is_installed_in_root(harness: &HarnessId, root: &Value) -> bool {
    match harness {
        HarnessId::ClaudeCode | HarnessId::Codex => root
            .pointer("/hooks/UserPromptSubmit")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|g| g.get("hooks").and_then(Value::as_array))
            .flatten()
            .any(is_our_focus_hook),
        HarnessId::Antigravity => root
            .get(ANTIGRAVITY_HOOK_KEY)
            .and_then(|entry| entry.get("PreInvocation"))
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .any(is_our_focus_hook),
        _ => false,
    }
}

pub fn focus_hooks_status(home: &Path, bin: &str, vault: &str) -> Vec<FocusHookTargetStatus> {
    FOCUS_HARNESSES
        .iter()
        .map(|h| status_one(home, bin, vault, h))
        .collect()
}

fn status_one(home: &Path, bin: &str, vault: &str, harness: &HarnessId) -> FocusHookTargetStatus {
    let path = focus_hook_settings_path(home, harness).expect("builtin focus harness");
    let command = focus_hook_command(bin, vault, harness).expect("builtin focus harness");
    let detected = harness_detected(home, harness);
    match read_json_object(&path) {
        Ok(root) => FocusHookTargetStatus {
            harness: harness.as_str().to_string(),
            display_name: harness.display_name().to_string(),
            detected,
            installed: root
                .as_ref()
                .is_some_and(|r| is_installed_in_root(harness, r)),
            settings_file: path.to_string_lossy().to_string(),
            command,
            error: None,
        },
        Err(e) => FocusHookTargetStatus {
            harness: harness.as_str().to_string(),
            display_name: harness.display_name().to_string(),
            detected,
            installed: false,
            settings_file: path.to_string_lossy().to_string(),
            command,
            error: Some(format!("{e:#}")),
        },
    }
}

pub fn install_focus_hooks(
    home: &Path,
    bin: &str,
    vault: &str,
    harnesses: &[HarnessId],
) -> Vec<FocusHookTargetStatus> {
    change_focus_hooks(home, bin, vault, harnesses, true)
}

pub fn remove_focus_hooks(
    home: &Path,
    bin: &str,
    vault: &str,
    harnesses: &[HarnessId],
) -> Vec<FocusHookTargetStatus> {
    change_focus_hooks(home, bin, vault, harnesses, false)
}

fn change_focus_hooks(
    home: &Path,
    bin: &str,
    vault: &str,
    harnesses: &[HarnessId],
    install: bool,
) -> Vec<FocusHookTargetStatus> {
    let mut errors = Vec::new();
    for h in &FOCUS_HARNESSES {
        let chosen = if harnesses.is_empty() {
            !install || harness_detected(home, h)
        } else {
            harnesses.contains(h)
        };
        if !chosen {
            continue;
        }
        let path = focus_hook_settings_path(home, h).expect("builtin focus harness");
        let cmd = focus_hook_command(bin, vault, h).expect("builtin focus harness");
        let res = if install {
            install_one(h, &path, &cmd)
        } else {
            remove_one(h, &path)
        };
        if let Err(e) = res {
            errors.push((h.as_str().to_string(), format!("{e:#}")));
        }
    }
    let mut out = focus_hooks_status(home, bin, vault);
    for (slug, err) in errors {
        if let Some(t) = out.iter_mut().find(|t| t.harness == slug) {
            t.error = Some(err);
        }
    }
    out
}

fn install_one(harness: &HarnessId, path: &Path, command: &str) -> Result<()> {
    let existing = read_json_object(path)?;
    let mut root = existing.clone().unwrap_or_else(|| json!({}));
    match harness {
        HarnessId::ClaudeCode | HarnessId::Codex => {
            let hooks = object_entry(&mut root, "hooks", &path.display().to_string())?;
            let groups = hooks
                .entry("UserPromptSubmit")
                .or_insert_with(|| json!([]))
                .as_array_mut()
                .context("hooks.UserPromptSubmit must be an array")?;
            let mut found = false;
            for group in groups.iter_mut() {
                let Some(list) = group.get_mut("hooks").and_then(Value::as_array_mut) else {
                    continue;
                };
                for hook in list.iter_mut().filter(|h| is_our_focus_hook(h)) {
                    found = true;
                    hook["command"] = json!(command);
                    if hook.get("type").is_none() {
                        hook["type"] = json!("command");
                    }
                    if hook.get("timeout").is_none() {
                        hook["timeout"] = json!(FOCUS_HOOK_TIMEOUT_SECS);
                    }
                }
            }
            if !found {
                let entry = if matches!(harness, HarnessId::ClaudeCode) {
                    json!({
                        "matcher": "",
                        "hooks": [{"type": "command", "command": command, "timeout": FOCUS_HOOK_TIMEOUT_SECS}]
                    })
                } else {
                    json!({
                        "hooks": [{"type": "command", "command": command, "timeout": FOCUS_HOOK_TIMEOUT_SECS}]
                    })
                };
                groups.push(entry);
            }
        }
        HarnessId::Antigravity => {
            let obj = root
                .as_object_mut()
                .context("Antigravity hooks.json must be a JSON object")?;
            obj.insert(
                ANTIGRAVITY_HOOK_KEY.into(),
                json!({
                    "PreInvocation": [
                        {
                            "type": "command",
                            "command": command,
                            "timeout": FOCUS_HOOK_TIMEOUT_SECS
                        }
                    ]
                }),
            );
        }
        _ => bail!("unsupported focus hook harness"),
    }
    if existing.as_ref() != Some(&root) {
        write_json_object(path, &root)?;
    }
    Ok(())
}

fn remove_one(harness: &HarnessId, path: &Path) -> Result<()> {
    let Some(mut root) = read_json_object(path)? else {
        return Ok(());
    };
    let mut changed = false;
    match harness {
        HarnessId::ClaudeCode | HarnessId::Codex => {
            if let Some(hooks) = root.get_mut("hooks").and_then(Value::as_object_mut) {
                if let Some(groups) = hooks
                    .get_mut("UserPromptSubmit")
                    .and_then(Value::as_array_mut)
                {
                    groups.retain_mut(|group| {
                        let Some(list) = group.get_mut("hooks").and_then(Value::as_array_mut)
                        else {
                            return true;
                        };
                        let before = list.len();
                        list.retain(|h| !is_our_focus_hook(h));
                        if list.len() == before {
                            return true;
                        }
                        changed = true;
                        !list.is_empty()
                    });
                    if changed && groups.is_empty() {
                        hooks.remove("UserPromptSubmit");
                    }
                }
                if changed && hooks.is_empty() {
                    root.as_object_mut().map(|r| r.remove("hooks"));
                }
            }
        }
        HarnessId::Antigravity => {
            if let Some(obj) = root.as_object_mut()
                && obj.remove(ANTIGRAVITY_HOOK_KEY).is_some()
            {
                changed = true;
            }
        }
        _ => {}
    }
    if changed {
        write_json_object(path, &root)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn install_and_remove_preserves_existing_hooks_across_all_three_harnesses() {
        let tmp = TempDir::new().unwrap();
        let home = tmp.path();
        fs::create_dir_all(home.join(".claude")).unwrap();
        fs::create_dir_all(home.join(".codex")).unwrap();
        fs::create_dir_all(home.join(".gemini/config")).unwrap();

        let claude_orig = json!({
            "hooks": {
                "SessionStart": [{"matcher": "", "hooks": [{"type": "command", "command": "thing context --hook session-start"}]}]
            }
        });
        let codex_orig = json!({
            "hooks": {
                "Stop": [{"hooks": [{"type": "command", "command": "orca-stop"}]}]
            }
        });
        let agy_orig = json!({
            "orca-status": {
                "PreInvocation": [{"type": "command", "command": "orca-pre"}]
            }
        });
        fs::write(home.join(".claude/settings.json"), claude_orig.to_string()).unwrap();
        fs::write(home.join(".codex/hooks.json"), codex_orig.to_string()).unwrap();
        fs::write(home.join(".gemini/config/hooks.json"), agy_orig.to_string()).unwrap();

        let installed = install_focus_hooks(home, "/bin/thing", "/vault", &[]);
        assert!(installed.iter().all(|s| s.installed && s.error.is_none()));

        // Idempotent second install
        let again = install_focus_hooks(home, "/bin/thing", "/vault", &[]);
        assert!(again.iter().all(|s| s.installed && s.error.is_none()));

        // Verify existing hooks survived
        let claude_after: Value =
            serde_json::from_str(&fs::read_to_string(home.join(".claude/settings.json")).unwrap())
                .unwrap();
        assert_eq!(
            claude_after["hooks"]["SessionStart"],
            claude_orig["hooks"]["SessionStart"]
        );
        assert_eq!(
            claude_after["hooks"]["UserPromptSubmit"]
                .as_array()
                .unwrap()
                .len(),
            1
        );

        let agy_after: Value = serde_json::from_str(
            &fs::read_to_string(home.join(".gemini/config/hooks.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(agy_after["orca-status"], agy_orig["orca-status"]);
        assert!(agy_after.get("thatthing-focus").is_some());

        // Remove restores original JSON cleanly
        let removed = remove_focus_hooks(home, "/bin/thing", "/vault", &[]);
        assert!(removed.iter().all(|s| !s.installed && s.error.is_none()));
        assert_eq!(
            serde_json::from_str::<Value>(
                &fs::read_to_string(home.join(".claude/settings.json")).unwrap()
            )
            .unwrap(),
            claude_orig
        );
        assert_eq!(
            serde_json::from_str::<Value>(
                &fs::read_to_string(home.join(".codex/hooks.json")).unwrap()
            )
            .unwrap(),
            codex_orig
        );
        assert_eq!(
            serde_json::from_str::<Value>(
                &fs::read_to_string(home.join(".gemini/config/hooks.json")).unwrap()
            )
            .unwrap(),
            agy_orig
        );
    }
}
