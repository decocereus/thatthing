use anyhow::{Context, Result};
use chrono::{DateTime, Utc};
use engram_core::{save_config, VaultPaths};
use engram_crypto::{blake3_hex, VaultKey};
use engram_index::BrainIndex;
use engram_protocol::{
    BlobUrlResponse, EngramConfig, PullChangesResponse, PushCommitRequest, PushCommitResponse,
    RegisterDeviceRequest, RegisterDeviceResponse, SyncStatusSummary, UploadUrlRequest,
};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use tracing::{info, warn};
use walkdir::WalkDir;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct LocalSyncState {
    pub last_synced_rev: i64,
    pub last_sync_at: Option<DateTime<Utc>>,
    pub files: BTreeMap<String, TrackedFile>,
    pub conflicts: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TrackedFile {
    pub rev: i64,
    pub plaintext_hash: String,
    pub blob_key: String,
    pub deleted: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SyncCycleReport {
    pub pulled: usize,
    pub pushed: usize,
    pub conflicts: Vec<String>,
    pub latest_rev: i64,
}

pub struct SyncEngine {
    paths: VaultPaths,
    http: reqwest::Client,
}

impl SyncEngine {
    pub fn new(paths: VaultPaths) -> Self {
        Self {
            paths,
            http: reqwest::Client::new(),
        }
    }

    pub fn load_state(&self) -> LocalSyncState {
        fs::read_to_string(&self.paths.sync_state_file)
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default()
    }

    pub fn save_state(&self, state: &LocalSyncState) -> Result<()> {
        self.paths.ensure_dirs()?;
        fs::write(
            &self.paths.sync_state_file,
            serde_json::to_string_pretty(state)?,
        )?;
        Ok(())
    }

    pub fn status_summary(&self, cfg: &EngramConfig) -> SyncStatusSummary {
        let state = self.load_state();
        let disk_files = self.scan_syncable_files();
        let mut pending = 0usize;
        for (rel, hash) in &disk_files {
            match state.files.get(rel) {
                Some(t) if !t.deleted && &t.plaintext_hash == hash => {}
                _ => pending += 1,
            }
        }
        for (rel, t) in &state.files {
            if !t.deleted && !disk_files.contains_key(rel) {
                pending += 1;
            }
        }
        SyncStatusSummary {
            enabled: cfg.sync.enabled,
            server_url: cfg.sync.server_url.clone(),
            vault_id: cfg.sync.vault_id.clone(),
            last_synced_rev: state.last_synced_rev,
            last_sync_at: state.last_sync_at,
            pending_changes: pending,
            conflicts: state.conflicts,
        }
    }

    /// Register this device against a sync server and persist token/vault_id/salt in `engram.toml`.
    pub async fn register_device(
        &self,
        cfg: &mut EngramConfig,
        server_url: &str,
        vault_id_override: Option<String>,
    ) -> Result<RegisterDeviceResponse> {
        let vault_id = vault_id_override
            .or_else(|| cfg.sync.vault_id.clone())
            .unwrap_or_else(|| "default-vault".to_string());
        let salt = cfg
            .sync
            .key_salt_b64
            .clone()
            .unwrap_or_else(VaultKey::generate_salt_b64);

        let base = server_url.trim_end_matches('/');
        let resp = self
            .http
            .post(format!("{base}/v1/devices/register"))
            .json(&RegisterDeviceRequest {
                device_id: cfg.device_id.clone(),
                device_name: cfg.device_name.clone(),
                vault_id,
                key_salt_b64: salt,
            })
            .send()
            .await
            .context("failed to reach sync server")?;

        if !resp.status().is_success() {
            anyhow::bail!("device registration failed: {}", resp.status());
        }

        let reg: RegisterDeviceResponse = resp.json().await?;
        cfg.sync.enabled = true;
        cfg.sync.server_url = Some(base.to_string());
        cfg.sync.vault_id = Some(reg.vault_id.clone());
        cfg.sync.auth_token = Some(reg.auth_token.clone());
        cfg.sync.key_salt_b64 = Some(reg.key_salt_b64.clone());
        save_config(&self.paths, cfg)?;
        Ok(reg)
    }

    /// Run a full pull-then-push E2EE sync cycle.
    pub async fn sync_once(
        &self,
        cfg: &EngramConfig,
        vault_key: &VaultKey,
    ) -> Result<SyncCycleReport> {
        let server_url = cfg
            .sync
            .server_url
            .as_deref()
            .context("sync.server_url is not configured (run `engram login` first)")?
            .trim_end_matches('/');
        let token = cfg
            .sync
            .auth_token
            .as_deref()
            .context("sync.auth_token is missing (run `engram login` first)")?;
        let vault_id = cfg
            .sync
            .vault_id
            .as_deref()
            .context("sync.vault_id is missing")?;

        let mut state = self.load_state();
        let mut report = SyncCycleReport {
            latest_rev: state.last_synced_rev,
            ..Default::default()
        };

        // 1. PULL remote changes since last_synced_rev
        let pull: PullChangesResponse = self
            .http
            .get(format!(
                "{server_url}/v1/sync/changes?since_rev={}",
                state.last_synced_rev
            ))
            .bearer_auth(token)
            .send()
            .await
            .context("failed to pull sync changes")?
            .error_for_status()?
            .json()
            .await?;

        let mut captures_touched = false;
        for entry in pull.entries {
            if entry.rel_path == "engram.toml" {
                // Keep device-specific config local; sync vault content files.
                state.last_synced_rev = state.last_synced_rev.max(entry.rev);
                continue;
            }
            let full_path = self.paths.root.join(&entry.rel_path);
            let local_bytes = fs::read(&full_path).ok();
            let local_hash = local_bytes.as_deref().map(blake3_hex);
            let tracked = state.files.get(&entry.rel_path).cloned();

            let local_dirty = match (&local_hash, &tracked) {
                (Some(h), Some(t)) => h != &t.plaintext_hash,
                (Some(_), None) => true,
                (None, Some(t)) => !t.deleted,
                (None, None) => false,
            };

            if entry.deleted {
                if !local_dirty && full_path.exists() {
                    let _ = fs::remove_file(&full_path);
                    report.pulled += 1;
                    if entry.rel_path.starts_with("captures/") {
                        captures_touched = true;
                    }
                }
                state.files.insert(
                    entry.rel_path.clone(),
                    TrackedFile {
                        rev: entry.rev,
                        plaintext_hash: entry.plaintext_hash,
                        blob_key: entry.blob_key,
                        deleted: true,
                    },
                );
                state.last_synced_rev = state.last_synced_rev.max(entry.rev);
                continue;
            }

            if local_hash.as_deref() == Some(entry.plaintext_hash.as_str()) {
                // Already identical locally.
                state.files.insert(
                    entry.rel_path.clone(),
                    TrackedFile {
                        rev: entry.rev,
                        plaintext_hash: entry.plaintext_hash,
                        blob_key: entry.blob_key,
                        deleted: false,
                    },
                );
                state.last_synced_rev = state.last_synced_rev.max(entry.rev);
                continue;
            }

            // Download & decrypt ciphertext blob
            let plaintext = self
                .download_and_decrypt(
                    server_url,
                    token,
                    vault_id,
                    &entry.rel_path,
                    &entry.blob_key,
                    vault_key,
                )
                .await?;

            if local_dirty {
                // Preserve both versions as a conflict copy!
                let conflict_rel = make_conflict_rel_path(&entry.rel_path, &entry.device_id);
                let conflict_full = self.paths.root.join(&conflict_rel);
                if let Some(p) = conflict_full.parent() {
                    fs::create_dir_all(p)?;
                }
                fs::write(&conflict_full, &plaintext)?;
                warn!("sync conflict preserved at {conflict_rel}");
                report.conflicts.push(conflict_rel.clone());
                if !state.conflicts.contains(&conflict_rel) {
                    state.conflicts.push(conflict_rel);
                }
                // Advance base rev to server entry so next push resolves cleanly or keeps conflict copy.
                state.files.insert(
                    entry.rel_path.clone(),
                    TrackedFile {
                        rev: entry.rev,
                        plaintext_hash: entry.plaintext_hash,
                        blob_key: entry.blob_key,
                        deleted: false,
                    },
                );
            } else {
                if let Some(p) = full_path.parent() {
                    fs::create_dir_all(p)?;
                }
                fs::write(&full_path, &plaintext)?;
                report.pulled += 1;
                if entry.rel_path.starts_with("captures/") {
                    captures_touched = true;
                }
                state.files.insert(
                    entry.rel_path.clone(),
                    TrackedFile {
                        rev: entry.rev,
                        plaintext_hash: entry.plaintext_hash,
                        blob_key: entry.blob_key,
                        deleted: false,
                    },
                );
            }
            state.last_synced_rev = state.last_synced_rev.max(entry.rev);
        }
        state.last_synced_rev = state.last_synced_rev.max(pull.latest_rev);

        // 2. PUSH local new/modified files
        let disk_files = self.scan_syncable_files();
        for (rel_path, plaintext_hash) in &disk_files {
            let tracked = state.files.get(rel_path);
            let unchanged = tracked
                .map(|t| !t.deleted && &t.plaintext_hash == plaintext_hash)
                .unwrap_or(false);
            if unchanged {
                continue;
            }

            let base_rev = tracked.map(|t| t.rev).unwrap_or(0);
            let full_path = self.paths.root.join(rel_path);
            let plaintext = fs::read(&full_path)?;
            let aad = format!("{vault_id}:{rel_path}");
            let ciphertext = vault_key.encrypt(&plaintext, aad.as_bytes())?;
            let ciphertext_hash = blake3_hex(&ciphertext);
            let blob_key = format!("{ciphertext_hash}.enc");

            // Request upload URL & upload encrypted blob
            let up: BlobUrlResponse = self
                .http
                .post(format!("{server_url}/v1/sync/upload-url"))
                .bearer_auth(token)
                .json(&UploadUrlRequest {
                    blob_key: blob_key.clone(),
                    size_bytes: ciphertext.len() as u64,
                })
                .send()
                .await?
                .error_for_status()?
                .json()
                .await?;

            let mut put_req = self.http.put(&up.url).body(ciphertext.clone());
            // Attach bearer auth when talking to the local blob endpoint (not R2 presigned URLs).
            if up.url.starts_with(server_url) {
                put_req = put_req.bearer_auth(token);
            }
            put_req.send().await?.error_for_status()?;

            // Commit metadata
            let commit_resp: PushCommitResponse = self
                .http
                .post(format!("{server_url}/v1/sync/commit"))
                .bearer_auth(token)
                .json(&PushCommitRequest {
                    rel_path: rel_path.clone(),
                    base_rev,
                    blob_key: blob_key.clone(),
                    ciphertext_hash,
                    plaintext_hash: plaintext_hash.clone(),
                    size_bytes: ciphertext.len() as u64,
                    deleted: false,
                    device_id: cfg.device_id.clone(),
                })
                .send()
                .await?
                .error_for_status()?
                .json()
                .await?;

            match commit_resp {
                PushCommitResponse::Committed { entry } => {
                    report.pushed += 1;
                    state.last_synced_rev = state.last_synced_rev.max(entry.rev);
                    state.files.insert(
                        rel_path.clone(),
                        TrackedFile {
                            rev: entry.rev,
                            plaintext_hash: entry.plaintext_hash,
                            blob_key: entry.blob_key,
                            deleted: false,
                        },
                    );
                }
                PushCommitResponse::Conflict { server_entry } => {
                    let remote_plain = self
                        .download_and_decrypt(
                            server_url,
                            token,
                            vault_id,
                            rel_path,
                            &server_entry.blob_key,
                            vault_key,
                        )
                        .await?;
                    let conflict_rel = make_conflict_rel_path(rel_path, &server_entry.device_id);
                    let conflict_full = self.paths.root.join(&conflict_rel);
                    if let Some(p) = conflict_full.parent() {
                        fs::create_dir_all(p)?;
                    }
                    fs::write(&conflict_full, &remote_plain)?;
                    report.conflicts.push(conflict_rel.clone());
                    if !state.conflicts.contains(&conflict_rel) {
                        state.conflicts.push(conflict_rel);
                    }
                    state.files.insert(
                        rel_path.clone(),
                        TrackedFile {
                            rev: server_entry.rev,
                            plaintext_hash: server_entry.plaintext_hash,
                            blob_key: server_entry.blob_key,
                            deleted: server_entry.deleted,
                        },
                    );
                    state.last_synced_rev = state.last_synced_rev.max(server_entry.rev);
                }
            }
        }

        // 3. PUSH local deletions for previously tracked files that were removed from disk.
        let tracked_paths: Vec<String> = state.files.keys().cloned().collect();
        for rel_path in tracked_paths {
            let Some(t) = state.files.get(&rel_path).cloned() else {
                continue;
            };
            if t.deleted || disk_files.contains_key(&rel_path) {
                continue;
            }
            let commit_resp: PushCommitResponse = self
                .http
                .post(format!("{server_url}/v1/sync/commit"))
                .bearer_auth(token)
                .json(&PushCommitRequest {
                    rel_path: rel_path.clone(),
                    base_rev: t.rev,
                    blob_key: String::new(),
                    ciphertext_hash: String::new(),
                    plaintext_hash: String::new(),
                    size_bytes: 0,
                    deleted: true,
                    device_id: cfg.device_id.clone(),
                })
                .send()
                .await?
                .error_for_status()?
                .json()
                .await?;
            if let PushCommitResponse::Committed { entry } = commit_resp {
                report.pushed += 1;
                state.last_synced_rev = state.last_synced_rev.max(entry.rev);
                state.files.insert(
                    rel_path,
                    TrackedFile {
                        rev: entry.rev,
                        plaintext_hash: String::new(),
                        blob_key: String::new(),
                        deleted: true,
                    },
                );
            }
        }

        state.last_sync_at = Some(Utc::now());
        report.latest_rev = state.last_synced_rev;
        self.save_state(&state)?;

        if captures_touched {
            if let Ok(idx) = BrainIndex::open(&self.paths.index_db) {
                let _ = idx.reindex_from_vault(&self.paths);
            }
        }

        info!(
            "sync complete: pulled={}, pushed={}, conflicts={}, rev={}",
            report.pulled,
            report.pushed,
            report.conflicts.len(),
            report.latest_rev
        );
        Ok(report)
    }

    async fn download_and_decrypt(
        &self,
        server_url: &str,
        token: &str,
        vault_id: &str,
        rel_path: &str,
        blob_key: &str,
        vault_key: &VaultKey,
    ) -> Result<Vec<u8>> {
        let dl: BlobUrlResponse = self
            .http
            .get(format!(
                "{server_url}/v1/sync/download-url?blob_key={blob_key}"
            ))
            .bearer_auth(token)
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;

        let mut get_req = self.http.get(&dl.url);
        if dl.url.starts_with(server_url) {
            get_req = get_req.bearer_auth(token);
        }
        let ciphertext = get_req.send().await?.error_for_status()?.bytes().await?;
        let aad = format!("{vault_id}:{rel_path}");
        let plaintext = vault_key.decrypt(&ciphertext, aad.as_bytes())?;
        Ok(plaintext)
    }

    fn scan_syncable_files(&self) -> BTreeMap<String, String> {
        let mut map = BTreeMap::new();
        for entry in WalkDir::new(&self.paths.root)
            .into_iter()
            .filter_entry(|e| {
                let name = e.file_name().to_string_lossy();
                name != ".engram" && name != ".git" && name != ".DS_Store"
            })
            .filter_map(|e| e.ok())
        {
            if !entry.file_type().is_file() {
                continue;
            }
            let path = entry.path();
            let Ok(rel_os) = path.strip_prefix(&self.paths.root) else {
                continue;
            };
            let rel = rel_os.to_string_lossy().replace('\\', "/");
            if rel == "engram.toml"
                || rel == ".gitignore"
                || rel.contains(".conflict-")
            {
                continue;
            }
            if let Ok(bytes) = fs::read(path) {
                map.insert(rel, blake3_hex(&bytes));
            }
        }
        map
    }
}

fn make_conflict_rel_path(rel_path: &str, device_id: &str) -> String {
    let short_dev: String = device_id
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .take(8)
        .collect();
    let p = Path::new(rel_path);
    let stem = p.file_stem().and_then(|s| s.to_str()).unwrap_or("file");
    let ext = p.extension().and_then(|e| e.to_str());
    let file_name = match ext {
        Some(e) => format!("{stem}.conflict-{short_dev}.{e}"),
        None => format!("{stem}.conflict-{short_dev}"),
    };
    match p.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => {
            format!("{}/{}", parent.to_string_lossy(), file_name)
        }
        _ => file_name,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use engram_core::{init_vault, write_capture};
    use engram_protocol::CaptureRequest;
    use engram_server::{build_router, build_state_from_env};
    use tempfile::TempDir;

    #[tokio::test]
    async fn e2ee_two_device_sync_and_conflict_preservation() {
        // 1. Start local engram-server on ephemeral port
        let server_tmp = TempDir::new().unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let base_url = format!("http://{addr}");

        let state = build_state_from_env(server_tmp.path().to_path_buf(), base_url.clone())
            .await
            .unwrap();
        let router = build_router(state);
        tokio::spawn(async move {
            axum::serve(listener, router).await.unwrap();
        });

        // 2. Initialize Device A (MacBook) & Device B (Linux VPS)
        let dev_a_tmp = TempDir::new().unwrap();
        let dev_b_tmp = TempDir::new().unwrap();
        let mut cfg_a = init_vault(dev_a_tmp.path(), vec![]).unwrap();
        let mut cfg_b = init_vault(dev_b_tmp.path(), vec![]).unwrap();
        let paths_a = VaultPaths::from_root(&cfg_a.vault_dir);
        let paths_b = VaultPaths::from_root(&cfg_b.vault_dir);

        let sync_a = SyncEngine::new(paths_a.clone());
        let sync_b = SyncEngine::new(paths_b.clone());

        let reg_a = sync_a.register_device(&mut cfg_a, &base_url, None).await.unwrap();
        let reg_b = sync_b
            .register_device(&mut cfg_b, &base_url, Some(reg_a.vault_id.clone()))
            .await
            .unwrap();
        assert_eq!(reg_a.key_salt_b64, reg_b.key_salt_b64);

        let passphrase = "my-secret-sync-passphrase";
        let key_a = VaultKey::derive_from_passphrase(passphrase, &reg_a.key_salt_b64).unwrap();
        let key_b = VaultKey::derive_from_passphrase(passphrase, &reg_b.key_salt_b64).unwrap();

        // 3. Create a capture on Device A and push
        let cap = write_capture(
            &paths_a,
            &CaptureRequest {
                content: "https://youtube.com/watch?v=sync999".into(),
                intent: "save this video for pacing inspo".into(),
                title: Some("Synced Video Inspo".into()),
                author: None,
                source_url: None,
                space: None,
                capture_type: None,
                tags: vec!["pacing".into()],
                attachment_path: None,
                ..Default::default()
            },
            "video-editing".into(),
            vec!["inspiration".into()],
            0.95,
        )
        .unwrap();

        let rep_a = sync_a.sync_once(&cfg_a, &key_a).await.unwrap();
        assert!(rep_a.pushed >= 1);

        // Verify stored blob on server is truly encrypted (does not contain plaintext URL!)
        let blob_entries: Vec<_> = WalkDir::new(server_tmp.path().join("blobs"))
            .into_iter()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_type().is_file())
            .collect();
        assert!(!blob_entries.is_empty());
        for entry in blob_entries {
            let raw = fs::read(entry.path()).unwrap();
            assert_eq!(&raw[..4], b"ENG1");
            assert!(
                !String::from_utf8_lossy(&raw).contains("sync999"),
                "server blob must never contain plaintext"
            );
        }

        // 4. Pull on Device B and verify decrypted capture is indexed and searchable!
        let rep_b = sync_b.sync_once(&cfg_b, &key_b).await.unwrap();
        assert!(rep_b.pulled >= 1);
        assert!(paths_b.root.join(&cap.rel_path).exists());

        let idx_b = BrainIndex::open(&paths_b.index_db).unwrap();
        let hits = idx_b.search("pacing inspo", None, None, 5).unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].title, "Synced Video Inspo");

        // 5. Simulate concurrent offline edits on rules/AGENTS.md -> conflict copy preserved!
        fs::write(&paths_a.rules_file, "# Rules edited on MacBook\n").unwrap();
        sync_a.sync_once(&cfg_a, &key_a).await.unwrap();

        fs::write(&paths_b.rules_file, "# Rules edited offline on VPS\n").unwrap();
        let conflict_rep = sync_b.sync_once(&cfg_b, &key_b).await.unwrap();
        assert_eq!(conflict_rep.conflicts.len(), 1);
        assert!(paths_b.root.join(&conflict_rep.conflicts[0]).exists());
    }
}
