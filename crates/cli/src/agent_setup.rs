//! `thing rules` and `thing hook`: write That Thing's rules block into AI apps' global
//! instructions, and the Claude Code session-start hook into ~/.claude/settings.json.

use anyhow::{Context, Result, bail};
use clap::Subcommand;
use std::path::{Path, PathBuf};
use thatthing_core::{
    claude_hook_command, claude_hook_status, install_claude_hook, install_rules,
    parse_rules_harnesses, remove_claude_hook, remove_rules, rules_status,
};
use thatthing_protocol::{HookStatus, RulesStatus};

#[derive(Subcommand)]
pub enum RulesCommand {
    /// Add the rules block (every installed app when no --harness is given)
    Install {
        /// claude-code, codex, opencode, antigravity or windsurf; repeat for several
        #[arg(long = "harness")]
        harnesses: Vec<String>,
        #[arg(long)]
        json: bool,
    },
    /// Remove the rules block (from every app when no --harness is given)
    Remove {
        #[arg(long = "harness")]
        harnesses: Vec<String>,
        #[arg(long)]
        json: bool,
    },
    /// Show where the rules block is installed
    Status {
        #[arg(long)]
        json: bool,
    },
}

#[derive(Subcommand)]
pub enum HookCommand {
    /// Add the Claude Code session-start hook
    Install {
        #[arg(long)]
        json: bool,
    },
    /// Remove the Claude Code session-start hook
    Remove {
        #[arg(long)]
        json: bool,
    },
    /// Show whether the hook is installed
    Status {
        #[arg(long)]
        json: bool,
    },
}

fn home() -> Result<PathBuf> {
    dirs::home_dir().context("could not find the home folder")
}

pub fn run_rules(command: RulesCommand) -> Result<()> {
    let home = home()?;
    let (status, json) = match command {
        RulesCommand::Install { harnesses, json } => (
            install_rules(&home, &parse_rules_harnesses(&harnesses)?),
            json,
        ),
        RulesCommand::Remove { harnesses, json } => (
            remove_rules(&home, &parse_rules_harnesses(&harnesses)?),
            json,
        ),
        RulesCommand::Status { json } => (rules_status(&home), json),
    };
    if json {
        println!("{}", serde_json::to_string_pretty(&status)?);
    } else {
        print_rules(&status);
    }
    if status.targets.iter().any(|t| t.error.is_some()) {
        bail!("some rules files could not be changed");
    }
    Ok(())
}

fn print_rules(status: &RulesStatus) {
    for t in &status.targets {
        let state = match (&t.error, t.installed, &t.file, &t.paste_into) {
            (Some(e), ..) => format!("error: {e}"),
            (None, true, ..) => "installed".to_string(),
            (None, false, Some(_), _) if t.detected => "not installed".to_string(),
            (None, false, Some(_), _) => "not installed (app not found)".to_string(),
            (None, false, None, Some(p)) => format!("paste the rules into {p}"),
            _ => String::new(),
        };
        let file = t.file.as_deref().unwrap_or("");
        println!("{:<15} {:<32} {file}", t.display_name, state);
    }
}

pub fn run_hook(vault_root: &Path, command: HookCommand) -> Result<()> {
    let home = home()?;
    let bin = std::env::current_exe()?;
    let vault = std::path::absolute(vault_root)?;
    let cmd = claude_hook_command(&bin.to_string_lossy(), &vault.to_string_lossy());
    let (status, json) = match command {
        HookCommand::Install { json } => (install_claude_hook(&home, &cmd)?, json),
        HookCommand::Remove { json } => (remove_claude_hook(&home, &cmd)?, json),
        HookCommand::Status { json } => (claude_hook_status(&home, &cmd), json),
    };
    if json {
        println!("{}", serde_json::to_string_pretty(&status)?);
    } else {
        print_hook(&status);
    }
    match status.error {
        Some(e) => bail!(e),
        None => Ok(()),
    }
}

fn print_hook(status: &HookStatus) {
    let state = if status.installed {
        "installed"
    } else {
        "not installed"
    };
    println!("Claude Code session-start hook: {state}");
    if status.installed {
        println!("  Context requires THING_CONTEXT_TOKEN and a matching named permission rule.");
    }
    println!("  settings: {}", status.settings_file);
    println!("  command:  {}", status.command);
}
