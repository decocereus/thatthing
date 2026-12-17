use crate::fs_util::{SymlinkPolicy, atomic_write};
use crate::legacy::{LEGACY_BINARY_NAME, LEGACY_MCP_SERVER_NAME};
use crate::secrets::scrub_mcp_server;
use anyhow::{Context, Result, bail};
use chrono::Utc;
use serde::{Deserialize, Serialize};
use serde_json::Value as JsonValue;
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use thatthing_protocol::{HarnessId, HarnessReport, McpServerDef, McpTransport, ScanReport};

pub use thatthing_protocol::McpRegistration;

/// The name That Thing registers its MCP server under in each app's config.
pub const MCP_SERVER_NAME: &str = "thatthing";
/// The CLI binary that serves MCP over stdio.
pub const BINARY_NAME: &str = "thing";

/// Whether `def` runs That Thing's stdio MCP server: the `thing` binary (or its name from
/// before the rename) with the `mcp` subcommand. Other entries, including HTTP ones, are the
/// user's and are never rewritten or removed under a legacy name.
pub fn launches_our_server(def: &McpServerDef) -> bool {
    let McpTransport::Stdio { command, args, .. } = &def.transport else {
        return false;
    };
    let bin = Path::new(command)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or_default();
    matches!(bin, BINARY_NAME | LEGACY_BINARY_NAME) && args.iter().any(|a| a == "mcp")
}

/// Whether an entry named `def.name` counts as That Thing's server: every entry under
/// [`MCP_SERVER_NAME`], and an entry under the pre-rename name only when it launches ours.
fn is_our_entry(def: &McpServerDef) -> bool {
    def.name == MCP_SERVER_NAME || (def.name == LEGACY_MCP_SERVER_NAME && launches_our_server(def))
}

/// Whether the config at `path` has a pre-rename entry that launches our server, so
/// registering or disconnecting may remove it.
fn has_our_legacy_entry(path: &Path, format: &str) -> bool {
    path.exists()
        && parse_mcps(path, format).is_ok_and(|defs| {
            defs.iter()
                .any(|d| d.name == LEGACY_MCP_SERVER_NAME && launches_our_server(d))
        })
}

/// The apps whose MCP config already runs That Thing over stdio, under the current name or
/// the pre-rename one.
pub fn harnesses_running_our_server(home: &Path) -> Vec<HarnessId> {
    builtin_adapters(home)
        .into_iter()
        .filter(|a| {
            a.mcp_path.exists()
                && parse_mcps(&a.mcp_path, a.mcp_format).is_ok_and(|defs| {
                    defs.iter()
                        .any(|d| is_our_entry(d) && launches_our_server(d))
                })
        })
        .map(|a| a.id)
        .collect()
}

#[derive(Debug, Clone)]
struct AdapterDef {
    id: HarnessId,
    display_name: String,
    root_dir: PathBuf,
    mcp_path: PathBuf,
    mcp_format: &'static str,
}

fn builtin_adapters(home: &Path) -> Vec<AdapterDef> {
    let claude_desktop_root = home
        .join("Library")
        .join("Application Support")
        .join("Claude");
    let windsurf_root = home.join(".codeium").join("windsurf");
    vec![
        AdapterDef {
            id: HarnessId::ClaudeDesktop,
            display_name: "Claude Desktop".into(),
            mcp_path: claude_desktop_root.join("claude_desktop_config.json"),
            root_dir: claude_desktop_root,
            mcp_format: "claude_json",
        },
        AdapterDef {
            id: HarnessId::Cursor,
            display_name: "Cursor".into(),
            root_dir: home.join(".cursor"),
            mcp_path: home.join(".cursor").join("mcp.json"),
            mcp_format: "claude_json",
        },
        AdapterDef {
            id: HarnessId::Windsurf,
            display_name: "Windsurf".into(),
            mcp_path: windsurf_root.join("mcp_config.json"),
            root_dir: windsurf_root,
            mcp_format: "claude_json",
        },
        AdapterDef {
            id: HarnessId::ClaudeCode,
            display_name: "Claude Code".into(),
            root_dir: home.join(".claude"),
            mcp_path: home.join(".claude.json"),
            mcp_format: "claude_json",
        },
        AdapterDef {
            id: HarnessId::Codex,
            display_name: "Codex".into(),
            root_dir: home.join(".codex"),
            mcp_path: home.join(".codex").join("config.toml"),
            mcp_format: "codex_toml",
        },
        AdapterDef {
            id: HarnessId::OpenCode,
            display_name: "OpenCode".into(),
            root_dir: home.join(".config").join("opencode"),
            mcp_path: home.join(".config").join("opencode").join("opencode.json"),
            mcp_format: "opencode_json",
        },
        AdapterDef {
            id: HarnessId::Antigravity,
            display_name: "Antigravity".into(),
            root_dir: home.join(".gemini"),
            mcp_path: home.join(".gemini").join("config").join("mcp_config.json"),
            mcp_format: "antigravity_json",
        },
    ]
}

