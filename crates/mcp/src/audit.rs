use anyhow::Result;
use engram_core::VaultPaths;
use serde::{Deserialize, Serialize};
use std::io::{BufRead, BufReader, Write};
use std::path::PathBuf;

pub const AUDIT_FILE_NAME: &str = "agent-audit.jsonl";
const ROTATED_FILE_NAME: &str = "agent-audit.1.jsonl";
const MAX_AUDIT_BYTES: u64 = 2 * 1024 * 1024;
const MAX_IDS_PER_ENTRY: usize = 50;

pub fn audit_path(paths: &VaultPaths) -> PathBuf {
    paths.local_state_dir.join(AUDIT_FILE_NAME)
}

fn rotated_path(paths: &VaultPaths) -> PathBuf {
    paths.local_state_dir.join(ROTATED_FILE_NAME)
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AuditEntry {
    pub ts: String,
    pub profile: String,
    pub trusted: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client: Option<String>,
    pub tool: String,
    pub class: String,
    pub allowed: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub captures: Vec<String>,
}

impl AuditEntry {
    pub fn is_read(&self) -> bool {
        matches!(self.class.as_str(), "read" | "video" | "profile_read")
    }
}

pub fn append(paths: &VaultPaths, mut entry: AuditEntry) -> Result<()> {
    entry.captures.truncate(MAX_IDS_PER_ENTRY);
    std::fs::create_dir_all(&paths.local_state_dir)?;
    let path = audit_path(paths);
    if std::fs::metadata(&path).is_ok_and(|m| m.len() > MAX_AUDIT_BYTES) {
        let _ = std::fs::rename(&path, rotated_path(paths));
    }
    let mut line = serde_json::to_string(&entry)?;
    line.push('\n');
    let mut opts = std::fs::OpenOptions::new();
    opts.create(true).append(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    opts.open(&path)?.write_all(line.as_bytes())?;
    Ok(())
}

#[derive(Debug, Clone, Default)]
pub struct AuditQuery {
    pub profile: Option<String>,
    pub reads_only: bool,
    pub denied_only: bool,
    pub limit: usize,
}

pub fn recent(paths: &VaultPaths, query: &AuditQuery) -> Result<Vec<AuditEntry>> {
    let mut out = Vec::new();
    for path in [rotated_path(paths), audit_path(paths)] {
        let Ok(file) = std::fs::File::open(&path) else {
            continue;
        };
        for line in BufReader::new(file).lines() {
            let Ok(line) = line else { continue };
            let Ok(entry) = serde_json::from_str::<AuditEntry>(&line) else {
                continue;
            };
            if query.profile.as_deref().is_some_and(|p| p != entry.profile)
                || (query.reads_only && !entry.is_read())
                || (query.denied_only && entry.allowed)
            {
                continue;
            }
            out.push(entry);
        }
    }
    let limit = query.limit.max(1);
    if out.len() > limit {
        out.drain(..out.len() - limit);
    }
    out.reverse();
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    fn entry(profile: &str, class: &str, allowed: bool) -> AuditEntry {
        AuditEntry {
            ts: "2026-12-12T00:00:00Z".into(),
            profile: profile.into(),
            trusted: true,
            client: Some("client".into()),
            tool: "brain_get".into(),
            class: class.into(),
            allowed,
            reason: None,
            captures: vec!["abc".into()],
        }
    }

    #[test]
    fn appends_filters_and_returns_newest_first() {
        let tmp = TempDir::new().unwrap();
        let paths = VaultPaths::from_root(tmp.path());
        append(&paths, entry("codex", "read", true)).unwrap();
        append(&paths, entry("cursor", "write", true)).unwrap();
        append(&paths, entry("codex", "read", false)).unwrap();
        let all = recent(
            &paths,
            &AuditQuery {
                limit: 10,
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(all.len(), 3);
        assert!(!all[0].allowed);
        let reads = recent(
            &paths,
            &AuditQuery {
                profile: Some("codex".into()),
                reads_only: true,
                limit: 10,
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(reads.len(), 2);
        let denied = recent(
            &paths,
            &AuditQuery {
                denied_only: true,
                limit: 1,
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(denied.len(), 1);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(audit_path(&paths))
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(mode & 0o077, 0);
        }
    }
}
