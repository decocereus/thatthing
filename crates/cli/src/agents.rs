use anyhow::{Result, bail};
use clap::Subcommand;
use clap::builder::BoolishValueParser;
use std::path::Path;
use thatthing_core::{
    FileLock, VaultPaths, create_remote_client, list_remote_clients, load_or_init_config,
    revoke_remote_client, rotate_remote_client,
};
use thatthing_mcp::audit::{self, AuditQuery};
use thatthing_mcp::policy::{
    AgentPolicyFile, DEFAULT_PROFILE, EffectivePolicy, ProfileAccess, load_policy_file,
    normalize_space, policy_path, save_policy_file, validate_profile_name,
};

#[derive(Subcommand)]
pub enum AgentsCommand {
    /// List agent profiles and what each one may do
    List {
        #[arg(long)]
        json: bool,
    },
    /// Create or change a profile. `default` covers the shared remote token, local HTTP and any connection
    /// without --profile
    Set {
        /// Profile name, e.g. claude-code, codex, cursor, or `default`
        name: String,
        #[arg(long, value_parser = BoolishValueParser::new())]
        read: Option<bool>,
        #[arg(long, value_parser = BoolishValueParser::new())]
        write: Option<bool>,
        #[arg(long, value_parser = BoolishValueParser::new())]
        delete: Option<bool>,
        #[arg(long, value_parser = BoolishValueParser::new())]
        video: Option<bool>,
        /// none, read or write access to profile.md
        #[arg(long = "profile-access")]
        profile_access: Option<String>,
        /// Comma-separated space slugs this profile may see and change
        #[arg(long, value_delimiter = ',', conflicts_with = "all_spaces")]
        spaces: Option<Vec<String>>,
        /// Allow every space
        #[arg(long)]
        all_spaces: bool,
    },
    /// Remove a profile so it falls back to `default`
    Remove { name: String },
    /// Give a remote MCP client its own token and permissions
    Token {
        #[command(subcommand)]
        command: TokenCommand,
    },
    /// Show what agents read recently (add --all for every tool call)
    Reads {
        #[arg(long)]
        profile: Option<String>,
        /// Include writes, deletes and other tool calls
        #[arg(long)]
        all: bool,
        /// Only calls the policy blocked
        #[arg(long)]
        denied: bool,
        #[arg(short, long, default_value_t = 20)]
        limit: usize,
        #[arg(long)]
        json: bool,
    },
}

#[derive(Subcommand)]
pub enum TokenCommand {
    /// Create a token for one remote client. It is printed once and can't be read again
    Create {
        /// Client name, e.g. zuko. `thing agents set <name>` controls what it may do
        name: String,
        #[arg(long)]
        json: bool,
    },
    /// List remote clients and when each was last seen
    List {
        #[arg(long)]
        json: bool,
    },
    /// Replace a client's token. The old one stops working at once
    Rotate {
        name: String,
        #[arg(long)]
        json: bool,
    },
    /// Stop a client's token from working
    Revoke { name: String },
}

fn run_token(paths: &VaultPaths, command: TokenCommand) -> Result<()> {
    let show = |name: &str, token: &str, json: bool| {
        if json {
            println!("{}", serde_json::json!({ "name": name, "token": token }));
        } else {
            println!("{token}");
            eprintln!("Copy this token now. It is not stored and can't be shown again.");
        }
    };
    match command {
        TokenCommand::Create { name, json } => {
            validate_profile_name(&name)?;
            let token = create_remote_client(paths, &name)?;
            show(&name, &token, json);
            if !json {
                let policy = EffectivePolicy::resolve(paths, Some(&name));
                match policy.rule() {
                    Some(rule) => eprintln!(
                        "{name} may use: {}. Change it with `thing agents set {name}`.",
                        rule.summary()
                    ),
                    None => {
                        eprintln!("The agent policy file is invalid, so every call is refused.")
                    }
                }
            }
        }
        TokenCommand::Rotate { name, json } => {
            show(&name, &rotate_remote_client(paths, &name)?, json);
        }
        TokenCommand::Revoke { name } => {
            revoke_remote_client(paths, &name)?;
            println!(
                "Revoked `{name}`. Its permissions are kept; `thing agents remove {name}` deletes them."
            );
        }
        TokenCommand::List { json } => {
            let clients = list_remote_clients(paths)?;
            if json {
                println!("{}", serde_json::to_string_pretty(&clients)?);
                return Ok(());
            }
            if clients.is_empty() {
                println!("No remote clients yet. Add one with `thing agents token create <name>`.");
            }
            for c in clients {
                let seen = c.last_seen.map_or("never".to_string(), |t| {
                    t.with_timezone(&chrono::Local)
                        .format("%Y-%m-%d %H:%M")
                        .to_string()
                });
                let kind = if c.created_at.is_none() {
                    " (shared token)"
                } else {
                    ""
                };
                println!("  {:<16} last seen {seen}{kind}", c.name);
            }
        }
    }
    Ok(())
}