/// Whether the app is installed under `home`: its config folder or MCP file exists.
/// The same test `scan_machine_with_home` and `register_mcp_all` use.
pub fn harness_detected(home: &Path, harness: &HarnessId) -> bool {
    builtin_adapters(home)
        .iter()
        .find(|a| &a.id == harness)
        .is_some_and(|a| a.root_dir.exists() || a.mcp_path.exists())
}

pub fn scan_machine() -> Result<ScanReport> {
    let home = dirs::home_dir().context("could not determine home directory")?;
    scan_machine_with_home(&home)
}

pub fn scan_machine_with_home(home: &Path) -> Result<ScanReport> {
    let adapters = builtin_adapters(home);
    let reports = adapters.iter().map(scan_adapter).collect();
    Ok(ScanReport {
        scanned_at: Utc::now(),
        harnesses: reports,
    })
}

fn scan_adapter(adapter: &AdapterDef) -> HarnessReport {
    let detected = adapter.root_dir.exists() || adapter.mcp_path.exists();
    let mut warnings = Vec::new();

    let mcps = if adapter.mcp_path.exists() {
        match parse_mcps(&adapter.mcp_path, adapter.mcp_format) {
            Ok(list) => list,
            Err(e) => {
                warnings.push(format!(
                    "failed to parse MCPs from {}: {e}",
                    adapter.mcp_path.display()
                ));
                Vec::new()
            }
        }
    } else {
        Vec::new()
    };

    let connected = mcps.iter().any(is_our_entry);

    HarnessReport {
        id: adapter.id.clone(),
        display_name: adapter.display_name.clone(),
        detected,
        root_dir: adapter.root_dir.to_string_lossy().to_string(),
        mcps,
        warnings,
        connected,
    }
}

fn parse_mcps(path: &Path, format: &str) -> Result<Vec<McpServerDef>> {
    let raw = fs::read_to_string(path)?;
    let source_file = Some(path.to_string_lossy().to_string());
    let mut defs = Vec::new();

    match format {
        "claude_json" | "antigravity_json" => {
            let root: JsonValue = serde_json::from_str(&raw)?;
            if let Some(servers) = root.get("mcpServers").and_then(|v| v.as_object()) {
                for (name, cfg) in servers {
                    if let Some(def) = parse_json_mcp_entry(name, cfg, source_file.clone()) {
                        defs.push(scrub_mcp_server(def));
                    }
                }
            }
        }
        "opencode_json" => {
            let root: JsonValue = serde_json::from_str(&raw)?;
            if let Some(servers) = root.get("mcp").and_then(|v| v.as_object()) {
                for (name, cfg) in servers {
                    if let Some(def) = parse_opencode_mcp_entry(name, cfg, source_file.clone()) {
                        defs.push(scrub_mcp_server(def));
                    }
                }
            }
        }
        "codex_toml" => {
            let root: toml::Value = toml::from_str(&raw)?;
            if let Some(servers) = root.get("mcp_servers").and_then(|v| v.as_table()) {
                for (name, cfg) in servers {
                    if let Some(def) = parse_codex_mcp_entry(name, cfg, source_file.clone()) {
                        defs.push(scrub_mcp_server(def));
                    }
                }
            }
        }
        _ => {}
    }

    defs.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(defs)
}

fn json_str_map(val: Option<&JsonValue>) -> BTreeMap<String, String> {
    val.and_then(|v| v.as_object())
        .map(|obj| {
            obj.iter()
                .filter_map(|(k, v)| v.as_str().map(|s| (k.clone(), s.to_string())))
                .collect()
        })
        .unwrap_or_default()
}

