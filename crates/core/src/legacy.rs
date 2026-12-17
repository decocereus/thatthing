//! Names, paths and ids from before the product was renamed That Thing (it was called
//! Engram), and the one-time migration that moves an existing install onto the new ones.
//! This is the only Rust module that knows the old names.
//!
//! [`resolve_vault_root`] runs before anything opens the vault: the CLI (and so the daemon
//! and the stdio MCP server) and the tunnel helper call it first. It:
//! - moves the default vault `~/Engram` to `~/ThatThing` with one same-volume rename. When
//!   `~/ThatThing` already holds files it refuses, logs an error and keeps using `~/Engram`;
//! - renames `engram.toml` to `thatthing.toml` (and fixes `vault_dir` inside it), `.engram`
//!   to `.thatthing`, and the `.engram/` line in the vault's `.gitignore`, in whichever vault
//!   is opened. A vault the user put somewhere else keeps its location;
//! - maps `--vault ~/Engram` to `~/ThatThing` once the folder has moved. No symlink is left;
//! - after it changed something, points the MCP entries that already ran That Thing, and the
//!   Claude Code hook if it is installed, at the current binary and vault. A pre-rename
//!   `engram` entry is replaced only when it launched our server. With sync on, it moves the
//!   sync token from the old Keychain service to the new one.
//!
//! Each step checks the disk first, so running it again changes nothing, and it holds a lock
//! so processes that start together (agents launching `thing mcp`, the app's daemon) migrate
//! once. Failures never stop the vault from opening: each is logged and the old location is
//! used instead.

use crate::adapters::{BINARY_NAME, harnesses_running_our_server, register_mcp};
use crate::claude_hook::{claude_hook_command, claude_hook_status, install_claude_hook};
use crate::config::{
    CONFIG_FILE_NAME, STATE_DIR_NAME, VAULT_ENV, VaultPaths, default_vault_dir,
    default_vault_dir_in, expand_tilde, load_config,
};
use crate::fs_util::{FileLock, SymlinkPolicy, atomic_write};
use crate::keychain::SecretStore;
use anyhow::{Context, Result};
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use thatthing_protocol::HarnessId;

/// The default vault folder's name in the home folder before the rename.
pub const LEGACY_VAULT_DIR_NAME: &str = "Engram";
/// The vault settings file before the rename.
pub const LEGACY_CONFIG_FILE_NAME: &str = "engram.toml";
/// The vault's local-only folder before the rename.
pub const LEGACY_STATE_DIR_NAME: &str = ".engram";
/// The MCP server name older builds registered in each app's config.
pub const LEGACY_MCP_SERVER_NAME: &str = "engram";
/// The CLI binary's name in older builds.
pub const LEGACY_BINARY_NAME: &str = "engram";
/// The Keychain service older builds kept the sync token under.
pub const LEGACY_SYNC_TOKEN_SERVICE: &str = "ai.engram.sync";

/// What [`migrate`] found and did.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Migration {
    /// The vault folder to open.
    pub root: PathBuf,
    /// The old default folder, when it moved to `root` in this run.
    pub moved_from: Option<PathBuf>,
    /// Whether files inside the vault were renamed in this run.
    pub renamed_files: bool,
    /// Apps whose MCP entry now points at the current binary and vault.
    pub agents_updated: Vec<HarnessId>,
    /// Whether the Claude Code hook was pointed at the current binary and vault.
    pub hook_updated: bool,
    /// Whether a sync token moved to the new Keychain service.
    pub sync_token_moved: bool,
    /// Problems the migration worked around. Each one is also printed to stderr.
    pub warnings: Vec<String>,
}

impl Migration {
    fn warn(&mut self, message: String) {
        self.warnings.push(message);
    }

    fn migrated(&self) -> bool {
        self.moved_from.is_some() || self.renamed_files
    }
}

