//! The rules block That Thing writes into each AI app's global instructions file, so
//! agents know when to call its MCP tools.
//!
//! The block sits between [`RULES_START`] and [`RULES_END`]. Installing never touches a
//! byte outside it, apart from the separator it adds, and removing it restores the file
//! exactly:
//! - a missing or empty file becomes the block plus a newline; removing the block from
//!   such a file deletes the file again (an empty file that existed before is deleted too);
//! - a file ending in a newline gets a blank line, the block and a newline;
//! - a file without a final newline gets a blank line and the block, with no final newline,
//!   so removal can tell the two cases apart.
//!
//! Files that use CRLF get CRLF inside the block and in the separator.

use crate::adapters::harness_detected;
use crate::fs_util::{SymlinkPolicy, atomic_write};
use anyhow::{Context, Result, bail};
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use thatthing_protocol::{HarnessId, RulesStatus, RulesTarget};

pub const RULES_START: &str = "<!-- thatthing:rules:start -->";
pub const RULES_END: &str = "<!-- thatthing:rules:end -->";

pub const RULES_TEXT: &str = "## That Thing (my personal library)
- When a task touches one of my projects, call brain_recall first with a one-line task description and the project name. Say which saves you used.
- Before answering questions about me, my preferences or my plans, call brain_profile_get.
- When I say \"remember\" or \"save\", or share a link with a reason, call brain_capture with my reason as the intent. Ask for the reason if I gave none.
- When a task ends in a decision, a fix for a repeated problem, or a changed plan, propose one capture. Save it only after I say yes.
- Update ongoing notes by their key (project/<slug>/plan) instead of adding copies.
- Never save secrets, credentials or other people's private data.";

/// Every app the rules cover, in the order the app lists them.
const TARGET_ORDER: [HarnessId; 7] = [
    HarnessId::ClaudeCode,
    HarnessId::Codex,
    HarnessId::OpenCode,
    HarnessId::Antigravity,
    HarnessId::Windsurf,
    HarnessId::Cursor,
    HarnessId::ClaudeDesktop,
];

/// The global instructions file for `harness`, or `None` when the app keeps its rules
/// in a settings screen.
pub fn rules_file(home: &Path, harness: &HarnessId) -> Option<PathBuf> {
    match harness {
        HarnessId::ClaudeCode => Some(home.join(".claude").join("CLAUDE.md")),
        HarnessId::Codex => Some(home.join(".codex").join("AGENTS.md")),
        HarnessId::OpenCode => Some(home.join(".config").join("opencode").join("AGENTS.md")),
        // Both standalone Antigravity (`agy`) and T3 Code's Antigravity ACP profile read
        // `~/.gemini/AGENTS.md` (T3 Code does not link `~/.gemini/config/AGENTS.md`).
        HarnessId::Antigravity => Some(home.join(".gemini").join("AGENTS.md")),
        HarnessId::Windsurf => Some(
            home.join(".codeium")
                .join("windsurf")
                .join("memories")
                .join("global_rules.md"),
        ),
        _ => None,
    }
}

fn paste_into(harness: &HarnessId) -> Option<&'static str> {
    match harness {
        HarnessId::ClaudeDesktop => Some("Settings > Profile > personal preferences"),
        HarnessId::Cursor => Some("Cursor Settings > Rules > User Rules"),
        _ => None,
    }
}

/// Every app That Thing knows, with whether it is installed and whether the block is in
/// its rules file.
pub fn rules_status(home: &Path) -> RulesStatus {
    let targets = TARGET_ORDER
        .iter()
        .map(|h| {
            let file = rules_file(home, h);
            let (installed, error) = match file.as_deref().map(status) {
                Some(Ok(installed)) => (installed, None),
                Some(Err(e)) => (false, Some(format!("{e:#}"))),
                None => (false, None),
            };
            RulesTarget {
                harness: h.clone(),
                display_name: h.display_name().to_string(),
                detected: harness_detected(home, h),
                file: file.map(|p| p.to_string_lossy().to_string()),
                installed,
                paste_into: paste_into(h).map(str::to_string),
                error,
            }
        })
        .collect();
    RulesStatus {
        text: RULES_TEXT.to_string(),
        start_marker: RULES_START.to_string(),
        end_marker: RULES_END.to_string(),
        targets,
    }
}

