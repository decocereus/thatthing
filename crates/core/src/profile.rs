use crate::captures::count_words;
use crate::config::VaultPaths;
use crate::fs_util::{FileLock, SymlinkPolicy, atomic_write};
use anyhow::{Context, Result, bail};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::fs;
use std::io::Read;

pub const MAX_PROFILE_BYTES: usize = 64 * 1024;

pub const PROFILE_INTERVIEW_VERSION: &str = "v1";

pub const DEFAULT_PROFILE_TEMPLATE: &str = "# About Me\n\n## Focus & Projects\n- \n\n## Tools & Taste\n- \n\n## Communication\n- \n\n## Working Constraints\n- \n";

pub const HARNESS_PROFILE_SNIPPET: &str = "## That Thing Personal Context\nWhen my personal background, active projects, preferred tools, or communication style would improve your answer, call `brain_profile_get` from the That Thing MCP server first. Only call `brain_profile_update` after showing me the proposed edit and getting my explicit confirmation.";

pub const PROFILE_INTERVIEW_PROMPT_V1: &str = r#"You are helping me build or update my personal context profile in That Thing (`~/Engram/profile.md`), which any AI harness connected to That Thing can read on demand via `brain_profile_get`.

Follow these rules strictly:
1. First call `brain_profile_get` to see what That Thing already knows so you never re-ask facts I already shared.
2. Interview me with ONE concise, concrete question per turn (5 to 7 turns total). No multi-part questionnaires, no filler, and no flattery.
3. Cover these five areas across the interview, skipping any already well-covered:
   - Role and current top priorities
   - Active projects and goals (names, status, what matters most)
   - Tools, languages, workflows, and aesthetic/quality taste
   - Communication style (length, tone, pushback, formatting)
   - Hard constraints or recurring rules agents should always respect
4. Never invent, extrapolate, or pad facts I did not state.
5. When you have enough signal, draft a concise Markdown profile (under 3,500 characters) using these exact top-level sections:
   - `# About Me`
   - `## Focus & Projects`
   - `## Tools & Taste`
   - `## Communication`
   - `## Working Constraints`
6. Show me the full draft and ask for my explicit confirmation (or edits) BEFORE calling `brain_profile_update`. Never write to `~/.claude/CLAUDE.md`, `~/.codex/AGENTS.md`, or any file outside That Thing's `brain_profile_update` tool.

Start now by calling `brain_profile_get` and asking your first single question."#;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ProfileSnapshot {
    pub exists: bool,
    pub path: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub updated_at: Option<String>,
    pub content: String,
    pub char_count: usize,
    pub word_count: usize,
    pub interview_prompt_version: String,
}

pub type ProfileFileLock = FileLock;

pub fn lock_profile(paths: &VaultPaths) -> Result<ProfileFileLock> {
    FileLock::acquire(&paths.local_state_dir.join("profile.lock"))
}

pub fn load_profile(paths: &VaultPaths) -> Result<ProfileSnapshot> {
    let path_str = paths.profile_file.to_string_lossy().into_owned();
    let mut opts = fs::OpenOptions::new();
    opts.read(true);
    #[cfg(target_os = "macos")]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.custom_flags(0x0100);
    }
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.custom_flags(0x20000);
    }
    let meta = match fs::symlink_metadata(&paths.profile_file) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Ok(ProfileSnapshot {
                exists: false,
                path: path_str,
                updated_at: None,
                content: String::new(),
                char_count: 0,
                word_count: 0,
                interview_prompt_version: PROFILE_INTERVIEW_VERSION.to_string(),
            });
        }
        Err(e) => {
            return Err(e)
                .with_context(|| format!("failed to inspect {}", paths.profile_file.display()));
        }
    };
    if !meta.file_type().is_file() {
        bail!(
            "refusing non-regular profile file {}",
            paths.profile_file.display()
        );
    }
    let mut file = opts
        .open(&paths.profile_file)
        .with_context(|| format!("failed to open {}", paths.profile_file.display()))?;
    let fd_meta = file
        .metadata()
        .with_context(|| format!("failed to stat {}", paths.profile_file.display()))?;
    if !fd_meta.file_type().is_file() {
        bail!(
            "refusing non-regular profile file {}",
            paths.profile_file.display()
        );
    }
    if fd_meta.len() as usize > MAX_PROFILE_BYTES {
        bail!("profile.md exceeds the {} byte limit", MAX_PROFILE_BYTES);
    }
    let mut bytes = Vec::new();
    file.by_ref()
        .take((MAX_PROFILE_BYTES + 1) as u64)
        .read_to_end(&mut bytes)
        .with_context(|| format!("failed to read {}", paths.profile_file.display()))?;
    if bytes.len() > MAX_PROFILE_BYTES {
        bail!("profile.md exceeds the {} byte limit", MAX_PROFILE_BYTES);
    }
    let content = String::from_utf8(bytes)
        .with_context(|| format!("{} is not valid UTF-8", paths.profile_file.display()))?;
    let updated_at = fd_meta
        .modified()
        .ok()
        .map(|t| DateTime::<Utc>::from(t).to_rfc3339());
    Ok(snapshot_from_content(path_str, content, updated_at))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProfileWriteOutcome {
    Saved(ProfileSnapshot),
    Conflict { current: ProfileSnapshot },
}

