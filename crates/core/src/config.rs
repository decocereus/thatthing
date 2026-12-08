use anyhow::{Context, Result};
use engram_crypto::VaultKey;
use engram_protocol::{
    AgentBridgeConfig, ClassifierConfig, EngramConfig, HarnessConfig, SourceMountConfig, SpaceDef, SyncConfig,
};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use uuid::Uuid;

#[derive(Debug, Clone)]
pub struct VaultPaths {
    pub root: PathBuf,
    pub config_file: PathBuf,
    pub profile_file: PathBuf,
    pub rules_file: PathBuf,
    pub skills_dir: PathBuf,
    pub mcps_file: PathBuf,
    pub captures_dir: PathBuf,
    pub attachments_dir: PathBuf,
    pub adapters_dir: PathBuf,
    pub local_state_dir: PathBuf,
    pub index_db: PathBuf,
    pub sync_state_file: PathBuf,
}

impl VaultPaths {
    pub fn from_root(root: impl AsRef<Path>) -> Self {
        let root = root.as_ref().to_path_buf();
        let local_state_dir = root.join(".engram");
        Self {
            config_file: root.join("engram.toml"),
            profile_file: root.join("profile.md"),
            rules_file: root.join("rules").join("AGENTS.md"),
            skills_dir: root.join("skills"),
            mcps_file: root.join("mcps.toml"),
            captures_dir: root.join("captures"),
            attachments_dir: root.join("attachments"),
            adapters_dir: root.join("adapters"),
            index_db: local_state_dir.join("index.sqlite"),
            sync_state_file: local_state_dir.join("sync_state.json"),
            local_state_dir,
            root,
        }
    }

    pub fn ensure_dirs(&self) -> Result<()> {
        for dir in [
            &self.root,
            self.rules_file.parent().unwrap(),
            &self.skills_dir,
            &self.captures_dir,
            &self.attachments_dir,
            &self.adapters_dir,
            &self.local_state_dir,
        ] {
            fs::create_dir_all(dir)
                .with_context(|| format!("failed to create directory {}", dir.display()))?;
        }
        Ok(())
    }
}

pub fn default_vault_dir() -> PathBuf {
    if let Ok(env_dir) = std::env::var("ENGRAM_VAULT") {
        let trimmed = env_dir.trim();
        if !trimmed.is_empty() {
            return expand_tilde(trimmed);
        }
    }
    dirs::home_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join("Engram")
}

pub fn expand_tilde(path: &str) -> PathBuf {
    if let Some(rest) = path.strip_prefix("~/") {
        if let Some(home) = dirs::home_dir() {
            return home.join(rest);
        }
    } else if path == "~" {
        if let Some(home) = dirs::home_dir() {
            return home;
        }
    }
    PathBuf::from(path)
}

pub fn default_spaces() -> Vec<SpaceDef> {
    vec![
        SpaceDef {
            slug: "inbox".into(),
            name: "Inbox".into(),
            description: "Unsorted captures or items below auto-classification confidence.".into(),
        },
        SpaceDef {
            slug: "video-editing".into(),
            name: "Video Editing".into(),
            description: "Video editing inspiration, hooks, pacing, motion graphics, sound design."
                .into(),
        },
        SpaceDef {
            slug: "building".into(),
            name: "Building".into(),
            description: "Engineering, AI agents, architecture, libraries, product ideas.".into(),
        },
        SpaceDef {
            slug: "agency".into(),
            name: "Agency & Sales".into(),
            description: "Client work, outreach, positioning, marketing, growth, operations."
                .into(),
        },
        SpaceDef {
            slug: "reading".into(),
            name: "Reading".into(),
            description: "Articles, threads, books, research notes, mental models.".into(),
        },
        SpaceDef {
            slug: "personal".into(),
            name: "Personal".into(),
            description: "Personal notes, life workflows, miscellaneous references.".into(),
        },
    ]
}