fn parse_json_mcp_entry(
    name: &str,
    cfg: &JsonValue,
    source_file: Option<String>,
) -> Option<McpServerDef> {
    let enabled = cfg
        .get("disabled")
        .and_then(|v| v.as_bool())
        .map(|d| !d)
        .unwrap_or(true);
    if let Some(url) = cfg
        .get("url")
        .or_else(|| cfg.get("serverUrl"))
        .and_then(|v| v.as_str())
    {
        return Some(McpServerDef {
            name: name.to_string(),
            transport: McpTransport::Http {
                url: url.to_string(),
                headers: json_str_map(cfg.get("headers")),
            },
            enabled,
            source_file,
            scrubbed_secrets: Vec::new(),
        });
    }
    if let Some(command) = cfg.get("command").and_then(|v| v.as_str()) {
        let args = cfg
            .get("args")
            .and_then(|v| v.as_array())
            .map(|a| {
                a.iter()
                    .filter_map(|v| v.as_str().map(|s| s.to_string()))
                    .collect()
            })
            .unwrap_or_default();
        let cwd = cfg
            .get("cwd")
            .and_then(|v| v.as_str())
            .map(|s| s.to_string());
        return Some(McpServerDef {
            name: name.to_string(),
            transport: McpTransport::Stdio {
                command: command.to_string(),
                args,
                cwd,
                env: json_str_map(cfg.get("env")),
            },
            enabled,
            source_file,
            scrubbed_secrets: Vec::new(),
        });
    }
    None
}

fn parse_opencode_mcp_entry(
    name: &str,
    cfg: &JsonValue,
    source_file: Option<String>,
) -> Option<McpServerDef> {
    let enabled = cfg.get("enabled").and_then(|v| v.as_bool()).unwrap_or(true);
    if let Some(url) = cfg.get("url").and_then(|v| v.as_str()) {
        return Some(McpServerDef {
            name: name.to_string(),
            transport: McpTransport::Http {
                url: url.to_string(),
                headers: json_str_map(cfg.get("headers")),
            },
            enabled,
            source_file,
            scrubbed_secrets: Vec::new(),
        });
    }
    if let Some(cmd_arr) = cfg.get("command").and_then(|v| v.as_array()) {
        let mut parts: Vec<String> = cmd_arr
            .iter()
            .filter_map(|v| v.as_str().map(|s| s.to_string()))
            .collect();
        if !parts.is_empty() {
            let command = parts.remove(0);
            return Some(McpServerDef {
                name: name.to_string(),
                transport: McpTransport::Stdio {
                    command,
                    args: parts,
                    cwd: None,
                    env: json_str_map(cfg.get("environment").or_else(|| cfg.get("env"))),
                },
                enabled,
                source_file,
                scrubbed_secrets: Vec::new(),
            });
        }
    }
    None
}

fn parse_codex_mcp_entry(
    name: &str,
    cfg: &toml::Value,
    source_file: Option<String>,
) -> Option<McpServerDef> {
    let tbl = cfg.as_table()?;
    let enabled = tbl.get("enabled").and_then(|v| v.as_bool()).unwrap_or(true);
    if let Some(url) = tbl.get("url").and_then(|v| v.as_str()) {
        let headers = tbl
            .get("http_headers")
            .or_else(|| tbl.get("headers"))
            .and_then(|v| v.as_table())
            .map(|t| {
                t.iter()
                    .filter_map(|(k, v)| v.as_str().map(|s| (k.clone(), s.to_string())))
                    .collect()
            })
            .unwrap_or_default();
        return Some(McpServerDef {
            name: name.to_string(),
            transport: McpTransport::Http {
                url: url.to_string(),
                headers,
            },
            enabled,
            source_file,
            scrubbed_secrets: Vec::new(),
        });
    }
    if let Some(command) = tbl.get("command").and_then(|v| v.as_str()) {
        let args = tbl
            .get("args")
            .and_then(|v| v.as_array())
            .map(|a| {
                a.iter()
                    .filter_map(|v| v.as_str().map(|s| s.to_string()))
                    .collect()
            })
            .unwrap_or_default();
        let cwd = tbl
            .get("cwd")
            .and_then(|v| v.as_str())
            .map(|s| s.to_string());
        let env = tbl
            .get("env")
            .and_then(|v| v.as_table())
            .map(|t| {
                t.iter()
                    .filter_map(|(k, v)| v.as_str().map(|s| (k.clone(), s.to_string())))
                    .collect()
            })
            .unwrap_or_default();
        return Some(McpServerDef {
            name: name.to_string(),
            transport: McpTransport::Stdio {
                command: command.to_string(),
                args,
                cwd,
                env,
            },
            enabled,
            source_file,
            scrubbed_secrets: Vec::new(),
        });
    }
    None
}

