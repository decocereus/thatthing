use crate::config::{expand_tilde, VaultPaths};
use crate::secrets::scrub_mcp_server;
use anyhow::{Context, Result};
use chrono::Utc;
use engram_crypto::blake3_hex;
use engram_protocol::{
    DetectedSourceMount, DiscoveredRules, DiscoveredSkill, DriftItem, EngramConfig, HarnessId,
    HarnessReport, LinkKind, McpServerDef, McpTransport, ScanReport,
};
use serde::{Deserialize, Serialize};
use serde_json::Value as JsonValue;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

/// Declarative custom adapter spec (can be dropped in `<vault>/adapters/<name>.toml`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CustomAdapterSpec {
    pub id: String,
    pub display_name: String,
    pub root_dir: String,
    pub rules_file: Option<String>,
    pub skills_dir: Option<String>,
    pub mcp_file: Option<String>,
    /// "claude_json" | "codex_toml" | "opencode_json" | "antigravity_json"
    #[serde(default = "default_mcp_format")]
    pub mcp_format: String,
    #[serde(default)]
    pub ignore_skills: Vec<String>,
}

fn default_mcp_format() -> String {
    "claude_json".to_string()
}

#[derive(Debug, Clone)]
struct AdapterDef {
    id: HarnessId,
    display_name: String,
    root_dir: PathBuf,
    rules_path: Option<PathBuf>,
    skills_dirs: Vec<PathBuf>,
    mcp_path: Option<PathBuf>,
    mcp_format: String,
    plugins_source: Option<PathBuf>,
    ignore_skills: Vec<String>,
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
            mcp_path: Some(claude_desktop_root.join("claude_desktop_config.json")),
            root_dir: claude_desktop_root,
            rules_path: None,
            skills_dirs: vec![],
            mcp_format: "claude_json".into(),
            plugins_source: None,
            ignore_skills: vec![],
        },
        AdapterDef {
            id: HarnessId::Cursor,
            display_name: "Cursor".into(),
            root_dir: home.join(".cursor"),
            rules_path: None,
            skills_dirs: vec![],
            mcp_path: Some(home.join(".cursor").join("mcp.json")),
            mcp_format: "claude_json".into(),
            plugins_source: None,
            ignore_skills: vec![],
        },
        AdapterDef {
            id: HarnessId::Windsurf,
            display_name: "Windsurf".into(),
            mcp_path: Some(windsurf_root.join("mcp_config.json")),
            root_dir: windsurf_root,
            rules_path: None,
            skills_dirs: vec![],
            mcp_format: "claude_json".into(),
            plugins_source: None,
            ignore_skills: vec![],
        },
        AdapterDef {
            id: HarnessId::ClaudeCode,
            display_name: "Claude Code".into(),
            root_dir: home.join(".claude"),
            rules_path: Some(home.join(".claude").join("CLAUDE.md")),
            skills_dirs: vec![home.join(".claude").join("skills")],
            mcp_path: Some(home.join(".claude.json")),
            mcp_format: "claude_json".into(),
            plugins_source: Some(home.join(".claude").join("settings.json")),
            ignore_skills: vec![],
        },
        AdapterDef {
            id: HarnessId::Codex,
            display_name: "Codex".into(),
            root_dir: home.join(".codex"),
            rules_path: Some(home.join(".codex").join("AGENTS.md")),
            skills_dirs: vec![home.join(".codex").join("skills")],
            mcp_path: Some(home.join(".codex").join("config.toml")),
            mcp_format: "codex_toml".into(),
            plugins_source: None,
            ignore_skills: vec![".system".into()],
        },
        AdapterDef {
            id: HarnessId::OpenCode,
            display_name: "OpenCode".into(),
            root_dir: home.join(".config").join("opencode"),
            rules_path: Some(home.join(".config").join("opencode").join("AGENTS.md")),
            skills_dirs: vec![
                home.join(".config").join("opencode").join("skill"),
                home.join(".config").join("opencode").join("skills"),
            ],
            mcp_path: Some(home.join(".config").join("opencode").join("opencode.json")),
            mcp_format: "opencode_json".into(),
            plugins_source: Some(home.join(".config").join("opencode").join("opencode.json")),
            ignore_skills: vec![],
        },
        AdapterDef {
            id: HarnessId::Antigravity,
            display_name: "Antigravity".into(),
            root_dir: home.join(".gemini"),
            rules_path: Some(home.join(".gemini").join("GEMINI.md")),
            skills_dirs: vec![
                home.join(".gemini").join("skills"),
                home.join(".gemini").join("config").join("skills"),
            ],
            mcp_path: Some(home.join(".gemini").join("config").join("mcp_config.json")),
            mcp_format: "antigravity_json".into(),
            plugins_source: None,
            ignore_skills: vec![],
        },
    ]
}