/// The vault folder to open for `requested` (`--vault`, else `$THATTHING_VAULT`, else
/// `~/ThatThing`), after migrating an install from before the rename. Prints what it moved
/// and every problem to stderr, which the app's daemon log keeps.
pub fn resolve_vault_root(requested: Option<PathBuf>) -> PathBuf {
    let requested = requested
        .map(|p| absolute(expand_tilde(&p.to_string_lossy())))
        .or_else(env_vault);
    let Some(home) = dirs::home_dir() else {
        return requested.unwrap_or_else(default_vault_dir);
    };
    let m = migrate(
        &home,
        requested.as_deref(),
        our_binary().as_deref(),
        &SecretStore::from_env(),
    );
    if let Some(from) = &m.moved_from {
        eprintln!(
            "That Thing: moved your library from {} to {}",
            from.display(),
            m.root.display()
        );
    } else if m.renamed_files {
        eprintln!(
            "That Thing: renamed the settings files in {} for the new name",
            m.root.display()
        );
    }
    if !m.agents_updated.is_empty() {
        let names: Vec<&str> = m.agents_updated.iter().map(HarnessId::as_str).collect();
        eprintln!(
            "That Thing: pointed these apps at the moved library: {}",
            names.join(", ")
        );
    }
    for w in &m.warnings {
        eprintln!("That Thing: ERROR during the move from the old name: {w}");
    }
    m.root
}

fn env_vault() -> Option<PathBuf> {
    let raw = std::env::var(VAULT_ENV).ok()?;
    let trimmed = raw.trim();
    (!trimmed.is_empty()).then(|| absolute(expand_tilde(trimmed)))
}

fn absolute(path: PathBuf) -> PathBuf {
    if path.is_absolute() {
        return path;
    }
    std::env::current_dir()
        .map(|cwd| cwd.join(&path))
        .unwrap_or(path)
}

/// The `thing` binary agents should launch: this process when it is `thing`, else a `thing`
/// beside it (the tunnel helper ships next to it in the app bundle).
fn our_binary() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    if exe.file_name().is_some_and(|n| n == BINARY_NAME) {
        return Some(exe);
    }
    let sibling = exe.with_file_name(BINARY_NAME);
    sibling.is_file().then_some(sibling)
}

/// Migrates the install under `home` and returns the vault to open. `requested` is the
/// absolute vault path the caller asked for, `None` for the default. `thing_bin` is what
/// agent configs should launch; without it they are left alone.
pub fn migrate(
    home: &Path,
    requested: Option<&Path>,
    thing_bin: Option<&Path>,
    store: &SecretStore,
) -> Migration {
    let new_default = default_vault_dir_in(home);
    let old_default = home.join(LEGACY_VAULT_DIR_NAME);
    let target = requested.map_or_else(|| new_default.clone(), Path::to_path_buf);
    let mut m = Migration {
        root: target.clone(),
        ..Migration::default()
    };
    let wants_new_default = same_path(&target, &new_default);
    let wants_old_default = same_path(&target, &old_default);
    let default_needs_move = (wants_new_default || wants_old_default) && is_any_vault(&old_default);
    if !default_needs_move && !has_legacy_files(&target) {
        if wants_old_default && !old_default.exists() && is_vault(&new_default) {
            m.root = new_default;
        }
        return m;
    }

    let _lock = match FileLock::acquire(&lock_path(home)) {
        Ok(lock) => Some(lock),
        Err(e) => {
            m.warn(format!("could not take the migration lock: {e:#}"));
            None
        }
    };
    if wants_new_default || wants_old_default {
        m.root = settle_default(&mut m, &new_default, &old_default, wants_old_default);
    }
    match rename_files_in(&m.root, &mut m.warnings) {
        Ok(changed) => m.renamed_files = changed,
        Err(e) => m.warn(format!(
            "could not rename the old settings files in {}: {e:#}",
            m.root.display()
        )),
    }
    if m.migrated() {
        if let Err(e) = fix_vault_dir(&m.root) {
            m.warn(format!(
                "could not update vault_dir in {}: {e:#}",
                m.root.join(CONFIG_FILE_NAME).display()
            ));
        }
        follow_up(&mut m, home, thing_bin, store);
    }
    m
}

/// Decides between the old and new default folders, moving the old one when the new one is
/// free. Returns the folder to open.
fn settle_default(
    m: &mut Migration,
    new_default: &Path,
    old_default: &Path,
    asked_for_old: bool,
) -> PathBuf {
    if !old_default.exists() {
        return if asked_for_old && !is_vault(new_default) {
            old_default.to_path_buf()
        } else {
            new_default.to_path_buf()
        };
    }
    if !is_any_vault(old_default) {
        // A folder of the user's that happens to have the old name.
        return if asked_for_old {
            old_default.to_path_buf()
        } else {
            new_default.to_path_buf()
        };
    }
    if dir_has_entries(new_default) {
        m.warn(format!(
            "refusing to move {} to {} because {} already has files. Using {} where it is. \
             Merge or remove one of the two folders, then restart That Thing.",
            old_default.display(),
            new_default.display(),
            new_default.display(),
            if is_vault(new_default) && !asked_for_old {
                new_default.display()
            } else {
                old_default.display()
            },
        ));
        return if is_vault(new_default) && !asked_for_old {
            new_default.to_path_buf()
        } else {
            old_default.to_path_buf()
        };
    }
    if let Err(e) = remove_empty_dir(new_default) {
        m.warn(format!(
            "could not clear the empty {}: {e:#}. Using {} where it is.",
            new_default.display(),
            old_default.display()
        ));
        return old_default.to_path_buf();
    }
    match fs::rename(old_default, new_default) {
        Ok(()) => {
            m.moved_from = Some(old_default.to_path_buf());
            new_default.to_path_buf()
        }
        Err(e) => {
            m.warn(format!(
                "could not move {} to {}: {e}. Using {} where it is.",
                old_default.display(),
                new_default.display(),
                old_default.display()
            ));
            old_default.to_path_buf()
        }
    }
}

