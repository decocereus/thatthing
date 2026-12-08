use anyhow::{Context, Result};
use chrono::{DateTime, Utc};
use engram_core::{is_auxiliary_capture_file, save_config, SecretStore, VaultPaths};
use engram_crypto::{blake3_hex, VaultKey};
use engram_index::BrainIndex;
use engram_protocol::{
    BlobUrlResponse, EngramConfig, PullChangesResponse, PushCommitRequest, PushCommitResponse,
    RegisterDeviceRequest, RegisterDeviceResponse, SyncStatusSummary, UploadUrlRequest,
};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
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
    /// Where the sync bearer token is kept instead of `engram.toml`.
    secrets: SecretStore,
}

impl SyncEngine {
    pub fn new(paths: VaultPaths) -> Self {
        let http = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(std::time::Duration::from_secs(5))
            .timeout(std::time::Duration::from_secs(60))
            .build()
            .unwrap_or_else(|_| reqwest::Client::new());
        Self { paths, http, secrets: SecretStore::from_env() }
    }

    /// Keep the sync token in `secrets` instead of the store `ENGRAM_KEYCHAIN_BACKEND` selects.
    pub fn with_secret_store(mut self, secrets: SecretStore) -> Self {
        self.secrets = secrets;
        self
    }

    pub fn secret_store(&self) -> &SecretStore {
        &self.secrets
    }

    pub fn load_state(&self) -> LocalSyncState {
        fs::read_to_string(&self.paths.sync_state_file)
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default()
    }

    pub fn save_state(&self, state: &LocalSyncState) -> Result<()> {
        self.paths.ensure_dirs()?;
        let bytes = serde_json::to_vec_pretty(state)?;
        atomic_write_bytes(&self.paths.sync_state_file, &bytes)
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
        let conflicts = state
            .conflicts
            .into_iter()
            .filter(|rel| self.paths.root.join(rel).exists())
            .collect();
        SyncStatusSummary {
            enabled: cfg.sync.enabled,
            server_url: cfg.sync.server_url.clone(),
            vault_id: cfg.sync.vault_id.clone(),
            last_synced_rev: state.last_synced_rev,
            last_sync_at: state.last_sync_at,
            pending_changes: pending,
            conflicts,
        }
    }

    /// Send `POST /v1/devices/register` without mutating `engram.toml` or the secret store.
    /// Callers can derive and validate the `VaultKey` before committing local state.
    pub async fn request_registration(
        &self,
        cfg: &EngramConfig,
        server_url: &str,
        vault_id_override: Option<String>,
        fresh_salt: bool,
    ) -> Result<RegisterDeviceResponse> {
        let vault_id = vault_id_override
            .or_else(|| cfg.sync.vault_id.clone())
            .unwrap_or_else(|| "default-vault".to_string());
        let salt = if fresh_salt {
            VaultKey::generate_salt_b64()
        } else {
            cfg.sync
                .key_salt_b64
                .clone()
                .unwrap_or_else(VaultKey::generate_salt_b64)
        };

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

        Ok(resp.json().await?)
    }

    /// Atomically commit a completed registration under `<vault>/.engram/config.lock` inside a
    /// single blocking task so caller cancellation can never drop the lock while a Keychain write,
    /// `engram.toml` save, or Keychain rollback is still in flight.
    pub async fn commit_registration(
        &self,
        server_url: &str,
        reg: &RegisterDeviceResponse,
    ) -> Result<EngramConfig> {
        let paths = self.paths.clone();
        let secrets = self.secrets.clone();
        let server_str = server_url.trim_end_matches('/').to_string();
        let vault_id = reg.vault_id.clone();
        let key_salt = reg.key_salt_b64.clone();
        let auth_token = reg.auth_token.clone();

        tokio::task::spawn_blocking(move || -> Result<EngramConfig> {
            let _file_lock = engram_core::lock_config(&paths)?;
            let (_, mut latest) = engram_core::load_or_init_config(&paths.root)?;
            let device_id = latest.device_id.clone();
            let prev_token = secrets.load_sync_token(&vault_id, &device_id).ok().flatten();
            let in_store = match secrets.store_sync_token(&vault_id, &device_id, &auth_token) {
                Ok(stored) => stored,
                Err(e) => {
                    tracing::warn!("keeping the sync token in engram.toml: {e:#}");
                    false
                }
            };
            latest.sync.enabled = true;
            latest.sync.server_url = Some(server_str);
            latest.sync.vault_id = Some(vault_id.clone());
            latest.sync.key_salt_b64 = Some(key_salt);
            latest.sync.auth_token = (!in_store).then_some(auth_token);
            if let Err(e) = save_config(&paths, &latest) {
                if in_store {
                    match prev_token {
                        Some(old) => {
                            let _ = secrets.store_sync_token(&vault_id, &device_id, &old);
                        }
                        None => {
                            let _ = secrets.delete_sync_token(&vault_id, &device_id);
                        }
                    }
                }
                return Err(e);
            }
            Ok(latest)
        })
        .await
        .context("registration commit task failed")?
    }