fn default_device_name() -> String {
    std::env::var("HOSTNAME")
        .or_else(|_| std::env::var("COMPUTERNAME"))
        .ok()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| {
            if cfg!(target_os = "macos") {
                "macOS".into()
            } else {
                "linux".into()
            }
        })
}

pub fn init_vault(vault_root: impl AsRef<Path>, mounts: Vec<SourceMountConfig>) -> Result<EngramConfig> {
    let paths = VaultPaths::from_root(vault_root);
    paths.ensure_dirs()?;

    if !paths.rules_file.exists() {
        fs::write(
            &paths.rules_file,
            "# Global Agent Rules\n\nShared instructions managed by Engram across your AI harnesses.\n",
        )?;
    }
    if !paths.mcps_file.exists() {
        fs::write(
            &paths.mcps_file,
            "# Managed MCP servers (secrets should use ${SECRET:NAME} placeholders)\n",
        )?;
    }
    // Keep local SQLite index and daemon state out of Git if user initializes Git in their vault.
    let gitignore = paths.root.join(".gitignore");
    if !gitignore.exists() {
        fs::write(&gitignore, ".engram/\n.DS_Store\n")?;
    }

    let mut harnesses = BTreeMap::new();
    for name in ["claude-code", "codex", "opencode", "antigravity"] {
        harnesses.insert(name.to_string(), HarnessConfig::default());
    }

    let cfg = EngramConfig {
        version: 1,
        vault_dir: paths.root.to_string_lossy().to_string(),
        device_id: Uuid::new_v4().to_string(),
        device_name: default_device_name(),
        spaces: default_spaces(),
        sources: mounts,
        harnesses,
        classifier: ClassifierConfig::default(),
        decisions: Default::default(),
        sync: SyncConfig {
            enabled: false,
            server_url: None,
            vault_id: Some(Uuid::new_v4().to_string()),
            auth_token: None,
            key_salt_b64: Some(VaultKey::generate_salt_b64()),
            poll_interval_secs: 15,
        },
        embeddings: Default::default(),
        mcp_http_token: None,
        agent_bridge: AgentBridgeConfig::default(),
    };

    save_config(&paths, &cfg)?;
    Ok(cfg)
}

pub fn load_config(paths: &VaultPaths) -> Result<EngramConfig> {
    let raw = fs::read_to_string(&paths.config_file)
        .with_context(|| format!("failed to read {}", paths.config_file.display()))?;
    let mut cfg: EngramConfig = toml::from_str(&raw)
        .with_context(|| format!("failed to parse {}", paths.config_file.display()))?;
    if cfg.vault_dir.is_empty() {
        cfg.vault_dir = paths.root.to_string_lossy().to_string();
    }
    if cfg.spaces.is_empty() {
        cfg.spaces = default_spaces();
    }
    Ok(cfg)
}

pub fn load_or_init_config(vault_root: impl AsRef<Path>) -> Result<(VaultPaths, EngramConfig)> {
    let paths = VaultPaths::from_root(vault_root);
    if paths.config_file.exists() {
        let cfg = load_config(&paths)?;
        paths.ensure_dirs()?;
        Ok((paths, cfg))
    } else {
        let cfg = init_vault(&paths.root, Vec::new())?;
        Ok((paths, cfg))
    }
}