fn load_custom_adapters(paths: Option<&VaultPaths>) -> Vec<AdapterDef> {
    let Some(paths) = paths else {
        return Vec::new();
    };
    if !paths.adapters_dir.exists() {
        return Vec::new();
    }
    let mut out = Vec::new();
    if let Ok(entries) = fs::read_dir(&paths.adapters_dir) {
        for entry in entries.flatten() {
            let p = entry.path();
            if p.extension().and_then(|e| e.to_str()) != Some("toml") {
                continue;
            }
            if let Ok(raw) = fs::read_to_string(&p) {
                if let Ok(spec) = toml::from_str::<CustomAdapterSpec>(&raw) {
                    let root = expand_tilde(&spec.root_dir);
                    out.push(AdapterDef {
                        id: HarnessId::Custom(spec.id),
                        display_name: spec.display_name,
                        rules_path: spec.rules_file.map(|f| root.join(f)),
                        skills_dirs: spec
                            .skills_dir
                            .map(|d| vec![root.join(d)])
                            .unwrap_or_default(),
                        mcp_path: spec.mcp_file.map(|f| expand_tilde(&f)),
                        mcp_format: spec.mcp_format,
                        plugins_source: None,
                        ignore_skills: spec.ignore_skills,
                        root_dir: root,
                    });
                }
            }
        }
    }
    out
}

pub fn scan_machine(paths: Option<&VaultPaths>) -> Result<ScanReport> {
    let home = dirs::home_dir().context("could not determine home directory")?;
    scan_machine_with_home(&home, paths)
}

pub fn scan_machine_with_home(home: &Path, paths: Option<&VaultPaths>) -> Result<ScanReport> {
    let mut adapters = builtin_adapters(home);
    adapters.extend(load_custom_adapters(paths));

    let mut reports = Vec::new();
    let mut source_roots: BTreeMap<String, (BTreeSet<String>, BTreeSet<HarnessId>)> =
        BTreeMap::new();

    for adapter in &adapters {
        let report = scan_adapter(adapter, &mut source_roots);
        reports.push(report);
    }

    // Count shared ~/.agents/skills if present (e.g. `npx skills` store).
    let shared_agents_dir = home.join(".agents").join("skills");
    let shared_agents_skills_count = if shared_agents_dir.exists() {
        fs::read_dir(&shared_agents_dir)
            .map(|rd| {
                rd.flatten()
                    .filter(|e| !e.file_name().to_string_lossy().starts_with('.'))
                    .count()
            })
            .unwrap_or(0)
    } else {
        0
    };

    let detected_sources = source_roots
        .into_iter()
        .map(|(root, (skills, harnesses))| {
            let kind = if root.contains(".agents") {
                "agents_shared".into()
            } else if Path::new(&root).join(".git").exists() {
                "git_repo".into()
            } else {
                "local_dir".into()
            };
            DetectedSourceMount {
                path: root,
                kind,
                skill_count: skills.len(),
                referenced_by: harnesses.into_iter().collect(),
            }
        })
        .collect();

    // Only harnesses that actually manage rules/skills participate in rules/skill drift;
    // MCP-only apps (Claude Desktop, Cursor, Windsurf) would otherwise flag every skill.
    let skill_harnesses: BTreeSet<HarnessId> = adapters
        .iter()
        .filter(|a| !a.skills_dirs.is_empty() || a.rules_path.is_some())
        .map(|a| a.id.clone())
        .collect();
    let drift = compute_drift(&reports, &skill_harnesses);

    Ok(ScanReport {
        scanned_at: Utc::now(),
        harnesses: reports,
        detected_sources,
        shared_agents_skills_count,
        drift,
    })
}

fn scan_adapter(
    adapter: &AdapterDef,
    source_roots: &mut BTreeMap<String, (BTreeSet<String>, BTreeSet<HarnessId>)>,
) -> HarnessReport {
    let detected = adapter.root_dir.exists()
        || adapter
            .mcp_path
            .as_ref()
            .map(|p| p.exists())
            .unwrap_or(false);
    let mut warnings = Vec::new();

    let rules = adapter.rules_path.as_ref().map(|p| inspect_rules(p));

    let mut skills_map: BTreeMap<String, DiscoveredSkill> = BTreeMap::new();
    for dir in &adapter.skills_dirs {
        if !dir.exists() {
            continue;
        }
        if let Ok(rd) = fs::read_dir(dir) {
            for entry in rd.flatten() {
                let name = entry.file_name().to_string_lossy().to_string();
                if name.starts_with('.') || adapter.ignore_skills.contains(&name) {
                    continue;
                }
                let path = entry.path();
                let (kind, source_root, has_skill_md) = inspect_skill_entry(&path);
                if let Some(root) = &source_root {
                    let bucket = source_roots
                        .entry(root.clone())
                        .or_insert_with(|| (BTreeSet::new(), BTreeSet::new()));
                    bucket.0.insert(name.clone());
                    bucket.1.insert(adapter.id.clone());
                }
                skills_map.entry(name.clone()).or_insert(DiscoveredSkill {
                    name,
                    path: path.to_string_lossy().to_string(),
                    kind,
                    source_root,
                    has_skill_md,
                });
            }
        }
    }

    let mcps = match &adapter.mcp_path {
        Some(path) if path.exists() => match parse_mcps(path, &adapter.mcp_format) {
            Ok(list) => list,
            Err(e) => {
                warnings.push(format!("failed to parse MCPs from {}: {e}", path.display()));
                Vec::new()
            }
        },
        _ => Vec::new(),
    };

    let plugins = inspect_plugins(adapter);
    let engram_connected = mcps.iter().any(|m| m.name == "engram");

    HarnessReport {
        id: adapter.id.clone(),
        display_name: adapter.display_name.clone(),
        detected,
        root_dir: adapter.root_dir.to_string_lossy().to_string(),
        rules,
        skills: skills_map.into_values().collect(),
        mcps,
        plugins,
        warnings,
        engram_connected,
    }
}