    /// Register this device against a sync server and persist vault_id/salt in `engram.toml`.
    ///
    /// The token goes to the secret store (the macOS Keychain). Only when that store is disabled
    /// or fails does it fall back to `sync.auth_token` in the `0600` `engram.toml`.
    pub async fn register_device(
        &self,
        cfg: &mut EngramConfig,
        server_url: &str,
        vault_id_override: Option<String>,
    ) -> Result<RegisterDeviceResponse> {
        let base = server_url.trim_end_matches('/');
        let reg = self.request_registration(cfg, base, vault_id_override, false).await?;
        let latest = self.commit_registration(base, &reg).await?;
        *cfg = latest;
        Ok(reg)
    }

    /// Path of the cross-process lock held for the length of one sync cycle.
    pub fn sync_lock_path(&self) -> PathBuf {
        self.paths.root.join(".engram").join("sync.lock")
    }

    /// Wait for an exclusive OS lock on [`Self::sync_lock_path`]. The lock is released when the
    /// returned guard drops, including on error or cancellation.
    async fn acquire_sync_lock(&self) -> Result<SyncFileLock> {
        let path = self.sync_lock_path();
        tokio::task::spawn_blocking(move || -> Result<SyncFileLock> {
            if let Some(dir) = path.parent() {
                fs::create_dir_all(dir).with_context(|| format!("failed to create {}", dir.display()))?;
            }
            let file = fs::OpenOptions::new()
                .create(true)
                .truncate(false)
                .read(true)
                .write(true)
                .open(&path)
                .with_context(|| format!("failed to open {}", path.display()))?;
            file.lock().with_context(|| format!("failed to lock {}", path.display()))?;
            Ok(SyncFileLock(file))
        })
        .await
        .context("sync lock task failed")?
    }

    /// Run a full pull-then-push E2EE sync cycle.
    ///
    /// Holds `.engram/sync.lock` for the whole cycle, so cycles from different processes on the
    /// same vault (the daemon, `engram sync`, a second daemon) run one after another.
    pub async fn sync_once(
        &self,
        cfg: &EngramConfig,
        vault_key: &VaultKey,
    ) -> Result<SyncCycleReport> {
        let _sync_lock = self.acquire_sync_lock().await?;
        // Snapshot the sync target and its credential together under `config.lock`, and ensure
        // the caller's config/vault_key still match what is on disk so a concurrent registration
        // to another server can never pair server B's bearer token with server A's URL.
        let snapshot_paths = self.paths.clone();
        let snapshot_secrets = self.secrets.clone();
        let expected_cfg = cfg.clone();
        let (server_url, vault_id, token) = tokio::task::spawn_blocking(move || -> Result<(String, String, String)> {
            let _file_lock = engram_core::lock_config(&snapshot_paths)?;
            let latest = if snapshot_paths.config_file.exists() {
                engram_core::load_config(&snapshot_paths)?
            } else {
                expected_cfg.clone()
            };
            let norm = |u: Option<&str>| u.map(|s| s.trim_end_matches('/').to_string());
            if latest.device_id != expected_cfg.device_id
                || norm(latest.sync.server_url.as_deref()) != norm(expected_cfg.sync.server_url.as_deref())
                || latest.sync.vault_id != expected_cfg.sync.vault_id
                || latest.sync.key_salt_b64 != expected_cfg.sync.key_salt_b64
            {
                anyhow::bail!("sync target changed on disk; retry sync with the updated configuration");
            }
            let server_url = latest
                .sync
                .server_url
                .as_deref()
                .context("sync.server_url is not configured (run `engram login` first)")?
                .trim_end_matches('/')
                .to_string();
            let vault_id = latest
                .sync
                .vault_id
                .clone()
                .context("sync.vault_id is missing")?;
            let token = snapshot_secrets
                .resolve_sync_token(&latest)
                .context("the sync token is missing (run `engram login` first)")?;
            Ok((server_url, vault_id, token))
        })
        .await
        .context("sync credential snapshot task failed")??;
        let server_url = server_url.as_str();
        let vault_id = vault_id.as_str();
        let token = token.as_str();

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
            let tracked = state.files.get(&entry.rel_path).cloned();
            if tracked.as_ref().is_some_and(|t| t.rev >= entry.rev) {
                // Already applied or committed this revision (e.g. our own push from a prior cycle).
                state.last_synced_rev = state.last_synced_rev.max(entry.rev);
                continue;
            }
            let full_path = self.paths.root.join(&entry.rel_path);
            let local_bytes = fs::read(&full_path).ok();
            let local_hash = local_bytes.as_deref().map(blake3_hex);
            let local_dirty = is_local_dirty(local_hash.as_deref(), tracked.as_ref());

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

            // Re-check disk state after the network await so edits or deletes made while
            // downloading are never silently overwritten (F3).
            let local_hash_now = fs::read(&full_path).ok().as_deref().map(blake3_hex);
            if local_hash_now.as_deref() == Some(entry.plaintext_hash.as_str()) {
                state.files.insert(
                    entry.rel_path.clone(),
                    TrackedFile {
                        rev: entry.rev,
                        plaintext_hash: entry.plaintext_hash,
                        blob_key: entry.blob_key,
                        deleted: false,
                    },
                );
            } else if is_local_dirty(local_hash_now.as_deref(), tracked.as_ref()) {
                // Preserve both versions as a unique conflict copy that never overwrites earlier ones (F2).
                let conflict_rel = write_conflict_copy(
                    &self.paths.root,
                    &entry.rel_path,
                    &entry.device_id,
                    entry.rev,
                    &entry.plaintext_hash,
                    &plaintext,
                )?;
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
                atomic_write_bytes(&full_path, &plaintext)?;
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
        for (rel_path, scan_hash) in &disk_files {
            let tracked = state.files.get(rel_path);
            let unchanged = tracked
                .map(|t| !t.deleted && &t.plaintext_hash == scan_hash)
                .unwrap_or(false);
            if unchanged {
                continue;
            }

            let base_rev = tracked.map(|t| t.rev).unwrap_or(0);
            let full_path = self.paths.root.join(rel_path);
            let plaintext = match fs::read(&full_path) {
                Ok(b) => b,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
                Err(e) => return Err(e.into()),
            };
            // Always hash the exact bytes being encrypted so a save between scan and read
            // can never commit fresh bytes under a stale plaintext_hash (F5).
            let plaintext_hash = blake3_hex(&plaintext);
            if tracked.is_some_and(|t| !t.deleted && t.plaintext_hash == plaintext_hash) {
                continue;
            }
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
                    // Do NOT advance `last_synced_rev` here: another device may have committed
                    // a lower revision we have not pulled yet (F1).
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
                    if !server_entry.deleted {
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
                        let conflict_rel = write_conflict_copy(
                            &self.paths.root,
                            rel_path,
                            &server_entry.device_id,
                            server_entry.rev,
                            &server_entry.plaintext_hash,
                            &remote_plain,
                        )?;
                        report.conflicts.push(conflict_rel.clone());
                        if !state.conflicts.contains(&conflict_rel) {
                            state.conflicts.push(conflict_rel);
                        }
                    }
                    // Adopt the server entry's rev without advancing `last_synced_rev` (F1).
                    state.files.insert(
                        rel_path.clone(),
                        TrackedFile {
                            rev: server_entry.rev,
                            plaintext_hash: server_entry.plaintext_hash,
                            blob_key: server_entry.blob_key,
                            deleted: server_entry.deleted,
                        },
                    );
                }
            }
        }