pub struct ConfigFileLock(#[allow(dead_code)] fs::File);

/// Wait for an exclusive cross-process OS lock on `<vault>/.engram/config.lock`.
/// Hold this around any read-modify-write of `engram.toml` so the daemon, CLI, and stdio MCP
/// never clobber each other's writes.
pub fn lock_config(paths: &VaultPaths) -> Result<ConfigFileLock> {
    fs::create_dir_all(&paths.local_state_dir)
        .with_context(|| format!("failed to create {}", paths.local_state_dir.display()))?;
    let path = paths.local_state_dir.join("config.lock");
    let file = fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(&path)
        .with_context(|| format!("failed to open {}", path.display()))?;
    file.lock()
        .with_context(|| format!("failed to lock {}", path.display()))?;
    Ok(ConfigFileLock(file))
}

pub fn save_config(paths: &VaultPaths, cfg: &EngramConfig) -> Result<()> {
    paths.ensure_dirs()?;
    let serialized = toml::to_string_pretty(cfg)?;
    let parent = paths
        .config_file
        .parent()
        .unwrap_or_else(|| Path::new("."));
    static TMP_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let seq = TMP_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let tmp = parent.join(format!(".engram.toml.engram-tmp-{}-{}", std::process::id(), seq));
    #[cfg(unix)]
    {
        use std::io::Write;
        use std::os::unix::fs::OpenOptionsExt;
        let mut f = fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .mode(0o600)
            .open(&tmp)
            .with_context(|| format!("failed to create temp config {}", tmp.display()))?;
        if let Err(e) = f.write_all(serialized.as_bytes()).and_then(|_| f.sync_all()) {
            let _ = fs::remove_file(&tmp);
            return Err(e).with_context(|| format!("failed to write {}", paths.config_file.display()));
        }
    }
    #[cfg(not(unix))]
    {
        if let Err(e) = fs::write(&tmp, serialized.as_bytes()) {
            let _ = fs::remove_file(&tmp);
            return Err(e).with_context(|| format!("failed to write {}", paths.config_file.display()));
        }
    }
    if let Err(e) = fs::rename(&tmp, &paths.config_file) {
        let _ = fs::remove_file(&tmp);
        return Err(e).with_context(|| format!("failed to replace {}", paths.config_file.display()));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn init_writes_agent_bridge_defaults_and_legacy_configs_still_load() {
        let tmp = tempfile::TempDir::new().unwrap();
        let cfg = init_vault(tmp.path(), vec![]).unwrap();
        assert_eq!(cfg.agent_bridge, AgentBridgeConfig::default());
        let paths = VaultPaths::from_root(tmp.path());
        let raw = fs::read_to_string(&paths.config_file).unwrap();
        assert!(raw.contains("[agent_bridge]"), "{raw}");
        assert!(raw.contains("ask_timeout_secs = 120"));
        assert!(!raw.contains("default_harness"), "unset options are omitted");
        assert_eq!(load_config(&paths).unwrap().agent_bridge, AgentBridgeConfig::default());

        // A config written before `[agent_bridge]` existed.
        let legacy: String = raw.split("[agent_bridge]").next().unwrap().to_string();
        let legacy = legacy
            .lines()
            .filter(|l| !l.starts_with("ask_timeout_secs") && !l.starts_with("probe_timeout_secs"))
            .collect::<Vec<_>>()
            .join("\n");
        fs::write(&paths.config_file, legacy).unwrap();
        let loaded = load_config(&paths).unwrap();
        assert_eq!(loaded.agent_bridge.ask_timeout_secs, 120);
        assert_eq!(loaded.device_id, cfg.device_id);

        fs::write(
            &paths.config_file,
            format!("{}\n[agent_bridge]\ndefault_harness = \"codex\"\n", fs::read_to_string(&paths.config_file).unwrap()),
        )
        .unwrap();
        let partial = load_config(&paths).unwrap();
        assert_eq!(partial.agent_bridge.default_harness.as_deref(), Some("codex"));
        assert_eq!(partial.agent_bridge.probe_timeout_secs, 5);
    }

    #[test]
    fn lock_config_serializes_concurrent_writers() {
        let tmp = tempfile::TempDir::new().unwrap();
        let paths = VaultPaths::from_root(tmp.path());
        let guard = lock_config(&paths).unwrap();

        let (tx, rx) = std::sync::mpsc::channel();
        let paths_clone = paths.clone();
        let handle = std::thread::spawn(move || {
            let _guard2 = lock_config(&paths_clone).unwrap();
            tx.send(()).unwrap();
        });

        assert!(
            rx.recv_timeout(std::time::Duration::from_millis(80)).is_err(),
            "second locker must block while first holds config.lock"
        );
        drop(guard);
        rx.recv_timeout(std::time::Duration::from_secs(2))
            .expect("second locker should proceed after release");
        handle.join().unwrap();
    }
}