/// Renames the old settings file, local folder and `.gitignore` line inside `root`. Returns
/// whether anything changed. Never overwrites: when both names exist, the old one stays and
/// a warning says so.
fn rename_files_in(root: &Path, warnings: &mut Vec<String>) -> Result<bool> {
    let mut changed = false;

    let old_config = root.join(LEGACY_CONFIG_FILE_NAME);
    let new_config = root.join(CONFIG_FILE_NAME);
    if exists_no_follow(&old_config) {
        if exists_no_follow(&new_config) {
            warnings.push(format!(
                "{} and {} both exist; using {} and leaving the old file alone",
                old_config.display(),
                new_config.display(),
                new_config.display()
            ));
        } else {
            fs::rename(&old_config, &new_config)
                .with_context(|| format!("failed to rename {}", old_config.display()))?;
            changed = true;
        }
    }

    let old_state = root.join(LEGACY_STATE_DIR_NAME);
    let new_state = root.join(STATE_DIR_NAME);
    if old_state.is_dir() {
        if !exists_no_follow(&new_state) {
            fs::rename(&old_state, &new_state)
                .with_context(|| format!("failed to rename {}", old_state.display()))?;
            changed = true;
        } else {
            let mut left = Vec::new();
            for entry in fs::read_dir(&old_state)
                .with_context(|| format!("failed to read {}", old_state.display()))?
            {
                let entry = entry?;
                let dest = new_state.join(entry.file_name());
                if exists_no_follow(&dest) {
                    left.push(entry.file_name().to_string_lossy().to_string());
                } else {
                    fs::rename(entry.path(), &dest)
                        .with_context(|| format!("failed to move {}", entry.path().display()))?;
                    changed = true;
                }
            }
            if left.is_empty() {
                fs::remove_dir(&old_state)
                    .with_context(|| format!("failed to remove {}", old_state.display()))?;
                changed = true;
            } else {
                warnings.push(format!(
                    "{} and {} both have {}; kept the newer copies and left the old ones in {}",
                    old_state.display(),
                    new_state.display(),
                    left.join(", "),
                    old_state.display()
                ));
            }
        }
    }

    let gitignore = root.join(".gitignore");
    if let Ok(text) = fs::read_to_string(&gitignore) {
        let old_lines = [
            format!("{LEGACY_STATE_DIR_NAME}/"),
            LEGACY_STATE_DIR_NAME.to_string(),
        ];
        if text
            .lines()
            .any(|l| old_lines.contains(&l.trim().to_string()))
        {
            let mut updated: String = text
                .lines()
                .map(|l| {
                    if old_lines.contains(&l.trim().to_string()) {
                        format!("{STATE_DIR_NAME}/")
                    } else {
                        l.to_string()
                    }
                })
                .collect::<Vec<_>>()
                .join("\n");
            if text.ends_with('\n') {
                updated.push('\n');
            }
            atomic_write(&gitignore, updated.as_bytes(), None, SymlinkPolicy::Reject)?;
            changed = true;
        }
    }
    Ok(changed)
}

/// Points `vault_dir` in the settings file at `root`, keeping the rest of the file as it is.
fn fix_vault_dir(root: &Path) -> Result<()> {
    let path = root.join(CONFIG_FILE_NAME);
    let Ok(raw) = fs::read_to_string(&path) else {
        return Ok(());
    };
    let mut doc = raw
        .parse::<toml_edit::DocumentMut>()
        .with_context(|| format!("{} is not valid TOML", path.display()))?;
    let root_str = root.to_string_lossy().to_string();
    if doc.get("vault_dir").and_then(toml_edit::Item::as_str) == Some(root_str.as_str()) {
        return Ok(());
    }
    doc["vault_dir"] = toml_edit::value(root_str);
    atomic_write(
        &path,
        doc.to_string().as_bytes(),
        Some(0o600),
        SymlinkPolicy::Reject,
    )
}

