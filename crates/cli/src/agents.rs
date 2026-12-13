use anyhow::{Result, bail};
use clap::Subcommand;
use clap::builder::BoolishValueParser;
use engram_core::{FileLock, load_or_init_config};
use engram_mcp::audit::{self, AuditQuery};
use engram_mcp::policy::{
    AgentPolicyFile, DEFAULT_PROFILE, ProfileAccess, load_policy_file, normalize_space,
    policy_path, save_policy_file, validate_profile_name,
};
use std::path::Path;

#[derive(Subcommand)]
pub enum AgentsCommand {
    /// List agent profiles and what each one may do
    List {
        #[arg(long)]
        json: bool,
    },
    /// Create or change a profile. `default` covers HTTP and any connection without --profile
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
