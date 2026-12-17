use crate::fs_util::{FileLock, SymlinkPolicy, atomic_write};
use anyhow::{Context, Result};
use std::fs;
use std::path::{Path, PathBuf};
use thatthing_crypto::VaultKey;
use thatthing_protocol::{
    AgentBridgeConfig, SpaceDef, SyncConfig, ThatThingConfig, VideoTranscriptionConfig,
};
use uuid::Uuid;

/// The vault's settings file, at the top of the vault folder.
pub const CONFIG_FILE_NAME: &str = "thatthing.toml";
/// The vault's local-only folder: index, locks, caches and history. Never synced.
pub const STATE_DIR_NAME: &str = ".thatthing";
/// The default vault folder's name inside the home folder.
pub const DEFAULT_VAULT_DIR_NAME: &str = "ThatThing";
/// Names the vault opener and `thing --vault` take from the environment.
pub const VAULT_ENV: &str = "THATTHING_VAULT";

#[derive(Debug, Clone)]
pub struct VaultPaths {
    pub root: PathBuf,
    pub config_file: PathBuf,
    pub profile_file: PathBuf,
    pub captures_dir: PathBuf,
    pub attachments_dir: PathBuf,
    pub local_state_dir: PathBuf,
    pub index_db: PathBuf,
    pub sync_state_file: PathBuf,
}

impl VaultPaths {
    pub fn from_root(root: impl AsRef<Path>) -> Self {
        let root = root.as_ref().to_path_buf();
        let local_state_dir = root.join(STATE_DIR_NAME);
        Self {
            config_file: root.join(CONFIG_FILE_NAME),
            profile_file: root.join("profile.md"),
            captures_dir: root.join("captures"),
            attachments_dir: root.join("attachments"),
            index_db: local_state_dir.join("index.sqlite"),
            sync_state_file: local_state_dir.join("sync_state.json"),
            local_state_dir,
            root,
        }
    }

    pub fn ensure_dirs(&self) -> Result<()> {
        for dir in [
            &self.root,
            &self.captures_dir,
            &self.attachments_dir,
            &self.local_state_dir,
        ] {
            fs::create_dir_all(dir)
                .with_context(|| format!("failed to create directory {}", dir.display()))?;
        }
        Ok(())
    }
}

/// `$THATTHING_VAULT` when set, else `~/ThatThing`. Callers that open the vault should use
/// [`crate::resolve_vault_root`], which also moves an install from before the rename.
pub fn default_vault_dir() -> PathBuf {
    if let Ok(env_dir) = std::env::var(VAULT_ENV) {
        let trimmed = env_dir.trim();
        if !trimmed.is_empty() {
            return expand_tilde(trimmed);
        }
    }
    default_vault_dir_in(&dirs::home_dir().unwrap_or_else(|| PathBuf::from(".")))
}

pub fn default_vault_dir_in(home: &Path) -> PathBuf {
    home.join(DEFAULT_VAULT_DIR_NAME)
}