pub fn run(vault_root: &Path, command: AgentsCommand) -> Result<()> {
    let (paths, cfg) = load_or_init_config(vault_root)?;
    match command {
        AgentsCommand::List { json } => {
            let file = load_policy_file(&paths)?;
            if json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&serde_json::json!({
                        "path": policy_path(&paths),
                        "configured": file.is_some(),
                        "policy": file,
                        "remote_clients": list_remote_clients(&paths)?,
                    }))?
                );
                return Ok(());
            }
            println!("Policy file: {}", policy_path(&paths).display());
            let Some(file) = file else {
                println!(
                    "Not configured: every agent has full access. Run `thing agents set default` to start with read-only defaults."
                );
                return Ok(());
            };
            println!("  {:<16} {}", DEFAULT_PROFILE, file.default.summary());
            for (name, rule) in &file.profiles {
                println!("  {:<16} {}", name, rule.summary());
            }
            println!("Profiles not listed use `default`.");
        }
        AgentsCommand::Set {
            name,
            read,
            write,
            delete,
            video,
            profile_access,
            spaces,
            all_spaces,
        } => {
            validate_profile_name(&name)?;
            let access = profile_access
                .as_deref()
                .map(|raw| {
                    ProfileAccess::parse(raw).ok_or_else(|| {
                        anyhow::anyhow!("--profile-access must be none, read or write")
                    })
                })
                .transpose()?;
            let _lock = FileLock::acquire(&paths.local_state_dir.join("agent-policy.lock"))?;
            let mut file = load_policy_file(&paths)?.unwrap_or_default();
            let rule = file.rule_mut(&name);
            if let Some(v) = read {
                rule.read = v;
            }
            if let Some(v) = write {
                rule.write = v;
            }
            if let Some(v) = delete {
                rule.delete = v;
            }
            if let Some(v) = video {
                rule.video = v;
            }
            if let Some(v) = access {
                rule.profile = v;
            }
            if all_spaces {
                rule.spaces = vec!["*".into()];
            } else if let Some(list) = spaces {
                let list: Vec<String> = list
                    .iter()
                    .map(|s| normalize_space(s))
                    .filter(|s| !s.is_empty())
                    .collect();
                for slug in &list {
                    if slug != "*" && !cfg.spaces.iter().any(|d| d.slug == *slug) {
                        eprintln!("warning: space `{slug}` does not exist yet");
                    }
                }
                rule.spaces = list;
            }
            let summary = rule.summary();
            let path = save_policy_file(&paths, &file)?;
            println!("{name}: {summary}");
            println!("Saved {}", path.display());
        }
        AgentsCommand::Remove { name } => {
            if name == DEFAULT_PROFILE {
                bail!(
                    "`default` cannot be removed; delete {} to turn permissions off",
                    policy_path(&paths).display()
                );
            }
            let _lock = FileLock::acquire(&paths.local_state_dir.join("agent-policy.lock"))?;
            let mut file: AgentPolicyFile = load_policy_file(&paths)?.unwrap_or_default();
            if file.profiles.remove(&name).is_none() {
                bail!("no profile named `{name}`");
            }
            save_policy_file(&paths, &file)?;
            println!("Removed `{name}`; it now uses `default`.");
        }
        AgentsCommand::Token { command } => run_token(&paths, command)?,
        AgentsCommand::Reads {
            profile,
            all,
            denied,
            limit,
            json,
        } => {
            let entries = audit::recent(
                &paths,
                &AuditQuery {
                    profile,
                    reads_only: !all && !denied,
                    denied_only: denied,
                    limit,
                },
            )?;
            if json {
                println!("{}", serde_json::to_string_pretty(&entries)?);
                return Ok(());
            }
            if entries.is_empty() {
                println!("No agent activity recorded yet.");
                return Ok(());
            }
            for e in entries {
                let who = match &e.client {
                    Some(client) if client != &e.profile => format!("{} ({client})", e.profile),
                    _ => e.profile.clone(),
                };
                let ids = if e.captures.is_empty() {
                    String::new()
                } else {
                    let shown: Vec<String> = e
                        .captures
                        .iter()
                        .take(3)
                        .map(|id| id.chars().take(8).collect())
                        .collect();
                    let more = e.captures.len().saturating_sub(shown.len());
                    if more > 0 {
                        format!(" {} +{more}", shown.join(","))
                    } else {
                        format!(" {}", shown.join(","))
                    }
                };
                let verdict = if e.allowed { "ok" } else { "DENIED" };
                print!("{}  {:<24} {:<22} {verdict}{ids}", e.ts, who, e.tool);
                match e.reason {
                    Some(reason) => println!("  {reason}"),
                    None => println!(),
                }
            }
        }
    }
    Ok(())
}