/// Parses app slugs, rejecting names That Thing does not know.
pub fn parse_rules_harnesses(slugs: &[String]) -> Result<Vec<HarnessId>> {
    slugs
        .iter()
        .map(|s| {
            let h = HarnessId::parse(s);
            if TARGET_ORDER.contains(&h) {
                Ok(h)
            } else {
                bail!("unknown harness {s}")
            }
        })
        .collect()
}

/// Writes the block for `harnesses`, or for every installed app with a rules file when
/// the list is empty. Failures are reported per app in `error`.
pub fn install_rules(home: &Path, harnesses: &[HarnessId]) -> RulesStatus {
    change_rules(home, harnesses, true)
}

/// Removes the block for `harnesses`, or from every rules file when the list is empty.
pub fn remove_rules(home: &Path, harnesses: &[HarnessId]) -> RulesStatus {
    change_rules(home, harnesses, false)
}

fn change_rules(home: &Path, harnesses: &[HarnessId], install_block: bool) -> RulesStatus {
    let mut errors = Vec::new();
    for h in &TARGET_ORDER {
        let Some(file) = rules_file(home, h) else {
            continue;
        };
        let chosen = if harnesses.is_empty() {
            !install_block || harness_detected(home, h)
        } else {
            harnesses.contains(h)
        };
        if !chosen {
            continue;
        }
        let res = if install_block {
            install(&file)
        } else {
            remove(&file).map(|_| ())
        };
        if let Err(e) = res {
            errors.push((h.clone(), format!("{e:#}")));
        }
    }
    let mut out = rules_status(home);
    for (h, err) in errors {
        if let Some(t) = out.targets.iter_mut().find(|t| t.harness == h) {
            t.error = Some(err);
        }
    }
    out
}

fn read_optional(path: &Path) -> Result<Option<String>> {
    match fs::read_to_string(path) {
        Ok(s) => Ok(Some(s)),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e).with_context(|| format!("failed to read {}", path.display())),
    }
}

/// Byte range of the first block, from the start marker to the end of the end marker.
fn find_block(text: &str) -> Result<Option<(usize, usize)>> {
    let Some(start) = text.find(RULES_START) else {
        return Ok(None);
    };
    let after = start + RULES_START.len();
    let Some(rel_end) = text[after..].find(RULES_END) else {
        bail!(
            "found the That Thing rules start marker without an end marker; fix the file by hand"
        );
    };
    Ok(Some((start, after + rel_end + RULES_END.len())))
}

fn render_block(nl: &str) -> String {
    let body = RULES_TEXT.replace('\n', nl);
    format!("{RULES_START}{nl}{body}{nl}{RULES_END}")
}

fn newline_of(text: &str) -> &'static str {
    if text.contains("\r\n") { "\r\n" } else { "\n" }
}

fn trailing_newline(text: &str) -> &'static str {
    if text.ends_with("\r\n") {
        "\r\n"
    } else if text.ends_with('\n') {
        "\n"
    } else {
        ""
    }
}

/// The file with the block added, or its contents brought up to date.
pub fn with_rules_block(text: &str) -> Result<String> {
    if let Some((start, end)) = find_block(text)? {
        let nl = newline_of(&text[start..end]);
        return Ok(format!(
            "{}{}{}",
            &text[..start],
            render_block(nl),
            &text[end..]
        ));
    }
    let nl = newline_of(text);
    let block = render_block(nl);
    Ok(if text.is_empty() {
        format!("{block}{nl}")
    } else if trailing_newline(text).is_empty() {
        format!("{text}{nl}{nl}{block}")
    } else {
        format!("{text}{nl}{block}{nl}")
    })
}

/// The file without the first block and the separator `with_rules_block` added.
/// Returns `None` when there is no block.
fn without_first_block(text: &str) -> Result<Option<String>> {
    let Some((start, end)) = find_block(text)? else {
        return Ok(None);
    };
    let mut before = &text[..start];
    let mut after = &text[end..];
    let after_nl = if after.starts_with("\r\n") {
        "\r\n"
    } else if after.starts_with('\n') {
        "\n"
    } else {
        ""
    };
    after = &after[after_nl.len()..];
    if after.is_empty() {
        // Block at the end: drop the blank line before it. Without a final newline after the
        // block, the original file had no final newline either, so drop both newlines.
        let first = trailing_newline(before);
        if !first.is_empty() {
            let rest = &before[..before.len() - first.len()];
            let second = trailing_newline(rest);
            if !second.is_empty() {
                before = if after_nl.is_empty() {
                    &rest[..rest.len() - second.len()]
                } else {
                    rest
                };
            }
        }
    }
    Ok(Some(format!("{before}{after}")))
}