        // 3. PUSH local deletions for previously tracked files that were removed from disk.
        let tracked_paths: Vec<String> = state.files.keys().cloned().collect();
        for rel_path in tracked_paths {
            let Some(t) = state.files.get(&rel_path).cloned() else {
                continue;
            };
            if t.deleted || disk_files.contains_key(&rel_path) || self.paths.root.join(&rel_path).exists() {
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
                // Do NOT advance `last_synced_rev` here (F1).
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

        state.conflicts.retain(|rel| self.paths.root.join(rel).exists());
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
                || is_auxiliary_capture_file(&rel)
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

/// An exclusive OS file lock, released on drop (closing the file would release it too).
struct SyncFileLock(fs::File);

impl Drop for SyncFileLock {
    fn drop(&mut self) {
        let _ = self.0.unlock();
    }
}

fn is_local_dirty(local_hash: Option<&str>, tracked: Option<&TrackedFile>) -> bool {
    match (local_hash, tracked) {
        (Some(h), Some(t)) => h != t.plaintext_hash.as_str(),
        (Some(_), None) => true,
        (None, Some(t)) => !t.deleted,
        (None, None) => false,
    }
}

fn temp_sibling_path(path: &Path) -> PathBuf {
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let n = SEQ.fetch_add(1, Ordering::Relaxed);
    let name = path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("file");
    path.with_file_name(format!(".{name}.engram-tmp-{}-{n}", std::process::id()))
}

struct TempFileGuard(PathBuf);

impl Drop for TempFileGuard {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

fn atomic_write_bytes(path: &Path, bytes: &[u8]) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let tmp = TempFileGuard(temp_sibling_path(path));
    fs::write(&tmp.0, bytes)?;
    fs::rename(&tmp.0, path)?;
    Ok(())
}

fn make_conflict_rel_path(
    rel_path: &str,
    device_id: &str,
    rev: i64,
    plaintext_hash: &str,
    suffix: usize,
) -> String {
    let short_dev: String = device_id
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .take(8)
        .collect();
    let short_dev = if short_dev.is_empty() {
        "dev".to_string()
    } else {
        short_dev
    };
    let short_hash: String = plaintext_hash
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .take(8)
        .collect();
    let mut tag = if short_hash.is_empty() {
        format!("conflict-{short_dev}-r{rev}")
    } else {
        format!("conflict-{short_dev}-r{rev}-{short_hash}")
    };
    if suffix > 0 {
        tag.push_str(&format!("-{}", suffix + 1));
    }
    let p = Path::new(rel_path);
    let stem = p.file_stem().and_then(|s| s.to_str()).unwrap_or("file");
    let ext = p.extension().and_then(|e| e.to_str());
    let file_name = match ext {
        Some(e) => format!("{stem}.{tag}.{e}"),
        None => format!("{stem}.{tag}"),
    };
    match p.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => {
            format!("{}/{}", parent.to_string_lossy(), file_name)
        }
        _ => file_name,
    }
}

fn is_hard_link_unsupported(err: &std::io::Error) -> bool {
    if matches!(
        err.kind(),
        std::io::ErrorKind::Unsupported | std::io::ErrorKind::PermissionDenied
    ) {
        return true;
    }
    // EXDEV (18), EOPNOTSUPP/ENOTSUP (45 on macOS, 95 on Linux), EPERM (1)
    matches!(err.raw_os_error(), Some(1 | 18 | 45 | 95))
}

/// Write a conflict copy without ever overwriting an existing copy that holds different bytes (F2).
/// Uses atomic `tmp` + `hard_link` first, falling back to `create_new` on filesystems that don't
/// support hard links (e.g. FAT32/ExFAT/SMB).
fn write_conflict_copy(
    vault_root: &Path,
    rel_path: &str,
    device_id: &str,
    rev: i64,
    plaintext_hash: &str,
    plaintext: &[u8],
) -> Result<String> {
    use std::io::Write;

    let first_rel = make_conflict_rel_path(rel_path, device_id, rev, plaintext_hash, 0);
    let first_full = vault_root.join(&first_rel);
    if let Some(parent) = first_full.parent() {
        fs::create_dir_all(parent)?;
    }
    let tmp = TempFileGuard(temp_sibling_path(&first_full));
    fs::write(&tmp.0, plaintext)?;
    let mut use_hard_link = true;

    for suffix in 0..10_000usize {
        let rel = if suffix == 0 {
            first_rel.clone()
        } else {
            make_conflict_rel_path(rel_path, device_id, rev, plaintext_hash, suffix)
        };
        let full = vault_root.join(&rel);
        if use_hard_link {
            match fs::hard_link(&tmp.0, &full) {
                Ok(()) => return Ok(rel),
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                    if fs::read(&full).ok().as_deref() == Some(plaintext) {
                        return Ok(rel);
                    }
                    continue;
                }
                Err(e) if is_hard_link_unsupported(&e) => {
                    use_hard_link = false;
                }
                Err(e) => return Err(e.into()),
            }
        }
        match fs::OpenOptions::new().write(true).create_new(true).open(&full) {
            Ok(mut f) => {
                if let Err(e) = f.write_all(plaintext) {
                    drop(f);
                    let _ = fs::remove_file(&full);
                    return Err(e.into());
                }
                return Ok(rel);
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                if fs::read(&full).ok().as_deref() == Some(plaintext) {
                    return Ok(rel);
                }
                continue;
            }
            Err(e) => return Err(e.into()),
        }
    }
    anyhow::bail!("could not allocate a unique conflict copy filename for {rel_path}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use engram_core::{init_vault, write_capture};
    use engram_protocol::CaptureRequest;
    use engram_server::{build_router, build_state_from_env};
    use tempfile::TempDir;

    /// A sync engine that never touches the real Keychain: the token stays in `engram.toml`.
    fn test_engine(paths: VaultPaths) -> SyncEngine {
        SyncEngine::new(paths).with_secret_store(SecretStore::Disabled)
    }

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

        let sync_a = test_engine(paths_a.clone());
        let sync_b = test_engine(paths_b.clone());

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

    async fn setup_two_devices() -> (
        TempDir,
        String,
        TempDir,
        TempDir,
        EngramConfig,
        EngramConfig,
        VaultPaths,
        VaultPaths,
        SyncEngine,
        SyncEngine,
        VaultKey,
        VaultKey,
    ) {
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

        let dev_a_tmp = TempDir::new().unwrap();
        let dev_b_tmp = TempDir::new().unwrap();
        let mut cfg_a = init_vault(dev_a_tmp.path(), vec![]).unwrap();
        let mut cfg_b = init_vault(dev_b_tmp.path(), vec![]).unwrap();
        let paths_a = VaultPaths::from_root(&cfg_a.vault_dir);
        let paths_b = VaultPaths::from_root(&cfg_b.vault_dir);
        let sync_a = test_engine(paths_a.clone());
        let sync_b = test_engine(paths_b.clone());
        let reg_a = sync_a.register_device(&mut cfg_a, &base_url, None).await.unwrap();
        let reg_b = sync_b
            .register_device(&mut cfg_b, &base_url, Some(reg_a.vault_id.clone()))
            .await
            .unwrap();
        let key_a = VaultKey::derive_from_passphrase("test-pass", &reg_a.key_salt_b64).unwrap();
        let key_b = VaultKey::derive_from_passphrase("test-pass", &reg_b.key_salt_b64).unwrap();
        (
            server_tmp, base_url, dev_a_tmp, dev_b_tmp, cfg_a, cfg_b, paths_a, paths_b, sync_a,
            sync_b, key_a, key_b,
        )
    }

    /// Start an `engram-server` behind a controllable HTTP proxy that can pause the next request
    /// matching `(pause_method, pause_prefix)` on `hit` until `release` is notified.
    async fn start_gated_server(
        pause_method: axum::http::Method,
        pause_prefix: &'static str,
    ) -> (
        TempDir,
        String,
        std::sync::Arc<std::sync::atomic::AtomicBool>,
        std::sync::Arc<tokio::sync::Notify>,
        std::sync::Arc<tokio::sync::Notify>,
    ) {
        use std::sync::Arc;
        use tokio::sync::Notify;

        let server_tmp = TempDir::new().unwrap();
        let real_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let real_addr = real_listener.local_addr().unwrap();
        let proxy_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let proxy_addr = proxy_listener.local_addr().unwrap();
        let proxy_url = format!("http://{proxy_addr}");

        let state = build_state_from_env(server_tmp.path().to_path_buf(), proxy_url.clone())
            .await
            .unwrap();
        let real_router = build_router(state);
        tokio::spawn(async move {
            axum::serve(real_listener, real_router).await.unwrap();
        });

        let pause_active = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let hit = Arc::new(Notify::new());
        let release = Arc::new(Notify::new());
        let http = reqwest::Client::new();

        let p_active = pause_active.clone();
        let p_hit = hit.clone();
        let p_rel = release.clone();
        let proxy = axum::Router::new().fallback(move |req: axum::extract::Request| {
            let http = http.clone();
            let p_active = p_active.clone();
            let p_hit = p_hit.clone();
            let p_rel = p_rel.clone();
            let pause_method = pause_method.clone();
            async move {
                let method = req.method().clone();
                let uri = req.uri().clone();
                let path_q = uri.path_and_query().map(|pq| pq.as_str()).unwrap_or("/");
                if method == pause_method
                    && path_q.starts_with(pause_prefix)
                    && p_active.swap(false, Ordering::SeqCst)
                {
                    p_hit.notify_one();
                    p_rel.notified().await;
                }
                let headers = req.headers().clone();
                let body = axum::body::to_bytes(req.into_body(), 10 * 1024 * 1024)
                    .await
                    .unwrap();
                let mut builder = http.request(method, format!("http://{real_addr}{path_q}"));
                if let Some(auth) = headers.get("authorization") {
                    builder = builder.header("authorization", auth);
                }
                if let Some(ct) = headers.get("content-type") {
                    builder = builder.header("content-type", ct);
                }
                let resp = builder.body(body).send().await.unwrap();
                let status = resp.status();
                let resp_bytes = resp.bytes().await.unwrap();
                (status, resp_bytes)
            }
        });
        tokio::spawn(async move {
            axum::serve(proxy_listener, proxy).await.unwrap();
        });

        (server_tmp, proxy_url, pause_active, hit, release)
    }

    async fn register_pair(
        base_url: &str,
    ) -> (
        TempDir,
        TempDir,
        EngramConfig,
        EngramConfig,
        VaultPaths,
        VaultPaths,
        SyncEngine,
        SyncEngine,
        VaultKey,
        VaultKey,
    ) {
        let dev_a_tmp = TempDir::new().unwrap();
        let dev_b_tmp = TempDir::new().unwrap();
        let mut cfg_a = init_vault(dev_a_tmp.path(), vec![]).unwrap();
        let mut cfg_b = init_vault(dev_b_tmp.path(), vec![]).unwrap();
        let paths_a = VaultPaths::from_root(&cfg_a.vault_dir);
        let paths_b = VaultPaths::from_root(&cfg_b.vault_dir);
        let sync_a = test_engine(paths_a.clone());
        let sync_b = test_engine(paths_b.clone());
        let reg_a = sync_a.register_device(&mut cfg_a, base_url, None).await.unwrap();
        let reg_b = sync_b
            .register_device(&mut cfg_b, base_url, Some(reg_a.vault_id.clone()))
            .await
            .unwrap();
        let key_a = VaultKey::derive_from_passphrase("test-pass", &reg_a.key_salt_b64).unwrap();
        let key_b = VaultKey::derive_from_passphrase("test-pass", &reg_b.key_salt_b64).unwrap();
        (dev_a_tmp, dev_b_tmp, cfg_a, cfg_b, paths_a, paths_b, sync_a, sync_b, key_a, key_b)
    }

    #[tokio::test]
    async fn f1_push_does_not_advance_cursor_and_no_spurious_self_conflict() {
        let (_s, url, pause_commit, hit, release) =
            start_gated_server(axum::http::Method::POST, "/v1/sync/commit").await;
        let (_ta, _tb, cfg_a, cfg_b, paths_a, paths_b, sync_a, sync_b, key_a, key_b) =
            register_pair(&url).await;

        // Baseline sync so both devices share the initial files.
        sync_a.sync_once(&cfg_a, &key_a).await.unwrap();
        sync_b.sync_once(&cfg_b, &key_b).await.unwrap();
        sync_a.sync_once(&cfg_a, &key_a).await.unwrap();
        let baseline_rev = sync_b.load_state().last_synced_rev;

        // Exact F1 interleaving: Device B pulls (at baseline_rev), then pauses right before
        // committing `01F1B-from-b.md`. Meanwhile Device A commits `01F1A-from-a.md` at rev N+1.
        // Then Device B commits at rev N+2; B must NOT skip rev N+1!
        fs::write(paths_b.captures_dir.join("01F1B-from-b.md"), "from B").unwrap();
        pause_commit.store(true, Ordering::SeqCst);
        let cfg_b_c = cfg_b.clone();
        let key_b_c = key_b.clone();
        let sync_b_paths = paths_b.clone();
        let b_task = tokio::spawn(async move {
            test_engine(sync_b_paths).sync_once(&cfg_b_c, &key_b_c).await.unwrap()
        });
        hit.notified().await;

        let file_a = paths_a.captures_dir.join("01F1A-from-a.md");
        fs::write(&file_a, "v1 from A").unwrap();
        sync_a.sync_once(&cfg_a, &key_a).await.unwrap();
        release.notify_one();

        let rep_b = b_task.await.unwrap();
        assert_eq!(rep_b.pushed, 1);
        assert_eq!(sync_b.load_state().last_synced_rev, baseline_rev);

        // Next sync on Device B must pull Device A's interleaved rev N+1 (`01F1A-from-a.md`)!
        let rep_b2 = sync_b.sync_once(&cfg_b, &key_b).await.unwrap();
        assert!(rep_b2.pulled >= 1);
        assert_eq!(
            fs::read_to_string(paths_b.captures_dir.join("01F1A-from-a.md")).unwrap(),
            "v1 from A"
        );

        // Device A edits its own file BEFORE pulling its own commit back: must NOT create a
        // spurious conflict copy when pulling its own older rev.
        fs::write(&file_a, "v2 from A before pull").unwrap();
        let rep_a2 = sync_a.sync_once(&cfg_a, &key_a).await.unwrap();
        assert!(rep_a2.conflicts.is_empty(), "unexpected self-conflict: {:?}", rep_a2.conflicts);
        assert_eq!(fs::read_to_string(&file_a).unwrap(), "v2 from A before pull");
    }

    #[tokio::test]
    async fn f2_repeated_conflicts_from_same_device_preserve_every_version() {
        let (_s, _url, _ta, _tb, cfg_a, cfg_b, paths_a, paths_b, sync_a, sync_b, key_a, key_b) =
            setup_two_devices().await;

        sync_a.sync_once(&cfg_a, &key_a).await.unwrap();
        sync_b.sync_once(&cfg_b, &key_b).await.unwrap();
        sync_a.sync_once(&cfg_a, &key_a).await.unwrap();

        // First conflict: Mac writes v1, Phone writes v2 offline.
        fs::write(&paths_a.rules_file, "v1 from mac").unwrap();
        sync_a.sync_once(&cfg_a, &key_a).await.unwrap();
        fs::write(&paths_b.rules_file, "v2 from phone").unwrap();
        let r1 = sync_b.sync_once(&cfg_b, &key_b).await.unwrap();
        assert_eq!(r1.conflicts.len(), 1);
        let c1 = r1.conflicts[0].clone();
        assert_eq!(fs::read_to_string(paths_b.root.join(&c1)).unwrap(), "v1 from mac");

        // Sync both so Mac gets v2.
        sync_a.sync_once(&cfg_a, &key_a).await.unwrap();

        // Second conflict from the SAME device: Mac writes v3, Phone writes v4 offline.
        fs::write(&paths_a.rules_file, "v3 from mac").unwrap();
        sync_a.sync_once(&cfg_a, &key_a).await.unwrap();
        fs::write(&paths_b.rules_file, "v4 from phone").unwrap();
        let r2 = sync_b.sync_once(&cfg_b, &key_b).await.unwrap();
        assert_eq!(r2.conflicts.len(), 1);
        let c2 = r2.conflicts[0].clone();

        // Both conflict copies must be distinct files and keep their original contents (F2).
        assert_ne!(c1, c2);
        assert_eq!(fs::read_to_string(paths_b.root.join(&c1)).unwrap(), "v1 from mac");
        assert_eq!(fs::read_to_string(paths_b.root.join(&c2)).unwrap(), "v3 from mac");
        assert_eq!(fs::read_to_string(&paths_b.rules_file).unwrap(), "v4 from phone");

        // Deleting a resolved conflict copy prunes it from `status_summary().conflicts`.
        fs::remove_file(paths_b.root.join(&c1)).unwrap();
        assert_eq!(sync_b.status_summary(&cfg_b).conflicts, vec![c2.clone()]);

        // Direct collision test: same rev & hash prefix with different bytes gets `-2` suffix.
        let p1 = write_conflict_copy(&paths_b.root, "rules/AGENTS.md", "mac", 99, "deadbeef", b"alpha").unwrap();
        let p_idem = write_conflict_copy(&paths_b.root, "rules/AGENTS.md", "mac", 99, "deadbeef", b"alpha").unwrap();
        assert_eq!(p1, p_idem);
        let p2 = write_conflict_copy(&paths_b.root, "rules/AGENTS.md", "mac", 99, "deadbeef", b"beta").unwrap();
        assert_ne!(p1, p2);
        assert_eq!(fs::read(paths_b.root.join(&p1)).unwrap(), b"alpha");
        assert_eq!(fs::read(paths_b.root.join(&p2)).unwrap(), b"beta");
    }

    #[tokio::test]
    async fn f3_local_save_during_download_is_preserved_as_conflict() {
        let (_s, proxy_url, pause_active, hit_download, release_download) =
            start_gated_server(axum::http::Method::GET, "/v1/blobs/").await;
        let (_ta, _tb, cfg_a, cfg_b, paths_a, paths_b, sync_a, sync_b, key_a, key_b) =
            register_pair(&proxy_url).await;

        // Sync baseline so Device B is clean on `rules/AGENTS.md`.
        sync_a.sync_once(&cfg_a, &key_a).await.unwrap();
        sync_b.sync_once(&cfg_b, &key_b).await.unwrap();

        // Device A pushes a new version of `rules/AGENTS.md`.
        fs::write(&paths_a.rules_file, "remote v2 from Mac").unwrap();
        sync_a.sync_once(&cfg_a, &key_a).await.unwrap();

        // Arm the download pause gate and start Device B's sync.
        pause_active.store(true, Ordering::SeqCst);
        let b_rules = paths_b.rules_file.clone();
        let sync_task = tokio::spawn(async move { sync_b.sync_once(&cfg_b, &key_b).await.unwrap() });

        // Wait until Device B is mid-download, save a local edit, then release the download.
        hit_download.notified().await;
        fs::write(&b_rules, "unsynced local edit during download").unwrap();
        release_download.notify_one();

        let rep = sync_task.await.unwrap();
        // Local edit must survive intact, and the remote blob must be saved as a conflict copy (F3).
        assert_eq!(fs::read_to_string(&b_rules).unwrap(), "unsynced local edit during download");
        assert_eq!(rep.conflicts.len(), 1);
        assert_eq!(
            fs::read_to_string(paths_b.root.join(&rep.conflicts[0])).unwrap(),
            "remote v2 from Mac"
        );
    }

    #[tokio::test]
    async fn tombstone_conflict_on_push_recovers_cleanly() {
        let (_s, proxy_url, pause_commit, hit_commit, release_commit) =
            start_gated_server(axum::http::Method::POST, "/v1/sync/commit").await;
        let (_ta, _tb, cfg_a, cfg_b, paths_a, paths_b, sync_a, sync_b, key_a, key_b) =
            register_pair(&proxy_url).await;

        let path_a = paths_a.captures_dir.join("01TOMB-note.md");
        let path_b = paths_b.captures_dir.join("01TOMB-note.md");
        fs::write(&path_a, "initial note").unwrap();
        sync_a.sync_once(&cfg_a, &key_a).await.unwrap();
        sync_b.sync_once(&cfg_b, &key_b).await.unwrap();
        sync_a.sync_once(&cfg_a, &key_a).await.unwrap();

        // Device B edits the note locally and starts syncing. Pause B right before its
        // `POST /v1/sync/commit` (AFTER its pull already finished with no remote changes!).
        fs::write(&path_b, "edited on B during A delete").unwrap();
        pause_commit.store(true, Ordering::SeqCst);
        let cfg_b_c = cfg_b.clone();
        let key_b_c = key_b.clone();
        let paths_b_c = paths_b.clone();
        let b_task = tokio::spawn(async move {
            test_engine(paths_b_c).sync_once(&cfg_b_c, &key_b_c).await.unwrap()
        });
        hit_commit.notified().await;

        // While B's commit is paused, Device A deletes the note and commits the tombstone!
        fs::remove_file(&path_a).unwrap();
        sync_a.sync_once(&cfg_a, &key_a).await.unwrap();

        // Release B's stale commit: server returns `Conflict { server_entry(deleted: true) }`.
        // B must NOT fail trying to download an empty blob_key; it adopts the tombstone rev.
        release_commit.notify_one();
        let rep_b1 = b_task.await.unwrap();
        assert_eq!(rep_b1.pushed, 0);
        assert!(rep_b1.conflicts.is_empty());
        assert_eq!(fs::read_to_string(&path_b).unwrap(), "edited on B during A delete");

        // On B's next cycle, B pushes its preserved edit cleanly on top of the tombstone rev.
        let rep_b2 = sync_b.sync_once(&cfg_b, &key_b).await.unwrap();
        assert_eq!(rep_b2.pushed, 1);

        // Device A pulls and receives B's preserved edit!
        sync_a.sync_once(&cfg_a, &key_a).await.unwrap();
        assert_eq!(fs::read_to_string(&path_a).unwrap(), "edited on B during A delete");
    }

    #[tokio::test]
    async fn sync_lock_serializes_concurrent_cycles_on_one_vault() {
        let (_server, _url, _ta, _tb, cfg_a, cfg_b, paths_a, paths_b, sync_a, sync_b, key_a, key_b) =
            setup_two_devices().await;
        for i in 0..5 {
            fs::write(paths_a.captures_dir.join(format!("01LOCK{i}-note.md")), format!("note {i}")).unwrap();
        }
        let expected = sync_a.scan_syncable_files();

        // Another process holds the lock: a cycle waits for it instead of running alongside.
        let held = fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(sync_a.sync_lock_path())
            .unwrap();
        held.lock().unwrap();
        let waiting = {
            let (paths, cfg, key) = (paths_a.clone(), cfg_a.clone(), key_a.clone());
            tokio::spawn(async move { test_engine(paths).sync_once(&cfg, &key).await })
        };
        tokio::time::sleep(std::time::Duration::from_millis(400)).await;
        assert!(!waiting.is_finished(), "sync_once must wait for sync.lock");
        held.unlock().unwrap();
        drop(held);
        let first = waiting.await.unwrap().unwrap();
        assert_eq!(first.pushed, expected.len());

        // Two cycles started together on one vault (separate engines, like separate processes)
        // never push the same change twice or make self-conflicts.
        for i in 5..10 {
            fs::write(paths_a.captures_dir.join(format!("01LOCK{i}-note.md")), format!("note {i}")).unwrap();
        }
        let other = test_engine(paths_a.clone());
        let (r1, r2) = tokio::join!(sync_a.sync_once(&cfg_a, &key_a), other.sync_once(&cfg_a, &key_a));
        let (r1, r2) = (r1.unwrap(), r2.unwrap());
        assert_eq!(r1.pushed + r2.pushed, 5, "each new file is pushed exactly once");
        assert!(r1.conflicts.is_empty() && r2.conflicts.is_empty());

        let state = sync_a.load_state();
        let on_disk = sync_a.scan_syncable_files();
        assert!(!on_disk.contains_key(".engram/sync.lock"));
        assert!(on_disk.keys().all(|rel| !rel.contains("conflict")), "{on_disk:?}");
        for (rel, hash) in &on_disk {
            assert_eq!(&state.files[rel].plaintext_hash, hash, "{rel} tracked at its current content");
        }

        // Device B receives every file intact.
        sync_b.sync_once(&cfg_b, &key_b).await.unwrap();
        for i in 0..10 {
            let rel = format!("01LOCK{i}-note.md");
            assert_eq!(fs::read_to_string(paths_b.captures_dir.join(&rel)).unwrap(), format!("note {i}"));
        }
        assert!(paths_a.root.join(".engram/sync.lock").exists());
    }

    #[tokio::test]
    async fn keychain_backed_registration_keeps_the_token_out_of_engram_toml() {
        let server_tmp = TempDir::new().unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base_url = format!("http://{}", listener.local_addr().unwrap());
        let state = build_state_from_env(server_tmp.path().to_path_buf(), base_url.clone()).await.unwrap();
        let router = build_router(state);
        tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });

        // Device A keeps its token in a file-backed stand-in for the Keychain.
        let secrets_tmp = TempDir::new().unwrap();
        let store = SecretStore::File(secrets_tmp.path().join("keychain.json"));
        let dev_a = TempDir::new().unwrap();
        let mut cfg_a = init_vault(dev_a.path(), vec![]).unwrap();
        let paths_a = VaultPaths::from_root(&cfg_a.vault_dir);
        let sync_a = SyncEngine::new(paths_a.clone()).with_secret_store(store.clone());
        let reg_a = sync_a.register_device(&mut cfg_a, &base_url, None).await.unwrap();

        assert_eq!(cfg_a.sync.auth_token, None);
        let toml = fs::read_to_string(&paths_a.config_file).unwrap();
        assert!(!toml.contains("auth_token") && !toml.contains(&reg_a.auth_token), "{toml}");
        assert_eq!(store.load_sync_token(&reg_a.vault_id, &cfg_a.device_id).unwrap().as_deref(), Some(reg_a.auth_token.as_str()));

        // Device B has no secret store, so its token stays in engram.toml as before.
        let dev_b = TempDir::new().unwrap();
        let mut cfg_b = init_vault(dev_b.path(), vec![]).unwrap();
        let paths_b = VaultPaths::from_root(&cfg_b.vault_dir);
        let sync_b = test_engine(paths_b.clone());
        let reg_b = sync_b.register_device(&mut cfg_b, &base_url, Some(reg_a.vault_id.clone())).await.unwrap();
        assert_eq!(cfg_b.sync.auth_token.as_deref(), Some(reg_b.auth_token.as_str()));

        // A sync cycle authenticates with the stored token on both sides.
        let key_a = VaultKey::derive_from_passphrase("test-pass", &reg_a.key_salt_b64).unwrap();
        let key_b = VaultKey::derive_from_passphrase("test-pass", &reg_b.key_salt_b64).unwrap();
        fs::write(paths_a.captures_dir.join("01KEYCHAIN-note.md"), "from the keychain device").unwrap();
        let rep = sync_a.sync_once(&cfg_a, &key_a).await.unwrap();
        assert!(rep.pushed >= 1);
        sync_b.sync_once(&cfg_b, &key_b).await.unwrap();
        assert_eq!(fs::read_to_string(paths_b.captures_dir.join("01KEYCHAIN-note.md")).unwrap(), "from the keychain device");

        // Without the stored token (and no legacy one) sync refuses to run.
        store.delete_sync_token(&reg_a.vault_id, &cfg_a.device_id).unwrap();
        let err = sync_a.sync_once(&cfg_a, &key_a).await.unwrap_err().to_string();
        assert!(err.contains("sync token is missing"), "{err}");

        // If another registration retargets the vault to server B (same vault_id/device_id),
        // a sync holding server A's stale config refuses to run instead of sending B's token to A.
        let server_b_tmp = TempDir::new().unwrap();
        let listener_b = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base_url_b = format!("http://{}", listener_b.local_addr().unwrap());
        let state_b = build_state_from_env(server_b_tmp.path().to_path_buf(), base_url_b.clone()).await.unwrap();
        let router_b = build_router(state_b);
        tokio::spawn(async move { axum::serve(listener_b, router_b).await.unwrap() });

        let stale_cfg_a = cfg_a.clone();
        let mut updated_cfg_a = cfg_a.clone();
        let _reg_b2 = sync_a
            .register_device(&mut updated_cfg_a, &base_url_b, Some(reg_a.vault_id.clone()))
            .await
            .unwrap();
        let err = sync_a.sync_once(&stale_cfg_a, &key_a).await.unwrap_err().to_string();
        assert!(err.contains("sync target changed"), "{err}");
    }
}
