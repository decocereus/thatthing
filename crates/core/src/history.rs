use crate::config::VaultPaths;
use crate::fs_util::{SymlinkPolicy, atomic_write, truncate_chars};
use anyhow::{Context, Result};
use chrono::{SecondsFormat, Utc};
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};

/// Versions kept per document; the oldest are dropped first.
pub const MAX_VERSIONS: usize = 50;

/// The text a document held before one change, and who made that change.
/// Stored under `.thatthing/history`, so versions stay on this device and never sync.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Version {
    pub id: String,
    pub replaced_at: String,
    pub replaced_by: String,
    pub content: String,
}

pub fn profile_history_dir(paths: &VaultPaths) -> PathBuf {
    paths.local_state_dir.join("history").join("profile")
}

pub fn capture_history_dir(paths: &VaultPaths, id: &str) -> PathBuf {
    paths
        .local_state_dir
        .join("history")
        .join("captures")
        .join(id)
}

/// Call while holding the document's write lock.
pub fn record_version(dir: &Path, content: &str, replaced_by: &str) -> Result<()> {
    let (version, path) = loop {
        let now = Utc::now();
        let id = now.format("%Y%m%dT%H%M%S%6fZ").to_string();
        let path = dir.join(format!("{id}.json"));
        if !path.exists() {
            let version = Version {
                id,
                replaced_at: now.to_rfc3339_opts(SecondsFormat::Secs, true),
                replaced_by: truncate_chars(replaced_by.trim(), 64),
                content: content.to_string(),
            };
            break (version, path);
        }
    };
    atomic_write(
        &path,
        &serde_json::to_vec_pretty(&version)?,
        Some(0o600),
        SymlinkPolicy::Reject,
    )?;
    for stale in version_files(dir)?.into_iter().skip(MAX_VERSIONS) {
        let _ = fs::remove_file(stale);
    }
    Ok(())
}

/// Newest first.
pub fn list_versions(dir: &Path) -> Result<Vec<Version>> {
    Ok(version_files(dir)?
        .iter()
        .filter_map(|path| serde_json::from_slice(&fs::read(path).ok()?).ok())
        .collect())
}

pub fn find_version(dir: &Path, id: &str) -> Result<Version> {
    list_versions(dir)?
        .into_iter()
        .find(|v| v.id == id)
        .with_context(|| format!("no saved version `{id}`"))
}

fn version_files(dir: &Path) -> Result<Vec<PathBuf>> {
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e).with_context(|| format!("failed to read {}", dir.display())),
    };
    let mut files: Vec<PathBuf> = entries
        .filter_map(|e| Some(e.ok()?.path()))
        .filter(|p| p.extension().is_some_and(|x| x == "json"))
        .collect();
    files.sort_unstable_by(|a, b| b.cmp(a));
    Ok(files)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn keeps_the_newest_versions_and_finds_them_by_id() {
        let tmp = TempDir::new().unwrap();
        let dir = tmp.path().join("profile");
        assert!(list_versions(&dir).unwrap().is_empty());
        for n in 0..MAX_VERSIONS + 3 {
            record_version(&dir, &format!("v{n}"), "Zuko").unwrap();
        }
        let versions = list_versions(&dir).unwrap();
        assert_eq!(versions.len(), MAX_VERSIONS);
        assert_eq!(versions[0].content, format!("v{}", MAX_VERSIONS + 2));
        assert_eq!(versions.last().unwrap().content, "v3");
        assert_eq!(versions[0].replaced_by, "Zuko");
        assert_eq!(
            find_version(&dir, &versions[5].id).unwrap().content,
            versions[5].content
        );
        assert!(find_version(&dir, "../../thing").is_err());
    }
}