/// Adds the block to `path`, or brings its text up to date. Creates the file and its
/// folders when missing and follows symlinks. Writes nothing when already current.
pub fn install(path: &Path) -> Result<()> {
    let current = read_optional(path)?;
    let text = current.as_deref().unwrap_or("");
    let updated = with_rules_block(text)?;
    if current.as_deref() == Some(updated.as_str()) {
        return Ok(());
    }
    atomic_write(path, updated.as_bytes(), None, SymlinkPolicy::Follow)
}

/// Removes the block from `path`. Returns whether there was one. A file left empty is
/// deleted (a symlinked file is emptied instead).
pub fn remove(path: &Path) -> Result<bool> {
    let Some(text) = read_optional(path)? else {
        return Ok(false);
    };
    let Some(updated) = without_first_block(&text)? else {
        return Ok(false);
    };
    let is_plain_file = fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_file());
    if updated.is_empty() && is_plain_file {
        fs::remove_file(path).with_context(|| format!("failed to delete {}", path.display()))?;
    } else {
        atomic_write(path, updated.as_bytes(), None, SymlinkPolicy::Follow)?;
    }
    Ok(true)
}

/// Whether `path` holds the block.
pub fn status(path: &Path) -> Result<bool> {
    Ok(match read_optional(path)? {
        Some(text) => find_block(&text)?.is_some(),
        None => false,
    })
}