pub fn save_profile(paths: &VaultPaths, raw_content: &str) -> Result<ProfileSnapshot> {
    let _lock = lock_profile(paths)?;
    save_profile_locked(paths, raw_content)
}

pub fn save_profile_checked(
    paths: &VaultPaths,
    raw_content: &str,
    expected_updated_at: Option<Option<&str>>,
) -> Result<ProfileWriteOutcome> {
    let _lock = lock_profile(paths)?;
    if let Some(expected) = expected_updated_at {
        let current = load_profile(paths)?;
        if current.updated_at.as_deref() != expected {
            return Ok(ProfileWriteOutcome::Conflict { current });
        }
    }
    Ok(ProfileWriteOutcome::Saved(save_profile_locked(
        paths,
        raw_content,
    )?))
}

pub fn append_profile_section(
    paths: &VaultPaths,
    section: &str,
    entry: &str,
) -> Result<ProfileSnapshot> {
    let section = section.trim().trim_start_matches('#').trim();
    if section.is_empty()
        || section.contains('\n')
        || section.contains('\r')
        || section.chars().count() > 80
    {
        bail!("section must be a single non-empty heading line (at most 80 characters)");
    }
    let entry_clean = entry.trim();
    if entry_clean.is_empty() || entry_clean.contains('\n') || entry_clean.contains('\r') {
        bail!("entry must be a single non-empty line");
    }
    let bullet = if entry_clean.starts_with("- ") || entry_clean.starts_with("* ") {
        entry_clean.to_string()
    } else {
        format!("- {entry_clean}")
    };

    let _lock = lock_profile(paths)?;
    let existing = load_profile(paths)?;
    let next_content = insert_under_section(&existing.content, section, &bullet);
    save_profile_locked(paths, &next_content)
}

fn save_profile_locked(paths: &VaultPaths, raw_content: &str) -> Result<ProfileSnapshot> {
    if let Ok(meta) = fs::symlink_metadata(&paths.profile_file)
        && !meta.file_type().is_file()
    {
        bail!(
            "refusing to overwrite non-regular profile path {}",
            paths.profile_file.display()
        );
    }

    let trimmed = raw_content.replace("\r\n", "\n").replace('\r', "\n");
    if trimmed.trim().is_empty() {
        if paths.profile_file.exists() {
            fs::remove_file(&paths.profile_file)
                .with_context(|| format!("failed to remove {}", paths.profile_file.display()))?;
        }
        return Ok(ProfileSnapshot {
            exists: false,
            path: paths.profile_file.to_string_lossy().into_owned(),
            updated_at: None,
            content: String::new(),
            char_count: 0,
            word_count: 0,
            interview_prompt_version: PROFILE_INTERVIEW_VERSION.to_string(),
        });
    }

    let normalized = format!("{}\n", trimmed.trim_end());
    if normalized.len() > MAX_PROFILE_BYTES {
        bail!(
            "profile content exceeds the {} byte limit",
            MAX_PROFILE_BYTES
        );
    }

    atomic_write(
        &paths.profile_file,
        normalized.as_bytes(),
        Some(0o600),
        SymlinkPolicy::Reject,
    )?;

    let updated_at = fs::symlink_metadata(&paths.profile_file)
        .ok()
        .and_then(|m| m.modified().ok())
        .map(|t| DateTime::<Utc>::from(t).to_rfc3339());
    Ok(snapshot_from_content(
        paths.profile_file.to_string_lossy().into_owned(),
        normalized,
        updated_at,
    ))
}

fn snapshot_from_content(
    path: String,
    content: String,
    updated_at: Option<String>,
) -> ProfileSnapshot {
    let char_count = content.chars().count();
    let word_count = count_words(&content);
    ProfileSnapshot {
        exists: true,
        path,
        updated_at,
        content,
        char_count,
        word_count,
        interview_prompt_version: PROFILE_INTERVIEW_VERSION.to_string(),
    }
}

fn is_h2_matching(line: &str, target_lower: &str) -> bool {
    let t = line.trim();
    t.strip_prefix("##").is_some_and(|rest| {
        rest.starts_with(char::is_whitespace) && rest.trim().to_ascii_lowercase() == target_lower
    })
}

fn is_heading_h1_or_h2(line: &str) -> bool {
    let t = line.trim_start();
    t.strip_prefix("##")
        .or_else(|| t.strip_prefix('#'))
        .is_some_and(|rest| rest.starts_with(char::is_whitespace))
}