fn inspect_rules(path: &Path) -> DiscoveredRules {
    let Ok(meta) = fs::symlink_metadata(path) else {
        return DiscoveredRules {
            path: path.to_string_lossy().to_string(),
            exists: false,
            kind: None,
            content_hash: None,
            size_bytes: None,
        };
    };

    let kind = if meta.file_type().is_symlink() {
        let target = fs::read_link(path)
            .map(|t| t.to_string_lossy().to_string())
            .unwrap_or_default();
        if path.exists() {
            Some(LinkKind::Symlink { target })
        } else {
            Some(LinkKind::BrokenSymlink { target })
        }
    } else if meta.is_dir() {
        Some(LinkKind::Directory)
    } else {
        Some(LinkKind::File)
    };

    let (content_hash, size_bytes) = match fs::read(path) {
        Ok(bytes) => (Some(blake3_hex(&bytes)), Some(bytes.len() as u64)),
        Err(_) => (None, None),
    };

    DiscoveredRules {
        path: path.to_string_lossy().to_string(),
        exists: path.exists(),
        kind,
        content_hash,
        size_bytes,
    }
}

fn inspect_skill_entry(path: &Path) -> (LinkKind, Option<String>, bool) {
    let Ok(meta) = fs::symlink_metadata(path) else {
        return (LinkKind::File, None, false);
    };

    if meta.file_type().is_symlink() {
        let raw_target = fs::read_link(path).unwrap_or_default();
        let resolved = if raw_target.is_absolute() {
            raw_target.clone()
        } else {
            path.parent()
                .map(|p| p.join(&raw_target))
                .unwrap_or(raw_target.clone())
        };
        let canonical = fs::canonicalize(&resolved).ok();
        let target_str = canonical
            .as_ref()
            .unwrap_or(&resolved)
            .to_string_lossy()
            .to_string();

        if !path.exists() {
            return (LinkKind::BrokenSymlink { target: target_str }, None, false);
        }

        // Infer the logical parent source repo root (e.g. `.../agent-toolkit/skills/foo` -> `.../agent-toolkit`).
        let source_root = canonical.as_deref().and_then(infer_repo_root);
        let has_skill_md = path.join("SKILL.md").exists();
        (LinkKind::Symlink { target: target_str }, source_root, has_skill_md)
    } else if meta.is_dir() {
        let has_skill_md = path.join("SKILL.md").exists();
        (LinkKind::Directory, None, has_skill_md)
    } else {
        (LinkKind::File, None, path.file_name().and_then(|n| n.to_str()) == Some("SKILL.md"))
    }
}

fn infer_repo_root(skill_dir: &Path) -> Option<String> {
    // Walk up looking for `.git`, or fall back to grandparent of `skills/<name>`.
    let mut cur = skill_dir.parent();
    for _ in 0..4 {
        let p = cur?;
        if p.join(".git").exists() {
            return Some(p.to_string_lossy().to_string());
        }
        cur = p.parent();
    }
    let parent = skill_dir.parent()?;
    if parent.file_name().and_then(|n| n.to_str()) == Some("skills") {
        if let Some(gp) = parent.parent() {
            return Some(gp.to_string_lossy().to_string());
        }
    }
    Some(parent.to_string_lossy().to_string())
}

