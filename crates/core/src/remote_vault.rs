//! Local client configuration for connecting `That Thing.app`, `thing` CLI, and `thing focus-hook`
//! to a single central remote vault daemon (e.g., on an always-on host like `vimaan`) without
//! replicating vault files locally.
//!
//! Stored locally at `~/.config/thatthing/remote.toml` (mode `0600`, never synced).

use crate::fs_util::{SymlinkPolicy, atomic_write, validate_http_url};
use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use std::fs;
use std::io::ErrorKind;
use std::path::PathBuf;

pub const REMOTE_CONFIG_ENV: &str = "THATTHING_REMOTE_CONFIG";
pub const DAEMON_URL_ENV: &str = "THATTHING_DAEMON_URL";
pub const DAEMON_TOKEN_ENV: &str = "THATTHING_DAEMON_TOKEN";

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct RemoteVaultConfig {
    pub enabled: bool,
    pub url: String,
    pub token: String,
    pub device_name: Option<String>,
}

impl RemoteVaultConfig {
    pub fn normalized_url(&self) -> String {
        self.url.trim().trim_end_matches('/').to_string()
    }

    pub fn effective_device_name(&self) -> String {
        self.device_name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .unwrap_or_else(default_device_label)
    }
}

pub fn default_device_label() -> String {
    if let Ok(name) = std::env::var("THATTHING_DEVICE_NAME") {
        let trimmed = name.trim();
        if !trimmed.is_empty() {
            return trimmed.to_string();
        }
    }
    hostname_short().unwrap_or_else(|| "macOS".into())
}

fn hostname_short() -> Option<String> {
    let out = std::process::Command::new("hostname")
        .arg("-s")
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let s = String::from_utf8(out.stdout).ok()?;
    let trimmed = s.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_string())
}

pub fn remote_vault_config_path() -> Result<PathBuf> {
    if let Ok(override_path) = std::env::var(REMOTE_CONFIG_ENV) {
        let trimmed = override_path.trim();
        if !trimmed.is_empty() {
            return Ok(PathBuf::from(trimmed));
        }
    }
    let home = dirs::home_dir().context("could not find home directory")?;
    Ok(home.join(".config").join("thatthing").join("remote.toml"))
}

pub fn load_remote_vault_config() -> Result<Option<RemoteVaultConfig>> {
    let path = remote_vault_config_path()?;
    match fs::read_to_string(&path) {
        Ok(raw) => {
            if raw.trim().is_empty() {
                return Ok(None);
            }
            let cfg: RemoteVaultConfig = toml::from_str(&raw)
                .with_context(|| format!("failed to parse {}", path.display()))?;
            Ok(Some(cfg))
        }
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e).with_context(|| format!("failed to read {}", path.display())),
    }
}

/// Returns the active remote vault connection (env override first, then `~/.config/thatthing/remote.toml`).
pub fn active_remote_vault() -> Option<RemoteVaultConfig> {
    if let Ok(url) = std::env::var(DAEMON_URL_ENV) {
        let url = url.trim().trim_end_matches('/').to_string();
        if !url.is_empty() {
            let token = std::env::var(DAEMON_TOKEN_ENV)
                .unwrap_or_default()
                .trim()
                .to_string();
            return Some(RemoteVaultConfig {
                enabled: true,
                url,
                token,
                device_name: Some(default_device_label()),
            });
        }
    }
    let cfg = load_remote_vault_config().ok().flatten()?;
    if !cfg.enabled || cfg.url.trim().is_empty() {
        return None;
    }
    Some(cfg)
}

pub fn save_remote_vault_config(cfg: &RemoteVaultConfig) -> Result<PathBuf> {
    let url = cfg.normalized_url();
    if cfg.enabled {
        validate_http_url(&url)?;
        if cfg.token.trim().is_empty() {
            bail!("remote vault bearer token is required");
        }
    }
    let clean = RemoteVaultConfig {
        enabled: cfg.enabled,
        url,
        token: cfg.token.trim().to_string(),
        device_name: cfg
            .device_name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string),
    };
    let path = remote_vault_config_path()?;
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .with_context(|| format!("failed to create {}", parent.display()))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(parent, fs::Permissions::from_mode(0o700));
        }
    }
    let text = toml::to_string_pretty(&clean).context("failed to serialize remote vault config")?;
    atomic_write(&path, text.as_bytes(), Some(0o600), SymlinkPolicy::Reject)?;
    Ok(path)
}

pub fn clear_remote_vault_config() -> Result<bool> {
    let path = remote_vault_config_path()?;
    match fs::remove_file(&path) {
        Ok(()) => Ok(true),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e).with_context(|| format!("failed to remove {}", path.display())),
    }
}
