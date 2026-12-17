use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::io::{BufRead, BufReader, Write};
use std::path::PathBuf;
use thatthing_core::VaultPaths;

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
    /// What the agent asked for: `context` for brain_recall, `query` for brain_search, else
    /// `key` or `id`. Never recorded when it looks like a secret.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub query: Option<String>,
    /// brain_recall's `project`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<String>,
}

const MAX_QUERY_CHARS: usize = 200;

fn safe_text(raw: Option<&str>) -> Option<String> {
    let text: String = raw?.trim().chars().take(MAX_QUERY_CHARS).collect();
    let text = text.trim().to_string();
    let secret = thatthing_core::looks_like_secret_value(&text)
        || !thatthing_core::find_sensitive(&text).is_empty();
    (!text.is_empty() && !secret).then_some(text)
}

/// The `query` and `project` an audit entry records for a tool call.
pub fn describe_call(tool: &str, args: &serde_json::Value) -> (Option<String>, Option<String>) {
    let arg = |k: &str| args.get(k).and_then(serde_json::Value::as_str);
    let query = match tool {
        "brain_recall" => arg("context"),
        "brain_search" => arg("query"),
        _ => arg("key").or_else(|| arg("id")),
    };
    let project = (tool == "brain_recall").then(|| arg("project")).flatten();
    (safe_text(query), safe_text(project))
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
            query: None,
            project: None,
        }
    }

    #[test]
    fn old_lines_parse_and_queries_are_trimmed_and_never_secret() {
        let old = r#"{"ts":"2026-12-12T00:00:00Z","profile":"codex","trusted":true,"tool":"brain_get","class":"read","allowed":true}"#;
        let parsed: AuditEntry = serde_json::from_str(old).unwrap();
        assert_eq!((parsed.query, parsed.project), (None, None));

        let args = serde_json::json!({"context": "  fix the login flow  ", "project": "Tidepool"});
        assert_eq!(
            describe_call("brain_recall", &args),
            (Some("fix the login flow".into()), Some("Tidepool".into()))
        );
        let long = "x".repeat(500);
        let (q, p) = describe_call(
            "brain_search",
            &serde_json::json!({"query": long, "project": "x"}),
        );
        assert_eq!((q.unwrap().chars().count(), p), (200, None));
        let (q, _) = describe_call("brain_get", &serde_json::json!({"id": "01ABC"}));
        assert_eq!(q.as_deref(), Some("01ABC"));
        let (q, _) = describe_call(
            "brain_capture",
            &serde_json::json!({"key": "project/x/plan"}),
        );
        assert_eq!(q.as_deref(), Some("project/x/plan"));
        let secret = serde_json::json!({"query": "my key sk-abcdefghijklmnopqrstuvwxyz123456"});
        assert_eq!(describe_call("brain_search", &secret), (None, None));
        assert_eq!(
            describe_call("brain_recent", &serde_json::json!({})),
            (None, None)
        );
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