fn inspect_plugins(adapter: &AdapterDef) -> Vec<String> {
    let Some(path) = &adapter.plugins_source else {
        return Vec::new();
    };
    let Ok(raw) = fs::read_to_string(path) else {
        return Vec::new();
    };
    let Ok(val) = serde_json::from_str::<JsonValue>(&raw) else {
        return Vec::new();
    };

    let mut plugins = Vec::new();
    match adapter.id {
        HarnessId::ClaudeCode => {
            if let Some(map) = val.get("enabledPlugins").and_then(|v| v.as_object()) {
                for (k, v) in map {
                    if v.as_bool().unwrap_or(false) {
                        plugins.push(k.clone());
                    }
                }
            }
        }
        HarnessId::OpenCode => {
            if let Some(arr) = val.get("plugin").and_then(|v| v.as_array()) {
                for item in arr {
                    if let Some(s) = item.as_str() {
                        plugins.push(s.to_string());
                    }
                }
            }
        }
        _ => {}
    }
    plugins.sort();
    plugins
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
    let enabled = cfg.get("disabled").and_then(|v| v.as_bool()).map(|d| !d).unwrap_or(true);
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
        let cwd = cfg.get("cwd").and_then(|v| v.as_str()).map(|s| s.to_string());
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
        let cwd = tbl.get("cwd").and_then(|v| v.as_str()).map(|s| s.to_string());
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

fn compute_drift(reports: &[HarnessReport], skill_harnesses: &BTreeSet<HarnessId>) -> Vec<DriftItem> {
    let all_detected: Vec<&HarnessReport> = reports.iter().filter(|r| r.detected).collect();
    if all_detected.len() < 2 {
        return Vec::new();
    }
    let detected: Vec<&HarnessReport> = all_detected
        .iter()
        .copied()
        .filter(|r| skill_harnesses.contains(&r.id))
        .collect();

    let mut drift = Vec::new();

    // 1. Rules drift: compare content hashes across detected harnesses that have rules.
    let mut hashes: BTreeMap<String, Vec<HarnessId>> = BTreeMap::new();
    let mut missing_rules = Vec::new();
    for h in &detected {
        match h.rules.as_ref().and_then(|r| r.content_hash.as_ref()) {
            Some(hash) => hashes.entry(hash.clone()).or_default().push(h.id.clone()),
            None => missing_rules.push(h.id.clone()),
        }
    }
    if hashes.len() > 1 || (!hashes.is_empty() && !missing_rules.is_empty()) {
        let present: Vec<HarnessId> = hashes.values().flatten().cloned().collect();
        let detail = if hashes.len() > 1 {
            format!(
                "Global rules diverge across {} distinct versions (missing in {} harnesses)",
                hashes.len(),
                missing_rules.len()
            )
        } else {
            "Global rules exist in some harnesses but are missing in others".to_string()
        };
        drift.push(DriftItem {
            category: "rules".into(),
            name: "global-rules".into(),
            present_in: present,
            missing_in: missing_rules,
            detail,
        });
    }

    // 2. Skill drift
    let all_ids: Vec<HarnessId> = detected.iter().map(|h| h.id.clone()).collect();
    let mut skill_presence: BTreeMap<String, Vec<HarnessId>> = BTreeMap::new();
    for h in &detected {
        for s in &h.skills {
            skill_presence
                .entry(s.name.clone())
                .or_default()
                .push(h.id.clone());
        }
    }
    for (name, present_in) in skill_presence {
        if present_in.len() < all_ids.len() {
            let missing_in: Vec<HarnessId> = all_ids
                .iter()
                .filter(|id| !present_in.contains(id))
                .cloned()
                .collect();
            drift.push(DriftItem {
                category: "skill".into(),
                name: name.clone(),
                present_in,
                missing_in,
                detail: format!("Skill `{name}` is not linked into all detected harnesses"),
            });
        }
    }

    // 3. MCP drift (across every detected harness, including MCP-only apps)
    let all_ids: Vec<HarnessId> = all_detected.iter().map(|h| h.id.clone()).collect();
    let mut mcp_presence: BTreeMap<String, Vec<HarnessId>> = BTreeMap::new();
    for h in &all_detected {
        for m in &h.mcps {
            mcp_presence
                .entry(m.name.clone())
                .or_default()
                .push(h.id.clone());
        }
    }
    for (name, present_in) in mcp_presence {
        if present_in.len() < all_ids.len() {
            let missing_in: Vec<HarnessId> = all_ids
                .iter()
                .filter(|id| !present_in.contains(id))
                .cloned()
                .collect();
            drift.push(DriftItem {
                category: "mcp".into(),
                name: name.clone(),
                present_in,
                missing_in,
                detail: format!("MCP `{name}` is configured in some harnesses only"),
            });
        }
    }

    drift
}

// ============================================================================
// Non-Destructive Harness Reconciliation
// ============================================================================

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReconcileAction {
    pub harness: HarnessId,
    pub kind: String, // "symlink_skill" | "symlink_rules" | "skip_conflict"
    pub target_path: String,
    pub source_path: String,
    pub reason: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReconcilePlan {
    pub actions: Vec<ReconcileAction>,
}

/// Collect all skills available from the Engram vault plus any mounted external source repos.
pub fn collect_managed_skills(paths: &VaultPaths, cfg: &EngramConfig) -> BTreeMap<String, PathBuf> {
    let mut skills = BTreeMap::new();

    // 1. Mounted external sources first (vault skills take precedence on name collision).
    for mount in &cfg.sources {
        if !mount.enabled {
            continue;
        }
        let base = expand_tilde(&mount.path);
        let candidate_dir = if base.join("skills").is_dir() {
            base.join("skills")
        } else {
            base
        };
        if let Ok(rd) = fs::read_dir(&candidate_dir) {
            for entry in rd.flatten() {
                let p = entry.path();
                let name = entry.file_name().to_string_lossy().to_string();
                if !name.starts_with('.') && p.is_dir() && p.join("SKILL.md").exists() {
                    skills.insert(name, p);
                }
            }
        }
    }

    // 2. Vault's own skills/ directory.
    if let Ok(rd) = fs::read_dir(&paths.skills_dir) {
        for entry in rd.flatten() {
            let p = entry.path();
            let name = entry.file_name().to_string_lossy().to_string();
            if !name.starts_with('.') && p.is_dir() {
                skills.insert(name, p);
            }
        }
    }

    skills
}

/// Build a non-destructive plan for linking managed skills & rules into enabled harnesses.
pub fn plan_reconcile(
    home: &Path,
    paths: &VaultPaths,
    cfg: &EngramConfig,
) -> Result<ReconcilePlan> {
    let mut adapters = builtin_adapters(home);
    adapters.extend(load_custom_adapters(Some(paths)));
    let managed_skills = collect_managed_skills(paths, cfg);

    let mut actions = Vec::new();

    for adapter in &adapters {
        let Some(hcfg) = cfg.harnesses.get(adapter.id.as_str()) else {
            continue;
        };
        if !hcfg.enabled {
            continue;
        }
        if !adapter.root_dir.exists() {
            continue;
        }

        // Rules symlink planning (only if rules target doesn't exist or is already a symlink to us).
        if hcfg.sync_rules && paths.rules_file.exists() {
            if let Some(rules_dst) = &adapter.rules_path {
                if fs::symlink_metadata(rules_dst).is_err() {
                    actions.push(ReconcileAction {
                        harness: adapter.id.clone(),
                        kind: "symlink_rules".into(),
                        target_path: rules_dst.to_string_lossy().to_string(),
                        source_path: paths.rules_file.to_string_lossy().to_string(),
                        reason: "Link global AGENTS.md rules into harness".into(),
                    });
                } else if let Ok(link_target) = fs::read_link(rules_dst) {
                    if link_target != paths.rules_file {
                        actions.push(ReconcileAction {
                            harness: adapter.id.clone(),
                            kind: "skip_conflict".into(),
                            target_path: rules_dst.to_string_lossy().to_string(),
                            source_path: paths.rules_file.to_string_lossy().to_string(),
                            reason: format!(
                                "Preserving existing symlink -> {}",
                                link_target.display()
                            ),
                        });
                    }
                } else {
                    actions.push(ReconcileAction {
                        harness: adapter.id.clone(),
                        kind: "skip_conflict".into(),
                        target_path: rules_dst.to_string_lossy().to_string(),
                        source_path: paths.rules_file.to_string_lossy().to_string(),
                        reason: "Preserving existing non-symlink rules file (merge manually)".into(),
                    });
                }
            }
        }

        // Skills symlink planning (primary skills dir for each harness).
        if hcfg.sync_skills {
            if let Some(skills_dst_dir) = adapter.skills_dirs.first() {
                for (skill_name, skill_src) in &managed_skills {
                    if !hcfg.enabled_skills.is_empty() && !hcfg.enabled_skills.contains(skill_name) {
                        continue;
                    }
                    if hcfg.disabled_skills.contains(skill_name) {
                        continue;
                    }
                    let dst = skills_dst_dir.join(skill_name);
                    if fs::symlink_metadata(&dst).is_err() {
                        actions.push(ReconcileAction {
                            harness: adapter.id.clone(),
                            kind: "symlink_skill".into(),
                            target_path: dst.to_string_lossy().to_string(),
                            source_path: skill_src.to_string_lossy().to_string(),
                            reason: format!("Link skill `{skill_name}`"),
                        });
                    }
                }
            }
        }
    }

    Ok(ReconcilePlan { actions })
}

pub fn apply_reconcile_plan(plan: &ReconcilePlan) -> Result<usize> {
    let mut applied = 0usize;
    for action in &plan.actions {
        if action.kind != "symlink_skill" && action.kind != "symlink_rules" {
            continue;
        }
        let target = Path::new(&action.target_path);
        let source = Path::new(&action.source_path);
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent)?;
        }
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(source, target).with_context(|| {
                format!(
                    "failed to create symlink {} -> {}",
                    target.display(),
                    source.display()
                )
            })?;
        }
        applied += 1;
    }
    Ok(applied)
}

