use crate::captures::count_words;
use crate::config::VaultPaths;
use crate::fs_util::{FileLock, SymlinkPolicy, atomic_write};
use crate::history::{Version, find_version, list_versions, profile_history_dir, record_version};
use anyhow::{Context, Result, bail};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::fs;
use std::io::Read;

pub const MAX_PROFILE_BYTES: usize = 64 * 1024;

pub const PROFILE_INTERVIEW_VERSION: &str = "v1";

pub const PROFILE_EXPORT_VERSION: &str = "v1";

/// For assistants that already know the user. The interview prompt is for ones that don't.
pub const PROFILE_EXPORT_PROMPT_V1: &str = include_str!("../prompts/profile_export_v1.md");

pub const DEFAULT_PROFILE_TEMPLATE: &str = "# About Me\n\n## Focus & Projects\n- \n\n## Tools & Taste\n- \n\n## Communication\n- \n\n## Working Constraints\n- \n";

pub const HARNESS_PROFILE_SNIPPET: &str = "## That Thing Personal Context\nWhen my personal background, active projects, preferred tools, or communication style would improve your answer, call `brain_profile_get` from the That Thing MCP server first. Only call `brain_profile_update` after showing me the proposed edit and getting my explicit confirmation.";

pub const PROFILE_INTERVIEW_PROMPT_V1: &str = r#"You are helping me build or update my personal context profile in That Thing (`~/ThatThing/profile.md`), which any AI harness connected to That Thing can read on demand via `brain_profile_get`.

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

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProfileEdit {
    /// Blank content clears the profile.
    Replace(String),
    /// Replaces everything under `## <section>`, adding the section if it is missing. Blank content removes it.
    ReplaceSection { section: String, content: String },
    /// Adds one bullet under `## <section>`.
    AppendBullet { section: String, entry: String },
    /// Brings back a version listed by `profile_versions`.
    Restore(String),
}

/// Every profile change goes through here: `editor` is recorded next to the version it replaced, and
/// `expected_updated_at` (when given) must match the profile on disk or nothing is written.
pub fn edit_profile(
    paths: &VaultPaths,
    edit: &ProfileEdit,
    editor: &str,
    expected_updated_at: Option<Option<&str>>,
) -> Result<ProfileWriteOutcome> {
    let _lock = lock_profile(paths)?;
    // A file too large or damaged to read can still be replaced outright.
    let current = match load_profile(paths) {
        Ok(current) => Some(current),
        Err(_) if matches!(edit, ProfileEdit::Replace(_)) && expected_updated_at.is_none() => None,
        Err(e) => return Err(e),
    };
    let existing = current.as_ref().map(|c| c.content.as_str()).unwrap_or("");
    let next = match edit {
        ProfileEdit::Replace(content) => content.clone(),
        ProfileEdit::ReplaceSection { section, content } => {
            replace_section(existing, &clean_section(section)?, content)?
        }
        ProfileEdit::AppendBullet { section, entry } => {
            insert_under_section(existing, &clean_section(section)?, &clean_bullet(entry)?)
        }
        ProfileEdit::Restore(id) => find_version(&profile_history_dir(paths), id)?.content,
    };
    if let (Some(expected), Some(current)) = (expected_updated_at, &current)
        && current.updated_at.as_deref() != expected
    {
        return Ok(ProfileWriteOutcome::Conflict {
            current: current.clone(),
        });
    }
    if !existing.is_empty() && existing.trim_end() != next.trim_end() {
        record_version(&profile_history_dir(paths), existing, editor)?;
    }
    Ok(ProfileWriteOutcome::Saved(save_profile_locked(
        paths, &next,
    )?))
}

/// Earlier versions of the profile, newest first.
pub fn profile_versions(paths: &VaultPaths) -> Result<Vec<Version>> {
    list_versions(&profile_history_dir(paths))
}

fn clean_section(raw: &str) -> Result<String> {
    let section = raw.trim().trim_start_matches('#').trim();
    if section.is_empty() || section.contains(['\n', '\r']) || section.chars().count() > 80 {
        bail!("section must be a single non-empty heading line (at most 80 characters)");
    }
    Ok(section.to_string())
}