/// After a migration: repoint agent configs and the Claude Code hook, and move the sync
/// token when sync is on.
fn follow_up(m: &mut Migration, home: &Path, thing_bin: Option<&Path>, store: &SecretStore) {
    let vault = m.root.to_string_lossy().to_string();
    match thing_bin {
        Some(bin) => {
            let bin = bin.to_string_lossy().to_string();
            for harness in harnesses_running_our_server(home) {
                match register_mcp(home, &harness, &bin, &vault) {
                    Ok(_) => m.agents_updated.push(harness),
                    Err(e) => m.warn(format!(
                        "could not update {}'s MCP config: {e:#}. Reconnect it in Settings > Agents.",
                        harness.display_name()
                    )),
                }
            }
            let command = claude_hook_command(&bin, &vault);
            if claude_hook_status(home, &command).installed {
                match install_claude_hook(home, &command) {
                    Ok(_) => m.hook_updated = true,
                    Err(e) => m.warn(format!("could not update the Claude Code hook: {e:#}")),
                }
            }
        }
        None => m.warn(
            "could not find the thing binary, so AI app configs still name the old folder. \
             Reconnect them in Settings > Agents."
                .into(),
        ),
    }

    let Ok(cfg) = load_config(&VaultPaths::from_root(&m.root)) else {
        return;
    };
    if let (true, Some(vault_id)) = (cfg.sync.enabled, cfg.sync.vault_id.as_deref()) {
        match store.move_sync_token(LEGACY_SYNC_TOKEN_SERVICE, vault_id, &cfg.device_id) {
            Ok(moved) => m.sync_token_moved = moved,
            Err(e) => m.warn(format!(
                "could not move the sync token to the new Keychain item: {e:#}. \
                 Sign in to sync again in Settings > Sync."
            )),
        }
    }
}

fn lock_path(home: &Path) -> PathBuf {
    let hash = blake3::hash(home.to_string_lossy().as_bytes()).to_hex();
    std::env::temp_dir().join(format!("thatthing-migrate-{}.lock", &hash[..16]))
}

fn exists_no_follow(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok()
}

fn is_vault(dir: &Path) -> bool {
    dir.join(CONFIG_FILE_NAME).is_file()
}

fn has_legacy_files(dir: &Path) -> bool {
    exists_no_follow(&dir.join(LEGACY_CONFIG_FILE_NAME)) || dir.join(LEGACY_STATE_DIR_NAME).is_dir()
}

fn is_any_vault(dir: &Path) -> bool {
    is_vault(dir) || has_legacy_files(dir)
}

/// Whether `dir` holds anything besides Finder's `.DS_Store`.
fn dir_has_entries(dir: &Path) -> bool {
    match fs::read_dir(dir) {
        Ok(entries) => entries
            .filter_map(Result::ok)
            .any(|e| e.file_name() != ".DS_Store"),
        Err(e) => e.kind() != ErrorKind::NotFound,
    }
}

/// Removes `dir` when it exists and holds at most a `.DS_Store`.
fn remove_empty_dir(dir: &Path) -> Result<()> {
    if !exists_no_follow(dir) {
        return Ok(());
    }
    let ds_store = dir.join(".DS_Store");
    if ds_store.is_file() {
        fs::remove_file(&ds_store)?;
    }
    fs::remove_dir(dir)?;
    Ok(())
}

/// Whether two paths name the same place, also when a parent is a symlink (`/tmp` and
/// `/private/tmp`) or the path does not exist yet. Paths with different final names are
/// told apart without touching the disk.
fn same_path(a: &Path, b: &Path) -> bool {
    a == b || (a.file_name() == b.file_name() && normalized(a) == normalized(b))
}

fn normalized(path: &Path) -> PathBuf {
    if let Ok(p) = fs::canonicalize(path) {
        return p;
    }
    match (path.parent(), path.file_name()) {
        (Some(parent), Some(name)) => fs::canonicalize(parent)
            .map(|p| p.join(name))
            .unwrap_or_else(|_| path.to_path_buf()),
        _ => path.to_path_buf(),
    }
}

#[cfg(test)]
#[path = "legacy_tests.rs"]
mod tests;