/// Register the `engram` MCP server entry in a harness config file cleanly (preserving all other keys).
pub fn register_engram_mcp(
    home: &Path,
    harness: &HarnessId,
    engram_bin: &str,
    vault_dir: &str,
) -> Result<PathBuf> {
    let adapters = builtin_adapters(home);
    let adapter = adapters
        .into_iter()
        .find(|a| &a.id == harness)
        .with_context(|| format!("unknown harness {}", harness))?;
    let mcp_path = adapter
        .mcp_path
        .with_context(|| format!("harness {} has no MCP config file", harness))?;

    if let Some(parent) = mcp_path.parent() {
        fs::create_dir_all(parent)?;
    }

    match adapter.mcp_format.as_str() {
        "claude_json" | "antigravity_json" => {
            let mut root = read_json_config(&mcp_path)?;
            let servers = root
                .as_object_mut()
                .context("MCP JSON root must be an object")?
                .entry("mcpServers")
                .or_insert_with(|| serde_json::json!({}));
            servers
                .as_object_mut()
                .context("mcpServers must be an object")?
                .insert(
                    "engram".into(),
                    serde_json::json!({
                        "command": engram_bin,
                        "args": ["--vault", vault_dir, "mcp"]
                    }),
                );
            fs::write(&mcp_path, serde_json::to_string_pretty(&root)?)?;
        }
        "opencode_json" => {
            let mut root = read_json_config(&mcp_path)?;
            let servers = root
                .as_object_mut()
                .context("OpenCode JSON root must be an object")?
                .entry("mcp")
                .or_insert_with(|| serde_json::json!({}));
            servers
                .as_object_mut()
                .context("mcp must be an object")?
                .insert(
                    "engram".into(),
                    serde_json::json!({
                        "type": "local",
                        "command": [engram_bin, "--vault", vault_dir, "mcp"],
                        "enabled": true
                    }),
                );
            fs::write(&mcp_path, serde_json::to_string_pretty(&root)?)?;
        }
        "codex_toml" => {
            let raw = if mcp_path.exists() {
                fs::read_to_string(&mcp_path)?
            } else {
                String::new()
            };
            let mut doc = raw.parse::<toml_edit::DocumentMut>()?;
            if !doc.contains_key("mcp_servers") {
                doc["mcp_servers"] = toml_edit::table();
            }
            let mut entry = toml_edit::Table::new();
            entry["command"] = toml_edit::value(engram_bin);
            let mut args = toml_edit::Array::new();
            args.push("--vault");
            args.push(vault_dir);
            args.push("mcp");
            entry["args"] = toml_edit::value(args);
            doc["mcp_servers"]["engram"] = toml_edit::Item::Table(entry);
            fs::write(&mcp_path, doc.to_string())?;
        }
        other => anyhow::bail!("unsupported MCP format: {other}"),
    }

    Ok(mcp_path)
}