/// The text with every That Thing rules block removed, for reading a user's own
/// instructions. A start marker without an end marker drops the rest of the text.
pub fn strip_rules_block(text: &str) -> String {
    let mut out = text.to_string();
    loop {
        match without_first_block(&out) {
            Ok(Some(next)) => out = next,
            Ok(None) => return out,
            Err(_) => {
                let start = out.find(RULES_START).unwrap_or(out.len());
                out.truncate(start);
                return out;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    fn round_trip(original: Option<&str>) {
        let tmp = TempDir::new().unwrap();
        let path = tmp.path().join("nested/dir/AGENTS.md");
        if let Some(text) = original {
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(&path, text).unwrap();
        }
        install(&path).unwrap();
        assert!(status(&path).unwrap());
        let once = fs::read(&path).unwrap();
        install(&path).unwrap();
        assert_eq!(fs::read(&path).unwrap(), once, "install twice == once");
        assert!(remove(&path).unwrap());
        assert!(!status(&path).unwrap());
        match original {
            Some(text) if !text.is_empty() => {
                assert_eq!(fs::read_to_string(&path).unwrap(), text, "{text:?}")
            }
            _ => assert!(!path.exists(), "a file we emptied is deleted"),
        }
        assert!(!remove(&path).unwrap());
    }

    #[test]
    fn install_then_remove_restores_the_exact_bytes() {
        round_trip(Some("# Me\n\nI like Rust.\n"));
        round_trip(Some("# Me\n\nI like Rust."));
        round_trip(Some("# Me\r\n\r\nI like Rust.\r\n"));
        round_trip(Some("# Me\r\n\r\nI like Rust."));
        round_trip(Some("ends with a blank line\n\n"));
        round_trip(Some("\n"));
        round_trip(Some(""));
        round_trip(None);
    }

    #[test]
    fn block_layout_and_crlf() {
        let out = with_rules_block("a\n").unwrap();
        assert_eq!(out, format!("a\n\n{}\n", render_block("\n")));
        let out = with_rules_block("a").unwrap();
        assert_eq!(out, format!("a\n\n{}", render_block("\n")));
        let out = with_rules_block("a\r\nb\r\n").unwrap();
        assert!(out.ends_with(&format!("{RULES_END}\r\n")));
        assert!(!out.replace("\r\n", "").contains('\n'), "CRLF throughout");
        assert_eq!(
            with_rules_block("").unwrap(),
            format!("{}\n", render_block("\n"))
        );
    }

    #[test]
    fn install_replaces_an_outdated_block_in_place() {
        let tmp = TempDir::new().unwrap();
        let path = tmp.path().join("CLAUDE.md");
        let old = format!("top\n\n{RULES_START}\nold rule\n{RULES_END}\n\nbottom\n");
        fs::write(&path, &old).unwrap();
        install(&path).unwrap();
        let new = fs::read_to_string(&path).unwrap();
        assert_eq!(
            new,
            format!("top\n\n{}\n\nbottom\n", render_block("\n")),
            "only the block changed"
        );
        assert!(!new.contains("old rule"));
    }

    #[test]
    fn remove_keeps_text_written_after_the_block() {
        let tmp = TempDir::new().unwrap();
        let path = tmp.path().join("AGENTS.md");
        fs::write(&path, "mine\n").unwrap();
        install(&path).unwrap();
        let mut text = fs::read_to_string(&path).unwrap();
        text.push_str("added later\n");
        fs::write(&path, &text).unwrap();
        remove(&path).unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), "mine\n\nadded later\n");
    }

    #[test]
    fn unterminated_block_is_an_error_and_is_not_written() {
        let tmp = TempDir::new().unwrap();
        let path = tmp.path().join("AGENTS.md");
        let text = format!("x\n{RULES_START}\nhalf\n");
        fs::write(&path, &text).unwrap();
        assert!(install(&path).is_err());
        assert!(remove(&path).is_err());
        assert_eq!(fs::read_to_string(&path).unwrap(), text);
    }

    #[cfg(unix)]
    #[test]
    fn writes_through_a_symlink() {
        let tmp = TempDir::new().unwrap();
        let real = tmp.path().join("dotfiles/AGENTS.md");
        fs::create_dir_all(real.parent().unwrap()).unwrap();
        fs::write(&real, "real\n").unwrap();
        let link = tmp.path().join("AGENTS.md");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        install(&link).unwrap();
        assert!(
            fs::symlink_metadata(&link)
                .unwrap()
                .file_type()
                .is_symlink()
        );
        assert!(fs::read_to_string(&real).unwrap().contains(RULES_START));
        remove(&link).unwrap();
        assert_eq!(fs::read_to_string(&real).unwrap(), "real\n");
    }

    #[test]
    fn strip_removes_every_block() {
        let text = format!("mine\n\n{}\n", render_block("\n"));
        assert_eq!(strip_rules_block(&text), "mine\n");
        assert_eq!(strip_rules_block("plain"), "plain");
        assert_eq!(
            strip_rules_block(&format!("keep\n{RULES_START}\nrest")),
            "keep\n"
        );
    }

    #[test]
    fn status_install_and_remove_cover_detected_apps() {
        let tmp = TempDir::new().unwrap();
        let home = tmp.path();
        fs::create_dir_all(home.join(".claude")).unwrap();
        fs::create_dir_all(home.join(".codex")).unwrap();
        fs::write(home.join(".claude/CLAUDE.md"), "# Mine\n").unwrap();

        let before = rules_status(home);
        let claude = &before.targets[0];
        assert_eq!(
            (claude.harness.as_str(), claude.detected, claude.installed),
            ("claude-code", true, false)
        );
        let cursor = before
            .targets
            .iter()
            .find(|t| t.harness == HarnessId::Cursor)
            .unwrap();
        assert!(cursor.file.is_none() && cursor.paste_into.is_some());

        let after = install_rules(home, &[]);
        let installed: Vec<_> = after
            .targets
            .iter()
            .filter(|t| t.installed)
            .map(|t| t.harness.as_str())
            .collect();
        assert_eq!(installed, ["claude-code", "codex"]);
        assert!(!home.join(".config/opencode/AGENTS.md").exists());

        let removed = remove_rules(home, &[HarnessId::Codex]);
        assert!(removed.targets[0].installed);
        assert!(!home.join(".codex/AGENTS.md").exists());
        remove_rules(home, &[]);
        assert_eq!(
            fs::read_to_string(home.join(".claude/CLAUDE.md")).unwrap(),
            "# Mine\n"
        );
        assert!(parse_rules_harnesses(&["nope".into()]).is_err());
        assert_eq!(
            parse_rules_harnesses(&["claude".into()]).unwrap(),
            [HarnessId::ClaudeCode]
        );
        assert_eq!(
            rules_file(home, &HarnessId::Antigravity),
            Some(home.join(".gemini").join("AGENTS.md"))
        );
    }
}
