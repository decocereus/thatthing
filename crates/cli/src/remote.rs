//! `thing remote`: connect this machine's CLI, Focus hooks, and macOS app to a single central
//! That Thing vault daemon (e.g., on an always-on host like `vimaan`) without replicating files.

use anyhow::{Context, Result, bail};
use clap::Subcommand;
use std::time::Duration;
use thatthing_core::{
    RemoteVaultConfig, active_remote_vault, clear_remote_vault_config, default_device_label,
    remote_vault_config_path, save_remote_vault_config,
};

#[derive(Subcommand)]
pub enum RemoteCommand {
    /// Show whether this machine is using a local vault or connected to a remote vault host
    Status {
        #[arg(long)]
        json: bool,
    },
    /// Connect this machine (CLI, Focus hooks, and Mac app) to a remote vault host
    Connect {
        /// Base HTTPS/HTTP URL of the remote That Thing host (e.g. https://mcp.thatthing.app)
        url: String,
        /// Bearer token (owner token or named client token from the primary host)
        #[arg(long)]
        token: String,
        /// Optional device name shown in Focus diagnostics (defaults to this machine's hostname)
        #[arg(long)]
        name: Option<String>,
        /// Save without verifying connectivity first
        #[arg(long)]
        skip_check: bool,
    },
    /// Disconnect from the remote vault host and return to local vault mode
    Disconnect,
}

fn remote_http() -> Result<reqwest::Client> {
    Ok(reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(Duration::from_secs(3))
        .timeout(Duration::from_secs(10))
        .build()?)
}

pub async fn run_remote(command: RemoteCommand) -> Result<()> {
    match command {
        RemoteCommand::Status { json } => {
            let path = remote_vault_config_path()?;
            let active = active_remote_vault();
            let reachable = if let Some(ref cfg) = active {
                check_remote_health(&cfg.normalized_url(), &cfg.token)
                    .await
                    .is_ok()
            } else {
                false
            };
            if json {
                let payload = match active {
                    Some(cfg) => serde_json::json!({
                        "mode": "remote",
                        "url": cfg.normalized_url(),
                        "device_name": cfg.effective_device_name(),
                        "reachable": reachable,
                        "config_path": path.to_string_lossy(),
                    }),
                    None => serde_json::json!({
                        "mode": "local",
                        "config_path": path.to_string_lossy(),
                    }),
                };
                println!("{}", serde_json::to_string_pretty(&payload)?);
            } else if let Some(cfg) = active {
                println!(
                    "Vault mode: remote ({}) — {}",
                    cfg.normalized_url(),
                    if reachable {
                        "connected"
                    } else {
                        "unreachable"
                    }
                );
                println!("  Device: {}", cfg.effective_device_name());
                println!("  Config: {}", path.display());
            } else {
                println!("Vault mode: local (this machine)");
                println!("  Config: {} (not configured)", path.display());
            }
        }
        RemoteCommand::Connect {
            url,
            token,
            name,
            skip_check,
        } => {
            let clean_url = url.trim().trim_end_matches('/').to_string();
            let clean_token = token.trim().to_string();
            if clean_token.is_empty() {
                bail!("--token cannot be empty");
            }
            if !skip_check {
                check_remote_health(&clean_url, &clean_token)
                    .await
                    .with_context(|| {
                        format!(
                            "could not authenticate with remote vault at {clean_url}/api/v1/health"
                        )
                    })?;
            }
            let device_name = name
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .unwrap_or_else(default_device_label);
            let cfg = RemoteVaultConfig {
                enabled: true,
                url: clean_url.clone(),
                token: clean_token,
                device_name: Some(device_name.clone()),
            };
            let saved = save_remote_vault_config(&cfg)?;
            println!("Connected to remote vault: {clean_url}");
            println!("  Device: {device_name}");
            println!("  Config: {}", saved.display());
            println!(
                "  Restart That Thing.app (or open Settings → Sync) to use it in the Mac app."
            );
        }
        RemoteCommand::Disconnect => {
            let removed = clear_remote_vault_config()?;
            if removed {
                println!("Disconnected from remote vault. Returning to local vault mode.");
            } else {
                println!("Already in local vault mode.");
            }
        }
    }
    Ok(())
}

async fn check_remote_health(base_url: &str, token: &str) -> Result<()> {
    let client = remote_http()?;
    let mut req = client.get(format!("{base_url}/api/v1/health"));
    if !token.is_empty() {
        req = req.bearer_auth(token);
    }
    let resp = req.send().await?;
    let status = resp.status();
    if !status.is_success() {
        bail!("remote host returned HTTP {status}");
    }
    Ok(())
}