/// Outcome of removing Engram's MCP entry from one harness.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct McpUnregistration {
    pub harness: HarnessId,
    pub display_name: String,
    /// The harness's MCP config file.
    pub file: String,
    /// `false` when there was no `engram` entry to remove (nothing was written).
    pub removed: bool,
}

/// Remove only the `engram` MCP server entry from a harness config file, leaving every other
/// key and server as it was. The file is replaced atomically. Removing an absent entry (or
/// from a missing file) is a no-op.
pub fn unregister_engram_mcp(home: &Path, harness: &HarnessId) -> Result<McpUnregistration> {
    let adapter = builtin_adapters(home)
        .into_iter()
        .find(|a| &a.id == harness)
        .with_context(|| format!("unknown harness {}", harness))?;
    let mcp_path = adapter
        .mcp_path
        .clone()
        .with_context(|| format!("harness {} has no MCP config file", harness))?;
    let removed = if mcp_path.exists() {
        remove_engram_entry(&mcp_path, &adapter.mcp_format)?
    } else {
        false
    };
    Ok(McpUnregistration {
        harness: adapter.id,
        display_name: adapter.display_name,
        file: mcp_path.to_string_lossy().to_string(),
        removed,
    })
}

/// Drop the `engram` server from `path`. Returns whether anything was removed.
fn remove_engram_entry(path: &Path, format: &str) -> Result<bool> {
    match format {
        "claude_json" | "antigravity_json" | "opencode_json" => {
            let key = if format == "opencode_json" { "mcp" } else { "mcpServers" };
            let mut root = read_json_config(path)?;
            let removed = root
                .get_mut(key)
                .and_then(JsonValue::as_object_mut)
                .is_some_and(|servers| servers.remove("engram").is_some());
            if removed {
                write_atomic(path, serde_json::to_string_pretty(&root)?.as_bytes())?;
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
                .is_some_and(|servers| servers.remove("engram").is_some());
            if removed {
                write_atomic(path, doc.to_string().as_bytes())?;
            }
            Ok(removed)
        }
        other => anyhow::bail!("unsupported MCP format: {other}"),
    }
}

/// Replace `path` with `contents` through a temp file and rename in the same directory, so a
/// crash never leaves a half-written config. A symlinked config is written through to its
/// target, and the original file's permissions are kept.
fn write_atomic(path: &Path, contents: &[u8]) -> Result<()> {
    let target = if fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_symlink()) {
        fs::canonicalize(path).with_context(|| format!("failed to resolve {}", path.display()))?
    } else {
        path.to_path_buf()
    };
    let dir = target.parent().context("config file has no parent directory")?;
    let tmp = dir.join(format!(".engram-tmp-{}.tmp", ulid::Ulid::new()));
    let result = (|| -> Result<()> {
        fs::write(&tmp, contents)?;
        if let Ok(meta) = fs::metadata(&target) {
            fs::set_permissions(&tmp, meta.permissions())?;
        }
        fs::rename(&tmp, &target)?;
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    result.with_context(|| format!("failed to replace {}", target.display()))
}

/// Read a JSON config file, treating a missing or empty file as `{}`.
fn read_json_config(path: &Path) -> Result<JsonValue> {
    if !path.exists() {
        return Ok(serde_json::json!({}));
    }
    let raw = fs::read_to_string(path)
        .with_context(|| format!("failed to read {}", path.display()))?;
    if raw.trim().is_empty() {
        return Ok(serde_json::json!({}));
    }
    serde_json::from_str(&raw).with_context(|| format!("{} is not valid JSON", path.display()))
}

/// Result of registering Engram into one harness during a bulk connect.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct McpRegistration {
    pub harness: HarnessId,
    pub display_name: String,
    pub file: Option<String>,
    pub error: Option<String>,
}

/// Register Engram into every built-in harness that is installed on this machine.
///
/// A harness counts as installed when its root directory or MCP config file exists.
pub fn register_engram_mcp_all(
    home: &Path,
    engram_bin: &str,
    vault_dir: &str,
) -> Vec<McpRegistration> {
    builtin_adapters(home)
        .into_iter()
        .filter(|a| a.root_dir.exists() || a.mcp_path.as_ref().is_some_and(|p| p.exists()))
        .map(|a| match register_engram_mcp(home, &a.id, engram_bin, vault_dir) {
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
    fn scans_synthetic_harnesses_and_detects_drift() {
        let tmp = TempDir::new().unwrap();
        let home = tmp.path();

        // Create fake Claude Code + Codex + OpenCode setups
        fs::create_dir_all(home.join(".claude/skills/foo")).unwrap();
        fs::write(home.join(".claude/skills/foo/SKILL.md"), "# Foo").unwrap();
        fs::write(home.join(".claude/CLAUDE.md"), "shared rules").unwrap();
        fs::write(
            home.join(".claude.json"),
            r#"{"mcpServers":{"linear":{"type":"http","url":"https://mcp.linear.app","headers":{"Authorization":"Bearer sk-test"}}}}"#,
        )
        .unwrap();

        fs::create_dir_all(home.join(".codex/skills/.system/builtin")).unwrap();
        fs::write(home.join(".codex/AGENTS.md"), "different rules").unwrap();
        fs::write(
            home.join(".codex/config.toml"),
            "[mcp_servers.node_repl]\ncommand = \"node\"\n",
        )
        .unwrap();

        let report = scan_machine_with_home(home, None).unwrap();
        let claude = report
            .harnesses
            .iter()
            .find(|h| h.id == HarnessId::ClaudeCode)
            .unwrap();
        assert!(claude.detected);
        assert_eq!(claude.skills.len(), 1);
        assert_eq!(claude.mcps.len(), 1);
        assert_eq!(claude.mcps[0].scrubbed_secrets, vec!["Authorization"]);

        let codex = report
            .harnesses
            .iter()
            .find(|h| h.id == HarnessId::Codex)
            .unwrap();
        assert!(codex.detected);
        // .system must be ignored!
        assert_eq!(codex.skills.len(), 0);
        assert_eq!(codex.mcps.len(), 1);

        // Should report rules drift + skill drift + mcp drift
        assert!(report.drift.iter().any(|d| d.category == "rules"));
        assert!(report.drift.iter().any(|d| d.category == "skill" && d.name == "foo"));
        assert!(report.drift.iter().any(|d| d.category == "mcp" && d.name == "linear"));
    }

    #[test]
    fn register_engram_mcp_across_all_builtin_harnesses() {
        let tmp = TempDir::new().unwrap();
        let home = tmp.path();
        let vault = init_vault(home.join("Engram"), vec![]).unwrap();

        for h in HarnessId::builtins() {
            let written = register_engram_mcp(home, &h, "/usr/local/bin/engram", &vault.vault_dir)
                .unwrap();
            assert!(written.exists());
        }

        let report = scan_machine_with_home(home, None).unwrap();
        for h in report.harnesses {
            assert!(
                h.mcps.iter().any(|m| m.name == "engram"),
                "engram MCP missing in {}",
                h.display_name
            );
            assert!(h.engram_connected, "{} not marked connected", h.display_name);
            assert!(h.detected);
        }
    }

    #[test]
    fn unregister_removes_only_engram_from_json_and_codex_toml() {
        let tmp = TempDir::new().unwrap();
        let home = tmp.path();
        let vault = init_vault(home.join("Engram"), vec![]).unwrap();

        // JSON (Cursor): a sibling server and an unrelated key must survive.
        fs::create_dir_all(home.join(".cursor")).unwrap();
        fs::write(
            home.join(".cursor/mcp.json"),
            r#"{"mcpServers":{"github":{"command":"gh-mcp"}},"other":1}"#,
        )
        .unwrap();
        register_engram_mcp(home, &HarnessId::Cursor, "/bin/engram", &vault.vault_dir).unwrap();
        let read = |p: &str| -> JsonValue { serde_json::from_str(&fs::read_to_string(home.join(p)).unwrap()).unwrap() };
        assert!(read(".cursor/mcp.json")["mcpServers"]["engram"].is_object());
        let out = unregister_engram_mcp(home, &HarnessId::Cursor).unwrap();
        assert!(out.removed);
        assert_eq!(out.display_name, "Cursor");
        let cursor = read(".cursor/mcp.json");
        assert!(cursor["mcpServers"].get("engram").is_none());
        assert_eq!(cursor["mcpServers"]["github"]["command"], "gh-mcp");
        assert_eq!(cursor["other"], 1);
        // Idempotent: nothing left to remove, file untouched.
        let before = fs::read_to_string(home.join(".cursor/mcp.json")).unwrap();
        assert!(!unregister_engram_mcp(home, &HarnessId::Cursor).unwrap().removed);
        assert_eq!(fs::read_to_string(home.join(".cursor/mcp.json")).unwrap(), before);

        // OpenCode keeps its servers under `mcp`.
        fs::create_dir_all(home.join(".config/opencode")).unwrap();
        fs::write(home.join(".config/opencode/opencode.json"), r#"{"mcp":{"linear":{"type":"remote"}},"theme":"x"}"#).unwrap();
        register_engram_mcp(home, &HarnessId::OpenCode, "/bin/engram", &vault.vault_dir).unwrap();
        assert!(unregister_engram_mcp(home, &HarnessId::OpenCode).unwrap().removed);
        let oc = read(".config/opencode/opencode.json");
        assert!(oc["mcp"].get("engram").is_none());
        assert_eq!((oc["mcp"]["linear"]["type"].as_str(), oc["theme"].as_str()), (Some("remote"), Some("x")));

        // Codex TOML: comments, other servers and top-level keys stay byte-for-byte.
        fs::create_dir_all(home.join(".codex")).unwrap();
        let original = "# my codex config\nmodel = \"o4\"\n\n[mcp_servers.node_repl]\ncommand = \"node\" # keep me\n";
        fs::write(home.join(".codex/config.toml"), original).unwrap();
        register_engram_mcp(home, &HarnessId::Codex, "/bin/engram", &vault.vault_dir).unwrap();
        let registered = fs::read_to_string(home.join(".codex/config.toml")).unwrap();
        assert!(registered.contains("[mcp_servers.engram]"));
        let out = unregister_engram_mcp(home, &HarnessId::Codex).unwrap();
        assert!(out.removed);
        assert!(out.file.ends_with("config.toml"));
        assert_eq!(fs::read_to_string(home.join(".codex/config.toml")).unwrap(), original);
        assert!(!unregister_engram_mcp(home, &HarnessId::Codex).unwrap().removed);

        // A missing config file is a no-op and is not created; leftover temp files never remain.
        let windsurf = unregister_engram_mcp(home, &HarnessId::Windsurf).unwrap();
        assert!(!windsurf.removed);
        assert!(!home.join(".codeium/windsurf/mcp_config.json").exists());
        for dir in [".cursor", ".codex", ".config/opencode"] {
            let stray = fs::read_dir(home.join(dir))
                .unwrap()
                .filter_map(|e| e.ok())
                .any(|e| e.file_name().to_string_lossy().starts_with(".engram-tmp-"));
            assert!(!stray, "temp file left in {dir}");
        }

        // Scan agrees Engram is gone; unknown harnesses are rejected.
        let report = scan_machine_with_home(home, None).unwrap();
        assert!(report.harnesses.iter().all(|h| !h.engram_connected));
        assert!(unregister_engram_mcp(home, &HarnessId::Custom("nope".into())).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn unregister_writes_through_a_symlinked_config() {
        let tmp = TempDir::new().unwrap();
        let home = tmp.path();
        fs::create_dir_all(home.join("dotfiles")).unwrap();
        fs::write(home.join("dotfiles/claude.json"), r#"{"mcpServers":{"engram":{"command":"x"},"a":{"command":"y"}}}"#).unwrap();
        std::os::unix::fs::symlink(home.join("dotfiles/claude.json"), home.join(".claude.json")).unwrap();
        assert!(unregister_engram_mcp(home, &HarnessId::ClaudeCode).unwrap().removed);
        assert!(fs::symlink_metadata(home.join(".claude.json")).unwrap().file_type().is_symlink());
        let v: JsonValue = serde_json::from_str(&fs::read_to_string(home.join("dotfiles/claude.json")).unwrap()).unwrap();
        assert!(v["mcpServers"].get("engram").is_none());
        assert_eq!(v["mcpServers"]["a"]["command"], "y");
    }

    #[test]
    fn register_all_targets_only_installed_harnesses_and_preserves_keys() {
        let tmp = TempDir::new().unwrap();
        let home = tmp.path();
        let vault = init_vault(home.join("Engram"), vec![]).unwrap();

        // Cursor installed with an existing server; Windsurf installed with an empty file.
        fs::create_dir_all(home.join(".cursor")).unwrap();
        fs::write(
            home.join(".cursor/mcp.json"),
            r#"{"mcpServers":{"github":{"command":"gh-mcp"}},"other":1}"#,
        )
        .unwrap();
        fs::create_dir_all(home.join(".codeium/windsurf")).unwrap();
        fs::write(home.join(".codeium/windsurf/mcp_config.json"), "").unwrap();

        let results = register_engram_mcp_all(home, "/bin/engram", &vault.vault_dir);
        let ids: Vec<HarnessId> = results.iter().map(|r| r.harness.clone()).collect();
        assert_eq!(ids, vec![HarnessId::Cursor, HarnessId::Windsurf]);
        assert!(results.iter().all(|r| r.error.is_none()));

        let cursor: JsonValue =
            serde_json::from_str(&fs::read_to_string(home.join(".cursor/mcp.json")).unwrap()).unwrap();
        assert_eq!(cursor["other"], 1);
        assert_eq!(cursor["mcpServers"]["github"]["command"], "gh-mcp");
        assert_eq!(cursor["mcpServers"]["engram"]["args"][2], "mcp");

        let report = scan_machine_with_home(home, None).unwrap();
        let claude_desktop = report
            .harnesses
            .iter()
            .find(|h| h.id == HarnessId::ClaudeDesktop)
            .unwrap();
        assert!(!claude_desktop.detected);
        assert!(!claude_desktop.engram_connected);
        // MCP-only apps must not produce skill drift.
        assert!(report.drift.iter().all(|d| d.category != "skill"));
    }
}