pub fn register_mcp(
    home: &Path,
    harness: &HarnessId,
    thing_bin: &str,
    vault_dir: &str,
) -> Result<PathBuf> {
    let adapter = builtin_adapters(home)
        .into_iter()
        .find(|a| &a.id == harness)
        .with_context(|| format!("unknown harness {}", harness))?;
    register_adapter_mcp(&adapter, thing_bin, vault_dir)
}

fn register_adapter_mcp(adapter: &AdapterDef, thing_bin: &str, vault_dir: &str) -> Result<PathBuf> {
    let mcp_path = &adapter.mcp_path;
    let profile = adapter.id.as_str();
    let drop_legacy = has_our_legacy_entry(mcp_path, adapter.mcp_format);

    match adapter.mcp_format {
        "claude_json" | "antigravity_json" => {
            let mut root = read_json_config(mcp_path)?;
            let servers = root
                .as_object_mut()
                .context("MCP JSON root must be an object")?
                .entry("mcpServers")
                .or_insert_with(|| serde_json::json!({}));
            let servers = servers
                .as_object_mut()
                .context("mcpServers must be an object")?;
            if drop_legacy {
                servers.remove(LEGACY_MCP_SERVER_NAME);
            }
            servers.insert(
                MCP_SERVER_NAME.into(),
                serde_json::json!({
                    "command": thing_bin,
                    "args": ["--vault", vault_dir, "mcp", "--profile", profile]
                }),
            );
            atomic_write(
                mcp_path,
                serde_json::to_string_pretty(&root)?.as_bytes(),
                None,
                SymlinkPolicy::Follow,
            )?;
        }
        "opencode_json" => {
            let mut root = read_json_config(mcp_path)?;
            let servers = root
                .as_object_mut()
                .context("OpenCode JSON root must be an object")?
                .entry("mcp")
                .or_insert_with(|| serde_json::json!({}));
            let servers = servers.as_object_mut().context("mcp must be an object")?;
            if drop_legacy {
                servers.remove(LEGACY_MCP_SERVER_NAME);
            }
            servers.insert(
                MCP_SERVER_NAME.into(),
                serde_json::json!({
                    "type": "local",
                    "command": [thing_bin, "--vault", vault_dir, "mcp", "--profile", profile],
                    "enabled": true
                }),
            );
            atomic_write(
                mcp_path,
                serde_json::to_string_pretty(&root)?.as_bytes(),
                None,
                SymlinkPolicy::Follow,
            )?;
        }
        "codex_toml" => {
            let raw = if mcp_path.exists() {
                fs::read_to_string(mcp_path)?
            } else {
                String::new()
            };
            let mut doc = raw.parse::<toml_edit::DocumentMut>()?;
            if !doc.contains_key("mcp_servers") {
                doc["mcp_servers"] = toml_edit::table();
            }
            let servers = doc
                .get_mut("mcp_servers")
                .and_then(toml_edit::Item::as_table_like_mut)
                .context("mcp_servers in Codex config must be a table")?;
            let mut entry = toml_edit::Table::new();
            entry["command"] = toml_edit::value(thing_bin);
            let mut args = toml_edit::Array::new();
            args.push("--vault");
            args.push(vault_dir);
            args.push("mcp");
            args.push("--profile");
            args.push(profile);
            entry["args"] = toml_edit::value(args);
            if drop_legacy {
                servers.remove(LEGACY_MCP_SERVER_NAME);
            }
            servers.insert(MCP_SERVER_NAME, toml_edit::Item::Table(entry));
            atomic_write(
                mcp_path,
                doc.to_string().as_bytes(),
                None,
                SymlinkPolicy::Follow,
            )?;
        }
        other => bail!("unsupported MCP format: {other}"),
    }

    Ok(mcp_path.clone())
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct McpUnregistration {
    pub harness: HarnessId,
    pub display_name: String,
    pub file: String,
    pub removed: bool,
}

pub fn unregister_mcp(home: &Path, harness: &HarnessId) -> Result<McpUnregistration> {
    let adapter = builtin_adapters(home)
        .into_iter()
        .find(|a| &a.id == harness)
        .with_context(|| format!("unknown harness {}", harness))?;
    let removed = if adapter.mcp_path.exists() {
        remove_mcp_entry(&adapter.mcp_path, adapter.mcp_format)?
    } else {
        false
    };
    Ok(McpUnregistration {
        harness: adapter.id,
        display_name: adapter.display_name,
        file: adapter.mcp_path.to_string_lossy().to_string(),
        removed,
    })
}

fn remove_mcp_entry(path: &Path, format: &str) -> Result<bool> {
    let drop_legacy = has_our_legacy_entry(path, format);
    match format {
        "claude_json" | "antigravity_json" | "opencode_json" => {
            let key = if format == "opencode_json" {
                "mcp"
            } else {
                "mcpServers"
            };
            let mut root = read_json_config(path)?;
            let removed = root
                .get_mut(key)
                .and_then(JsonValue::as_object_mut)
                .is_some_and(|servers| {
                    servers.remove(MCP_SERVER_NAME).is_some()
                        | (drop_legacy && servers.remove(LEGACY_MCP_SERVER_NAME).is_some())
                });
            if removed {
                atomic_write(
                    path,
                    serde_json::to_string_pretty(&root)?.as_bytes(),
                    None,
                    SymlinkPolicy::Follow,
                )?;
            }
            Ok(removed)
        }
        "codex_toml" => {
            let raw = fs::read_to_string(path)
                .with_context(|| format!("failed to read {}", path.display()))?;
            let mut doc = raw
                .parse::<toml_edit::DocumentMut>()
                .with_context(|| format!("{} is not valid TOML", path.display()))?;
            let removed = doc
                .get_mut("mcp_servers")
                .and_then(toml_edit::Item::as_table_like_mut)
                .is_some_and(|servers| {
                    servers.remove(MCP_SERVER_NAME).is_some()
                        | (drop_legacy && servers.remove(LEGACY_MCP_SERVER_NAME).is_some())
                });
            if removed {
                atomic_write(
                    path,
                    doc.to_string().as_bytes(),
                    None,
                    SymlinkPolicy::Follow,
                )?;
            }
            Ok(removed)
        }
        other => bail!("unsupported MCP format: {other}"),
    }
}

fn read_json_config(path: &Path) -> Result<JsonValue> {
    if !path.exists() {
        return Ok(serde_json::json!({}));
    }
    let raw =
        fs::read_to_string(path).with_context(|| format!("failed to read {}", path.display()))?;
    if raw.trim().is_empty() {
        return Ok(serde_json::json!({}));
    }
    serde_json::from_str(&raw).with_context(|| format!("{} is not valid JSON", path.display()))
}

pub fn register_mcp_all(home: &Path, thing_bin: &str, vault_dir: &str) -> Vec<McpRegistration> {
    builtin_adapters(home)
        .into_iter()
        .filter(|a| a.root_dir.exists() || a.mcp_path.exists())
        .map(|a| match register_adapter_mcp(&a, thing_bin, vault_dir) {
            Ok(p) => McpRegistration {
                harness: a.id.clone(),
                display_name: a.display_name.clone(),
                file: Some(p.to_string_lossy().to_string()),
                error: None,
            },
            Err(e) => McpRegistration {
                harness: a.id.clone(),
                display_name: a.display_name.clone(),
                file: None,
                error: Some(format!("{e:#}")),
            },
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::init_vault;
    use tempfile::TempDir;

    #[test]
    fn scans_harnesses_and_scrubs_mcp_secrets() {
        let tmp = TempDir::new().unwrap();
        let home = tmp.path();

        fs::create_dir_all(home.join(".claude")).unwrap();
        fs::write(
            home.join(".claude.json"),
            r#"{"mcpServers":{"linear":{"type":"http","url":"https://mcp.linear.app","headers":{"Authorization":"Bearer sk-test"}}}}"#,
        )
        .unwrap();

        fs::create_dir_all(home.join(".codex")).unwrap();
        fs::write(
            home.join(".codex/config.toml"),
            "[mcp_servers.node_repl]\ncommand = \"node\"\n",
        )
        .unwrap();

        let report = scan_machine_with_home(home).unwrap();
        let claude = report
            .harnesses
            .iter()
            .find(|h| h.id == HarnessId::ClaudeCode)
            .unwrap();
        assert!(claude.detected);
        assert!(!claude.connected);
        assert_eq!(claude.mcps.len(), 1);
        assert_eq!(claude.mcps[0].scrubbed_secrets, vec!["Authorization"]);

        let codex = report
            .harnesses
            .iter()
            .find(|h| h.id == HarnessId::Codex)
            .unwrap();
        assert!(codex.detected);
        assert_eq!(codex.mcps.len(), 1);
    }

    #[test]
    fn register_mcp_across_all_builtin_harnesses() {
        let tmp = TempDir::new().unwrap();
        let home = tmp.path();
        let vault = init_vault(home.join("ThatThing")).unwrap();

        for h in HarnessId::builtins() {
            let written = register_mcp(home, h, "/usr/local/bin/thing", &vault.vault_dir).unwrap();
            assert!(written.exists());
        }

        let report = scan_machine_with_home(home).unwrap();
        for h in report.harnesses {
            assert!(
                h.mcps.iter().any(|m| m.name == "thatthing"),
                "That Thing MCP missing in {}",
                h.display_name
            );
            assert!(h.connected, "{} not marked connected", h.display_name);
            assert!(h.detected);
        }
    }

    #[test]
    fn unregister_removes_only_our_entries_from_json_and_codex_toml() {
        let tmp = TempDir::new().unwrap();
        let home = tmp.path();
        let vault = init_vault(home.join("ThatThing")).unwrap();

        fs::create_dir_all(home.join(".cursor")).unwrap();
        fs::write(
            home.join(".cursor/mcp.json"),
            r#"{"mcpServers":{"github":{"command":"gh-mcp"}},"other":1}"#,
        )
        .unwrap();
        register_mcp(home, &HarnessId::Cursor, "/bin/thing", &vault.vault_dir).unwrap();
        let read = |p: &str| -> JsonValue {
            serde_json::from_str(&fs::read_to_string(home.join(p)).unwrap()).unwrap()
        };
        assert!(read(".cursor/mcp.json")["mcpServers"]["thatthing"].is_object());
        let out = unregister_mcp(home, &HarnessId::Cursor).unwrap();
        assert!(out.removed);
        assert_eq!(out.display_name, "Cursor");
        let cursor = read(".cursor/mcp.json");
        assert!(cursor["mcpServers"].get("thatthing").is_none());
        assert_eq!(cursor["mcpServers"]["github"]["command"], "gh-mcp");
        assert_eq!(cursor["other"], 1);
        let before = fs::read_to_string(home.join(".cursor/mcp.json")).unwrap();
        assert!(!unregister_mcp(home, &HarnessId::Cursor).unwrap().removed);
        assert_eq!(
            fs::read_to_string(home.join(".cursor/mcp.json")).unwrap(),
            before
        );

        fs::create_dir_all(home.join(".config/opencode")).unwrap();
        fs::write(
            home.join(".config/opencode/opencode.json"),
            r#"{"mcp":{"linear":{"type":"remote"}},"theme":"x"}"#,
        )
        .unwrap();
        register_mcp(home, &HarnessId::OpenCode, "/bin/thing", &vault.vault_dir).unwrap();
        assert_eq!(
            read(".config/opencode/opencode.json")["mcp"]["thatthing"]["command"][5],
            "opencode"
        );
        assert!(unregister_mcp(home, &HarnessId::OpenCode).unwrap().removed);
        let oc = read(".config/opencode/opencode.json");
        assert!(oc["mcp"].get("thatthing").is_none());
        assert_eq!(
            (oc["mcp"]["linear"]["type"].as_str(), oc["theme"].as_str()),
            (Some("remote"), Some("x"))
        );

        fs::create_dir_all(home.join(".codex")).unwrap();
        let original = "# my codex config\nmodel = \"o4\"\n\n[mcp_servers.node_repl]\ncommand = \"node\" # keep me\n";
        fs::write(home.join(".codex/config.toml"), original).unwrap();
        register_mcp(home, &HarnessId::Codex, "/bin/thing", &vault.vault_dir).unwrap();
        let registered = fs::read_to_string(home.join(".codex/config.toml")).unwrap();
        assert!(registered.contains("[mcp_servers.thatthing]"));
        assert!(registered.contains(r#""--profile""#) && registered.contains(r#""codex""#));
        let out = unregister_mcp(home, &HarnessId::Codex).unwrap();
        assert!(out.removed);
        assert!(out.file.ends_with("config.toml"));
        assert_eq!(
            fs::read_to_string(home.join(".codex/config.toml")).unwrap(),
            original
        );
        assert!(!unregister_mcp(home, &HarnessId::Codex).unwrap().removed);

        let windsurf = unregister_mcp(home, &HarnessId::Windsurf).unwrap();
        assert!(!windsurf.removed);
        assert!(!home.join(".codeium/windsurf/mcp_config.json").exists());
        for dir in [".cursor", ".codex", ".config/opencode"] {
            let stray = fs::read_dir(home.join(dir))
                .unwrap()
                .filter_map(|e| e.ok())
                .any(|e| {
                    e.file_name()
                        .to_string_lossy()
                        .starts_with(".thatthing-tmp-")
                });
            assert!(!stray, "temp file left in {dir}");
        }

        let report = scan_machine_with_home(home).unwrap();
        assert!(report.harnesses.iter().all(|h| !h.connected));
        assert!(unregister_mcp(home, &HarnessId::Custom("nope".into())).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn unregister_writes_through_a_symlinked_config() {
        let tmp = TempDir::new().unwrap();
        let home = tmp.path();
        fs::create_dir_all(home.join("dotfiles")).unwrap();
        fs::write(
            home.join("dotfiles/claude.json"),
            r#"{"mcpServers":{"thatthing":{"command":"x"},"a":{"command":"y"}}}"#,
        )
        .unwrap();
        std::os::unix::fs::symlink(home.join("dotfiles/claude.json"), home.join(".claude.json"))
            .unwrap();
        assert!(
            unregister_mcp(home, &HarnessId::ClaudeCode)
                .unwrap()
                .removed
        );
        assert!(
            fs::symlink_metadata(home.join(".claude.json"))
                .unwrap()
                .file_type()
                .is_symlink()
        );
        let v: JsonValue =
            serde_json::from_str(&fs::read_to_string(home.join("dotfiles/claude.json")).unwrap())
                .unwrap();
        assert!(v["mcpServers"].get("thatthing").is_none());
        assert_eq!(v["mcpServers"]["a"]["command"], "y");
    }

    #[test]
    fn register_all_targets_only_installed_harnesses_and_preserves_keys() {
        let tmp = TempDir::new().unwrap();
        let home = tmp.path();
        let vault = init_vault(home.join("ThatThing")).unwrap();

        fs::create_dir_all(home.join(".cursor")).unwrap();
        fs::write(
            home.join(".cursor/mcp.json"),
            r#"{"mcpServers":{"github":{"command":"gh-mcp"}},"other":1}"#,
        )
        .unwrap();
        fs::create_dir_all(home.join(".codeium/windsurf")).unwrap();
        fs::write(home.join(".codeium/windsurf/mcp_config.json"), "").unwrap();

        let results = register_mcp_all(home, "/bin/thing", &vault.vault_dir);
        let ids: Vec<HarnessId> = results.iter().map(|r| r.harness.clone()).collect();
        assert_eq!(ids, vec![HarnessId::Cursor, HarnessId::Windsurf]);
        assert!(results.iter().all(|r| r.error.is_none()));

        let cursor: JsonValue =
            serde_json::from_str(&fs::read_to_string(home.join(".cursor/mcp.json")).unwrap())
                .unwrap();
        assert_eq!(cursor["other"], 1);
        assert_eq!(cursor["mcpServers"]["github"]["command"], "gh-mcp");
        assert_eq!(cursor["mcpServers"]["thatthing"]["args"][2], "mcp");
        assert_eq!(cursor["mcpServers"]["thatthing"]["args"][3], "--profile");
        assert_eq!(cursor["mcpServers"]["thatthing"]["args"][4], "cursor");

        let report = scan_machine_with_home(home).unwrap();
        let claude_desktop = report
            .harnesses
            .iter()
            .find(|h| h.id == HarnessId::ClaudeDesktop)
            .unwrap();
        assert!(!claude_desktop.detected);
        assert!(!claude_desktop.connected);
    }
}