fn clean_bullet(raw: &str) -> Result<String> {
    let entry = raw.trim();
    if entry.is_empty() || entry.contains(['\n', '\r']) {
        bail!("entry must be a single non-empty line");
    }
    Ok(if entry.starts_with("- ") || entry.starts_with("* ") {
        entry.to_string()
    } else {
        format!("- {entry}")
    })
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

/// Line range of `## <section>`: the heading's index, and one past the section's last line.
fn find_section(lines: &[&str], section: &str) -> Option<(usize, usize)> {
    let target_lower = section.to_ascii_lowercase();
    let mut in_fence = false;
    let mut start = None;
    for (i, line) in lines.iter().enumerate() {
        if line.trim_start().starts_with("```") {
            in_fence = !in_fence;
        } else if in_fence {
            continue;
        } else if let Some(start) = start {
            if is_heading_h1_or_h2(line) {
                return Some((start, i));
            }
        } else if is_h2_matching(line, &target_lower) {
            start = Some(i);
        }
    }
    start.map(|start| (start, lines.len()))
}

fn replace_section(existing: &str, section: &str, content: &str) -> Result<String> {
    let content = content.replace("\r\n", "\n").replace('\r', "\n");
    let mut body: Vec<&str> = content.trim().lines().collect();
    if body
        .first()
        .is_some_and(|l| is_h2_matching(l, &section.to_ascii_lowercase()))
    {
        body.remove(0);
    }
    let mut in_fence = false;
    for line in &body {
        if line.trim_start().starts_with("```") {
            in_fence = !in_fence;
        } else if !in_fence && is_heading_h1_or_h2(line) {
            bail!(
                "section content cannot contain `#` or `##` headings; use mode `replace` to restructure the profile"
            );
        }
    }
    if in_fence {
        bail!("section content has an unclosed code fence");
    }
    let body = body.join("\n");
    let body = body.trim();

    let normalized = existing.replace("\r\n", "\n").replace('\r', "\n");
    let lines: Vec<&str> = normalized.lines().collect();
    let (before, after, heading) = match find_section(&lines, section) {
        Some((start, end)) => (
            lines[..start].join("\n"),
            lines[end..].join("\n"),
            lines[start].trim().to_string(),
        ),
        None => (lines.join("\n"), String::new(), format!("## {section}")),
    };
    let before = if before.trim().is_empty() && !body.is_empty() && existing.trim().is_empty() {
        "# About Me".to_string()
    } else {
        before
    };
    let block = if body.is_empty() {
        String::new()
    } else {
        format!("{heading}\n{body}")
    };
    Ok([before.trim_end(), &block, after.trim()]
        .into_iter()
        .filter(|part| !part.trim().is_empty())
        .collect::<Vec<_>>()
        .join("\n\n"))
}

fn insert_under_section(existing: &str, section: &str, bullet: &str) -> String {
    let normalized = existing.replace("\r\n", "\n").replace('\r', "\n");
    if normalized.trim().is_empty() {
        return format!("# About Me\n\n## {section}\n{bullet}\n");
    }

    let lines: Vec<&str> = normalized.lines().collect();
    let Some((start, end)) = find_section(&lines, section) else {
        return format!("{}\n\n## {section}\n{bullet}\n", normalized.trim_end());
    };

    let mut insert_at = end;
    while insert_at > start + 1 && lines[insert_at - 1].trim().is_empty() {
        insert_at -= 1;
    }
    let placeholder = insert_at == start + 2 && matches!(lines[start + 1].trim(), "-" | "*");
    let keep = if placeholder { start + 1 } else { insert_at };

    let mut out = lines[..keep].to_vec();
    out.push(bullet);
    out.extend(&lines[insert_at..]);
    out.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    fn save(paths: &VaultPaths, content: &str) -> Result<ProfileSnapshot> {
        saved(edit_profile(
            paths,
            &ProfileEdit::Replace(content.into()),
            "app",
            None,
        )?)
    }

    fn append(paths: &VaultPaths, section: &str, entry: &str) -> Result<ProfileSnapshot> {
        let edit = ProfileEdit::AppendBullet {
            section: section.into(),
            entry: entry.into(),
        };
        saved(edit_profile(paths, &edit, "Zuko", None)?)
    }

    fn section(paths: &VaultPaths, section: &str, content: &str) -> Result<String> {
        let edit = ProfileEdit::ReplaceSection {
            section: section.into(),
            content: content.into(),
        };
        Ok(saved(edit_profile(paths, &edit, "Zuko", None)?)?.content)
    }

    fn saved(outcome: ProfileWriteOutcome) -> Result<ProfileSnapshot> {
        match outcome {
            ProfileWriteOutcome::Saved(snap) => Ok(snap),
            ProfileWriteOutcome::Conflict { .. } => bail!("unexpected conflict"),
        }
    }

    #[test]
    fn profile_load_save_append_and_clear_roundtrip() {
        let tmp = TempDir::new().unwrap();
        let paths = VaultPaths::from_root(tmp.path());
        paths.ensure_dirs().unwrap();

        let empty = load_profile(&paths).unwrap();
        assert!(!empty.exists);
        assert!(empty.content.is_empty());

        let saved = save(
            &paths,
            "# About Me\n\n## Focus & Projects\n- Building That Thing\n\n## Communication\n- Concise and direct",
        )
        .unwrap();
        assert!(saved.exists);
        assert!(saved.updated_at.is_some());
        assert!(saved.content.ends_with('\n'));
        assert!(saved.word_count >= 8);

        let appended = append(&paths, "focus & projects", "Dogfooding macOS app").unwrap();
        assert!(
            appended
                .content
                .contains("- Building That Thing\n- Dogfooding macOS app\n\n## Communication"),
            "{}",
            appended.content
        );
        let added = append(&paths, "Tools & Taste", "Prefers Rust and SwiftUI").unwrap();
        assert!(
            added
                .content
                .contains("## Tools & Taste\n- Prefers Rust and SwiftUI")
        );

        let cleared = save(&paths, "   \n").unwrap();
        assert!(!cleared.exists);
        assert!(!paths.profile_file.exists());
    }

    #[test]
    fn profile_rejects_oversized_content_and_symlinks() {
        let tmp = TempDir::new().unwrap();
        let paths = VaultPaths::from_root(tmp.path());
        paths.ensure_dirs().unwrap();

        let huge = "x".repeat(MAX_PROFILE_BYTES + 1);
        assert!(save(&paths, &huge).is_err());

        assert!(append(&paths, "Focus & Projects", "ok\n## Injected\n- bad").is_err());

        let first = save(&paths, "# About Me\n- v1").unwrap();
        let v2 = ProfileEdit::Replace("# About Me\n- v2".into());
        let conflict =
            edit_profile(&paths, &v2, "app", Some(Some("1970-01-01T00:00:00Z"))).unwrap();
        assert!(matches!(conflict, ProfileWriteOutcome::Conflict { .. }));
        assert!(profile_versions(&paths).unwrap().is_empty());
        let ok = edit_profile(&paths, &v2, "app", Some(first.updated_at.as_deref())).unwrap();
        assert!(matches!(ok, ProfileWriteOutcome::Saved(_)));

        #[cfg(unix)]
        {
            let _ = fs::remove_file(&paths.profile_file);
            let outside = tmp.path().join("outside.txt");
            fs::write(&outside, "secret").unwrap();
            std::os::unix::fs::symlink(&outside, &paths.profile_file).unwrap();
            assert!(load_profile(&paths).is_err());
            assert!(save(&paths, "# About Me").is_err());
        }
    }

    #[test]
    fn section_edits_touch_only_their_section() {
        let tmp = TempDir::new().unwrap();
        let paths = VaultPaths::from_root(tmp.path());
        paths.ensure_dirs().unwrap();

        assert_eq!(
            section(&paths, "Communication", "- Short answers").unwrap(),
            "# About Me\n\n## Communication\n- Short answers\n"
        );
        save(
            &paths,
            "# About Me\nIntro\n\n## Focus & Projects\n- Old\n```\n## not a heading\n```\n\n## Communication\n- Short answers",
        )
        .unwrap();
        assert_eq!(
            section(
                &paths,
                "## focus & projects",
                "## Focus & Projects\n- New\n### Detail\n- More"
            )
            .unwrap(),
            "# About Me\nIntro\n\n## Focus & Projects\n- New\n### Detail\n- More\n\n## Communication\n- Short answers\n"
        );
        assert!(
            section(&paths, "Tools", "- Rust")
                .unwrap()
                .ends_with("- Short answers\n\n## Tools\n- Rust\n")
        );
        assert_eq!(
            section(&paths, "Focus & Projects", " ").unwrap(),
            "# About Me\nIntro\n\n## Communication\n- Short answers\n\n## Tools\n- Rust\n"
        );
        assert!(section(&paths, "Tools", "- ok\n## Smuggled\n- no").is_err());
        assert!(section(&paths, "Tools", "```\nunclosed").is_err());
    }

    #[test]
    fn replaced_versions_are_kept_and_can_be_restored() {
        let tmp = TempDir::new().unwrap();
        let paths = VaultPaths::from_root(tmp.path());
        paths.ensure_dirs().unwrap();

        save(&paths, "# About Me\n- v1").unwrap();
        save(&paths, "# About Me\n- v1\n").unwrap();
        assert!(profile_versions(&paths).unwrap().is_empty());

        append(&paths, "Tools", "Rust").unwrap();
        save(&paths, "").unwrap();
        let versions = profile_versions(&paths).unwrap();
        assert_eq!(versions.len(), 2);
        assert_eq!(versions[0].replaced_by, "app");
        assert!(versions[0].content.contains("- Rust"));
        assert_eq!(versions[1].replaced_by, "Zuko");
        assert_eq!(versions[1].content, "# About Me\n- v1\n");

        let restore = ProfileEdit::Restore(versions[0].id.clone());
        let restored = saved(edit_profile(&paths, &restore, "app", None).unwrap()).unwrap();
        assert_eq!(restored.content, versions[0].content);
        let missing = ProfileEdit::Restore("nope".into());
        assert!(edit_profile(&paths, &missing, "app", None).is_err());

        fs::write(&paths.profile_file, "x".repeat(MAX_PROFILE_BYTES + 1)).unwrap();
        assert!(append(&paths, "Tools", "Swift").is_err());
        assert!(save(&paths, "# About Me\n- recovered").is_ok());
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