fn insert_under_section(existing: &str, section: &str, bullet: &str) -> String {
    let normalized = existing.replace("\r\n", "\n").replace('\r', "\n");
    if normalized.trim().is_empty() {
        return format!("# About Me\n\n## {section}\n{bullet}\n");
    }

    let lines: Vec<&str> = normalized.lines().collect();
    let target_lower = section.to_ascii_lowercase();
    let mut in_fence = false;
    let mut heading_idx = None;
    for (i, line) in lines.iter().enumerate() {
        if line.trim_start().starts_with("```") {
            in_fence = !in_fence;
            continue;
        }
        if !in_fence && is_h2_matching(line, &target_lower) {
            heading_idx = Some(i);
            break;
        }
    }

    let Some(start) = heading_idx else {
        return format!("{}\n\n## {section}\n{bullet}\n", normalized.trim_end());
    };

    let mut end = lines.len();
    in_fence = false;
    for (i, line) in lines.iter().enumerate().skip(start + 1) {
        if line.trim_start().starts_with("```") {
            in_fence = !in_fence;
            continue;
        }
        if !in_fence && is_heading_h1_or_h2(line) {
            end = i;
            break;
        }
    }

    let mut insert_at = end;
    while insert_at > start + 1 && lines[insert_at - 1].trim().is_empty() {
        insert_at -= 1;
    }

    let replace_placeholder =
        insert_at == start + 2 && matches!(lines[start + 1].trim(), "-" | "*");

    let mut out: Vec<String> = Vec::with_capacity(lines.len() + 1);
    if replace_placeholder {
        for l in &lines[..start + 1] {
            out.push((*l).to_string());
        }
        out.push(bullet.to_string());
        for l in &lines[start + 2..] {
            out.push((*l).to_string());
        }
    } else {
        for l in &lines[..insert_at] {
            out.push((*l).to_string());
        }
        out.push(bullet.to_string());
        for l in &lines[insert_at..] {
            out.push((*l).to_string());
        }
    }
    out.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn profile_load_save_append_and_clear_roundtrip() {
        let tmp = TempDir::new().unwrap();
        let paths = VaultPaths::from_root(tmp.path());
        paths.ensure_dirs().unwrap();

        let empty = load_profile(&paths).unwrap();
        assert!(!empty.exists);
        assert!(empty.content.is_empty());

        let saved = save_profile(
            &paths,
            "# About Me\n\n## Focus & Projects\n- Building That Thing\n\n## Communication\n- Concise and direct",
        )
        .unwrap();
        assert!(saved.exists);
        assert!(saved.updated_at.is_some());
        assert!(saved.content.ends_with('\n'));
        assert!(saved.word_count >= 8);

        let appended =
            append_profile_section(&paths, "focus & projects", "Dogfooding macOS app").unwrap();
        assert!(
            appended
                .content
                .contains("- Building That Thing\n- Dogfooding macOS app\n\n## Communication"),
            "{}",
            appended.content
        );
        let added =
            append_profile_section(&paths, "Tools & Taste", "Prefers Rust and SwiftUI").unwrap();
        assert!(
            added
                .content
                .contains("## Tools & Taste\n- Prefers Rust and SwiftUI")
        );

        let cleared = save_profile(&paths, "   \n").unwrap();
        assert!(!cleared.exists);
        assert!(!paths.profile_file.exists());
    }

    #[test]
    fn profile_rejects_oversized_content_and_symlinks() {
        let tmp = TempDir::new().unwrap();
        let paths = VaultPaths::from_root(tmp.path());
        paths.ensure_dirs().unwrap();

        let huge = "x".repeat(MAX_PROFILE_BYTES + 1);
        assert!(save_profile(&paths, &huge).is_err());

        assert!(
            append_profile_section(&paths, "Focus & Projects", "ok\n## Injected\n- bad").is_err()
        );

        let first = save_profile(&paths, "# About Me\n- v1").unwrap();
        let conflict = save_profile_checked(
            &paths,
            "# About Me\n- v2",
            Some(Some("1970-01-01T00:00:00Z")),
        )
        .unwrap();
        assert!(matches!(conflict, ProfileWriteOutcome::Conflict { .. }));
        let ok = save_profile_checked(
            &paths,
            "# About Me\n- v2",
            Some(first.updated_at.as_deref()),
        )
        .unwrap();
        assert!(matches!(ok, ProfileWriteOutcome::Saved(_)));

        #[cfg(unix)]
        {
            let _ = fs::remove_file(&paths.profile_file);
            let outside = tmp.path().join("outside.txt");
            fs::write(&outside, "secret").unwrap();
            std::os::unix::fs::symlink(&outside, &paths.profile_file).unwrap();
            assert!(load_profile(&paths).is_err());
            assert!(save_profile(&paths, "# About Me").is_err());
        }
    }

    #[test]
    fn interview_prompt_constant_matches_eval_prompt_v1_file() {
        let repo_prompt = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../evals/profile-interview/prompt_v1.md");
        let on_disk = fs::read_to_string(&repo_prompt)
            .unwrap_or_else(|e| panic!("missing {}: {e}", repo_prompt.display()));
        assert_eq!(
            PROFILE_INTERVIEW_PROMPT_V1.trim(),
            on_disk.trim(),
            "crates/core/src/profile.rs and evals/profile-interview/prompt_v1.md drifted"
        );
    }
}