pub fn expand_tilde(path: &str) -> PathBuf {
    if let Some(rest) = path.strip_prefix("~/") {
        if let Some(home) = dirs::home_dir() {
            return home.join(rest);
        }
    } else if path == "~"
        && let Some(home) = dirs::home_dir()
    {
        return home;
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

pub fn init_vault(vault_root: impl AsRef<Path>) -> Result<ThatThingConfig> {
    let paths = VaultPaths::from_root(vault_root);
    paths.ensure_dirs()?;
    let _lock = lock_config(&paths)?;
    init_vault_locked(&paths)
}

fn init_vault_locked(paths: &VaultPaths) -> Result<ThatThingConfig> {
    let gitignore = paths.root.join(".gitignore");
    if !gitignore.exists() {
        fs::write(&gitignore, format!("{STATE_DIR_NAME}/\n.DS_Store\n"))?;
    }

    let cfg = ThatThingConfig {
        version: 1,
        vault_dir: paths.root.to_string_lossy().to_string(),
        device_id: Uuid::new_v4().to_string(),
        device_name: default_device_name(),
        spaces: default_spaces(),
        decisions: Default::default(),
        sync: SyncConfig {
            vault_id: Some(Uuid::new_v4().to_string()),
            key_salt_b64: Some(VaultKey::generate_salt_b64()),
            ..SyncConfig::default()
        },
        embeddings: Default::default(),
        mcp_http_token: None,
        agent_bridge: AgentBridgeConfig::default(),
        video_transcription: VideoTranscriptionConfig::default(),
    };

    save_config(paths, &cfg)?;
    Ok(cfg)
}

pub fn load_config(paths: &VaultPaths) -> Result<ThatThingConfig> {
    let raw = fs::read_to_string(&paths.config_file)
        .with_context(|| format!("failed to read {}", paths.config_file.display()))?;
    let mut cfg: ThatThingConfig = toml::from_str(&raw)
        .with_context(|| format!("failed to parse {}", paths.config_file.display()))?;
    cfg.vault_dir = paths.root.to_string_lossy().to_string();
    if cfg.spaces.is_empty() {
        cfg.spaces = default_spaces();
    }
    Ok(cfg)
}

pub fn load_or_init_config(vault_root: impl AsRef<Path>) -> Result<(VaultPaths, ThatThingConfig)> {
    let paths = VaultPaths::from_root(vault_root);
    if paths.config_file.exists() {
        let cfg = load_config(&paths)?;
        return Ok((paths, cfg));
    }
    paths.ensure_dirs()?;
    let _lock = lock_config(&paths)?;
    let cfg = if paths.config_file.exists() {
        load_config(&paths)?
    } else {
        init_vault_locked(&paths)?
    };
    Ok((paths, cfg))
}

pub type ConfigFileLock = FileLock;

pub fn lock_config(paths: &VaultPaths) -> Result<ConfigFileLock> {
    FileLock::acquire(&paths.local_state_dir.join("config.lock"))
}

pub fn save_config(paths: &VaultPaths, cfg: &ThatThingConfig) -> Result<()> {
    let serialized = toml::to_string_pretty(cfg)?;
    atomic_write(
        &paths.config_file,
        serialized.as_bytes(),
        Some(0o600),
        SymlinkPolicy::Reject,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn init_writes_agent_bridge_defaults_and_legacy_configs_still_load() {
        let tmp = tempfile::TempDir::new().unwrap();
        let cfg = init_vault(tmp.path()).unwrap();
        assert_eq!(cfg.agent_bridge, AgentBridgeConfig::default());
        let paths = VaultPaths::from_root(tmp.path());
        assert!(!paths.root.join("rules").exists());
        assert!(!paths.root.join("skills").exists());
        assert!(!paths.root.join("adapters").exists());
        let raw = fs::read_to_string(&paths.config_file).unwrap();
        assert!(raw.contains("[agent_bridge]"), "{raw}");
        assert!(raw.contains("ask_timeout_secs = 120"));
        assert!(
            !raw.contains("default_harness"),
            "unset options are omitted"
        );
        assert!(!raw.contains("[classifier]"), "{raw}");
        assert_eq!(
            load_config(&paths).unwrap().agent_bridge,
            AgentBridgeConfig::default()
        );

        let older: String = raw.split("[agent_bridge]").next().unwrap().to_string();
        let older = older
            .lines()
            .filter(|l| !l.starts_with("ask_timeout_secs") && !l.starts_with("probe_timeout_secs"))
            .collect::<Vec<_>>()
            .join("\n");
        let older = format!(
            "{older}\n[classifier]\nprovider = \"jev\"\n\n[[sources]]\nname = \"toolkit\"\npath = \"~/Documents/agent-toolkit\"\n\n[harnesses.claude-code]\nenabled = true\n"
        );
        fs::write(&paths.config_file, older).unwrap();
        let loaded = load_config(&paths).unwrap();
        assert_eq!(loaded.agent_bridge.ask_timeout_secs, 120);
        assert_eq!(loaded.device_id, cfg.device_id);

        fs::write(
            &paths.config_file,
            format!(
                "{}\n[agent_bridge]\ndefault_harness = \"codex\"\n",
                fs::read_to_string(&paths.config_file).unwrap()
            ),
        )
        .unwrap();
        let partial = load_config(&paths).unwrap();
        assert_eq!(
            partial.agent_bridge.default_harness.as_deref(),
            Some("codex")
        );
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
            rx.recv_timeout(std::time::Duration::from_millis(80))
                .is_err(),
            "second locker must block while first holds config.lock"
        );
        drop(guard);
        rx.recv_timeout(std::time::Duration::from_secs(2))
            .expect("second locker should proceed after release");
        handle.join().unwrap();
    }
}
