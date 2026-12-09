use anyhow::{Context, Result, bail};
use chrono::{DateTime, Utc};
use engram_core::{
    FileLock, SecretStore, SymlinkPolicy, VaultPaths, atomic_write, capture_write_lock,
    is_auxiliary_capture_file, load_capture_file, lock_profile, save_config,
};
use engram_crypto::{VaultKey, blake3_hex, blake3_reader_hex};
use engram_protocol::{
    BlobUrlResponse, EngramConfig, PullChangesResponse, PushCommitRequest, PushCommitResponse,
    RegisterDeviceRequest, RegisterDeviceResponse, SyncStatusSummary, UploadUrlRequest,
};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};
use tracing::{info, warn};
use url::Url;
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
    #[serde(default)]
    pub deleted: bool,
    /// True when `rev`/`plaintext_hash` reflect a remote version stored only in a conflict copy
    /// while the live path kept a different local edit. Step 3 never issues a remote tombstone
    /// for `conflict_only` entries if the user deletes their local copy (TLC-proven F7 fix).
    #[serde(default)]
    pub conflict_only: bool,
    /// Cached file mtime (nanoseconds since UNIX epoch) for racy-git O(1) stat fast-path.
    #[serde(default)]
    pub mtime_ns: Option<i128>,
    #[serde(default)]
    pub size_bytes: Option<u64>,
}

impl TrackedFile {
    fn clean(rev: i64, plaintext_hash: String, stat: Option<(i128, u64)>) -> Self {
        Self {
            rev,
            plaintext_hash,
            deleted: false,
            conflict_only: false,
            mtime_ns: stat.map(|(m, _)| m),
            size_bytes: stat.map(|(_, s)| s),
        }
    }

    fn conflict(rev: i64, plaintext_hash: String) -> Self {
        Self {
            rev,
            plaintext_hash,
            deleted: false,
            conflict_only: true,
            mtime_ns: None,
            size_bytes: None,
        }
    }

    fn tombstone(rev: i64, plaintext_hash: String) -> Self {
        Self {
            rev,
            plaintext_hash,
            deleted: true,
            conflict_only: false,
            mtime_ns: None,
            size_bytes: None,
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SyncCycleReport {
    pub pulled: usize,
    pub pushed: usize,
    pub conflicts: Vec<String>,
    pub latest_rev: i64,
}

/// Vault capture file change emitted after a sync pull applies files to disk.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CaptureTouch {
    Updated(String),
    Deleted {
        rel_path: String,
        id: Option<String>,
    },
}

/// Decoupled observer invoked after [`SyncEngine::sync_once`] writes or removes capture files on
/// disk, letting `engram-sync` remain a pure E2EE file-sync crate independent of SQLite/index crates.
pub trait VaultIndexSink: Send + Sync {
    fn on_capture_changes(&self, paths: &VaultPaths, changes: &[CaptureTouch]);
}

pub struct SyncEngine {
    paths: VaultPaths,
    http: reqwest::Client,
    /// Where the sync bearer token is kept instead of `engram.toml`.
    secrets: SecretStore,
    /// Optional index observer notified after capture files change during pull.
    index_sink: Option<Arc<dyn VaultIndexSink>>,
}

impl SyncEngine {
    pub fn new(paths: VaultPaths) -> Self {
        let http = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(std::time::Duration::from_secs(5))
            .timeout(std::time::Duration::from_secs(60))
            .build()
            .unwrap_or_else(|_| reqwest::Client::new());
        Self {
            paths,
            http,
            secrets: SecretStore::from_env(),
            index_sink: None,
        }
    }

    /// Keep the sync token in `secrets` instead of the store `ENGRAM_KEYCHAIN_BACKEND` selects.
    pub fn with_secret_store(mut self, secrets: SecretStore) -> Self {
        self.secrets = secrets;
        self
    }

    /// Notify `sink` whenever a sync pull writes or deletes capture files on disk.
    pub fn with_index_sink(mut self, sink: Arc<dyn VaultIndexSink>) -> Self {
        self.index_sink = Some(sink);
        self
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
        atomic_write(
            &self.paths.sync_state_file,
            &bytes,
            None,
            SymlinkPolicy::Reject,
        )
    }

    pub fn status_summary(&self, cfg: &EngramConfig) -> SyncStatusSummary {
        let state = self.load_state();
        let conflicts = state
            .conflicts
            .iter()
            .filter(|rel| self.paths.root.join(rel).exists())
            .cloned()
            .collect();

        // When sync is disabled, avoid walking and hashing the entire vault on every status check.
        let pending_changes = if cfg.sync.enabled {
            let disk_files = self.scan_syncable_files_cached(&state);
            let mut pending = 0usize;
            for (rel, hash) in &disk_files {
                match state.files.get(rel) {
                    Some(t) if !t.deleted && !t.conflict_only && &t.plaintext_hash == hash => {}
                    _ => pending += 1,
                }
            }
            for (rel, t) in &state.files {
                if !t.deleted && !t.conflict_only && !disk_files.contains_key(rel) {
                    pending += 1;
                }
            }
            pending
        } else {
            0
        };

        SyncStatusSummary {
            enabled: cfg.sync.enabled,
            server_url: cfg.sync.server_url.clone(),
            vault_id: cfg.sync.vault_id.clone(),
            last_synced_rev: state.last_synced_rev,
            last_sync_at: state.last_sync_at,
            pending_changes,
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
            bail!("device registration failed: {}", resp.status());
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
            let prev_token = secrets
                .load_sync_token(&vault_id, &device_id)
                .ok()
                .flatten();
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
    pub async fn register_device(
        &self,
        cfg: &mut EngramConfig,
        server_url: &str,
        vault_id_override: Option<String>,
    ) -> Result<RegisterDeviceResponse> {
        let base = server_url.trim_end_matches('/');
        let reg = self
            .request_registration(cfg, base, vault_id_override, false)
            .await?;
        let latest = self.commit_registration(base, &reg).await?;
        *cfg = latest;
        Ok(reg)
    }

    /// Path of the cross-process lock held for the length of one sync cycle.
    pub fn sync_lock_path(&self) -> PathBuf {
        self.paths.root.join(".engram").join("sync.lock")
    }

    /// Wait for an exclusive OS lock on [`Self::sync_lock_path`]. Released on drop.
    pub async fn acquire_sync_lock(&self) -> Result<FileLock> {
        let path = self.sync_lock_path();
        tokio::task::spawn_blocking(move || FileLock::acquire(&path))
            .await
            .context("sync lock task failed")?
    }

    async fn snapshot_credentials(
        &self,
        expected_cfg: &EngramConfig,
    ) -> Result<(String, String, String)> {
        let snapshot_paths = self.paths.clone();
        let snapshot_secrets = self.secrets.clone();
        let expected_cfg = expected_cfg.clone();
        tokio::task::spawn_blocking(move || -> Result<(String, String, String)> {
            let _file_lock = engram_core::lock_config(&snapshot_paths)?;
            let latest = if snapshot_paths.config_file.exists() {
                engram_core::load_config(&snapshot_paths)?
            } else {
                expected_cfg.clone()
            };
            let norm = |u: Option<&str>| u.map(|s| s.trim_end_matches('/').to_string());
            if latest.device_id != expected_cfg.device_id
                || norm(latest.sync.server_url.as_deref())
                    != norm(expected_cfg.sync.server_url.as_deref())
                || latest.sync.vault_id != expected_cfg.sync.vault_id
                || latest.sync.key_salt_b64 != expected_cfg.sync.key_salt_b64
            {
                bail!("sync target changed on disk; retry sync with the updated configuration");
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
        .context("sync credential snapshot task failed")?
    }

    /// Run a full pull-then-push E2EE sync cycle.
    ///
    /// Holds `.engram/sync.lock` for the whole cycle, checkpoints `sync_state.json` after each
    /// applied/committed entry (F6), and preserves remote edits against local deletes (F7).
    pub async fn sync_once(
        &self,
        cfg: &EngramConfig,
        vault_key: &VaultKey,
    ) -> Result<SyncCycleReport> {
        let _sync_lock = self.acquire_sync_lock().await?;
        let (server_url, vault_id, token) = self.snapshot_credentials(cfg).await?;
        let server_url = server_url.as_str();
        let vault_id = vault_id.as_str();
        let token = token.as_str();

        let mut state = self.load_state();
        let mut report = SyncCycleReport {
            latest_rev: state.last_synced_rev,
            ..Default::default()
        };

        // 1. PULL remote changes since last_synced_rev
        let capture_touches = self
            .pull_phase(
                server_url,
                vault_id,
                token,
                vault_key,
                &mut state,
                &mut report,
            )
            .await?;

        // 2. PUSH local new/modified files
        let disk_files = self.scan_syncable_files_cached(&state);
        self.push_writes_phase(
            server_url,
            vault_id,
            token,
            &cfg.device_id,
            vault_key,
            &disk_files,
            &mut state,
            &mut report,
        )
        .await?;

        // 3. PUSH local deletions for previously tracked live files removed from disk
        self.push_deletes_phase(
            server_url,
            token,
            &cfg.device_id,
            &disk_files,
            &mut state,
            &mut report,
        )
        .await?;

        state
            .conflicts
            .retain(|rel| self.paths.root.join(rel).exists());
        state.last_sync_at = Some(Utc::now());
        report.latest_rev = state.last_synced_rev;
        self.save_state(&state)?;

        if !capture_touches.is_empty() {
            self.apply_capture_index_updates(&capture_touches);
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

    async fn pull_phase(
        &self,
        server_url: &str,
        vault_id: &str,
        token: &str,
        vault_key: &VaultKey,
        state: &mut LocalSyncState,
        report: &mut SyncCycleReport,
    ) -> Result<Vec<CaptureTouch>> {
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

        let mut capture_touches = Vec::new();
        for entry in pull.entries {
            if !is_safe_sync_rel_path(&entry.rel_path) {
                warn!(
                    "ignoring unsafe sync path from server: {:?}",
                    entry.rel_path
                );
                state.last_synced_rev = state.last_synced_rev.max(entry.rev);
                continue;
            }
            let tracked = state.files.get(&entry.rel_path).cloned();
            if tracked.as_ref().is_some_and(|t| t.rev >= entry.rev) {
                state.last_synced_rev = state.last_synced_rev.max(entry.rev);
                continue;
            }
            let full_path = self.paths.root.join(&entry.rel_path);
            let local_hash = hash_file_streaming(&full_path);
            let local_dirty = is_local_dirty(local_hash.as_deref(), tracked.as_ref());

            if entry.deleted {
                if !local_dirty && full_path.exists() {
                    let deleted_id = self.remove_vault_file_locked(&entry.rel_path, &full_path);
                    report.pulled += 1;
                    if entry.rel_path.starts_with("captures/") {
                        capture_touches.push(CaptureTouch::Deleted {
                            rel_path: entry.rel_path.clone(),
                            id: deleted_id,
                        });
                    }
                }
                state.files.insert(
                    entry.rel_path.clone(),
                    TrackedFile::tombstone(entry.rev, entry.plaintext_hash),
                );
                state.last_synced_rev = state.last_synced_rev.max(entry.rev);
                self.save_state(state)?;
                continue;
            }

            if local_hash.as_deref() == Some(entry.plaintext_hash.as_str()) {
                state.files.insert(
                    entry.rel_path.clone(),
                    TrackedFile::clean(entry.rev, entry.plaintext_hash, file_stat(&full_path)),
                );
                state.last_synced_rev = state.last_synced_rev.max(entry.rev);
                self.save_state(state)?;
                continue;
            }

            let plaintext = self
                .download_and_decrypt(
                    server_url,
                    token,
                    vault_id,
                    &entry.rel_path,
                    &entry.blob_key,
                    &entry.ciphertext_hash,
                    &entry.plaintext_hash,
                    vault_key,
                )
                .await?;

            // Re-check disk state after the network await (F3).
            let local_hash_now = hash_file_streaming(&full_path);
            if local_hash_now.as_deref() == Some(entry.plaintext_hash.as_str()) {
                state.files.insert(
                    entry.rel_path.clone(),
                    TrackedFile::clean(entry.rev, entry.plaintext_hash, file_stat(&full_path)),
                );
            } else if local_hash_now.is_some()
                && is_local_dirty(local_hash_now.as_deref(), tracked.as_ref())
            {
                // Local edit collides with remote edit -> keep local live, preserve remote as
                // conflict copy (F2), and mark `conflict_only` so deleting local never tombstones
                // remote (F7).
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
                state.files.insert(
                    entry.rel_path.clone(),
                    TrackedFile::conflict(entry.rev, entry.plaintext_hash),
                );
            } else {
                // Clean pull OR local-delete vs newer remote-edit: restore remote to live disk
                // so a local delete never silently wipes a concurrent remote edit (F7).
                self.write_vault_file_locked(&entry.rel_path, &full_path, &plaintext)?;
                report.pulled += 1;
                if entry.rel_path.starts_with("captures/") {
                    capture_touches.push(CaptureTouch::Updated(entry.rel_path.clone()));
                }
                state.files.insert(
                    entry.rel_path.clone(),
                    TrackedFile::clean(entry.rev, entry.plaintext_hash, file_stat(&full_path)),
                );
            }
            state.last_synced_rev = state.last_synced_rev.max(entry.rev);
            // Checkpoint immediately after applying each entry so a mid-pull crash can never
            // cause a later cycle to mistake this pulled version for a dirty local edit (F6).
            self.save_state(state)?;
        }
        state.last_synced_rev = state.last_synced_rev.max(pull.latest_rev);
        Ok(capture_touches)
    }

    #[allow(clippy::too_many_arguments)]
    async fn push_writes_phase(
        &self,
        server_url: &str,
        vault_id: &str,
        token: &str,
        device_id: &str,
        vault_key: &VaultKey,
        disk_files: &BTreeMap<String, String>,
        state: &mut LocalSyncState,
        report: &mut SyncCycleReport,
    ) -> Result<()> {
        for (rel_path, scan_hash) in disk_files {
            let tracked = state.files.get(rel_path);
            let unchanged = tracked
                .map(|t| !t.deleted && !t.conflict_only && &t.plaintext_hash == scan_hash)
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
            // Always hash the exact bytes being encrypted (F5).
            let plaintext_hash = blake3_hex(&plaintext);
            if tracked.is_some_and(|t| {
                !t.deleted && !t.conflict_only && t.plaintext_hash == plaintext_hash
            }) {
                continue;
            }
            let stat_now = file_stat(&full_path);
            let aad = format!("{vault_id}:{rel_path}");
            let ciphertext = vault_key.encrypt(&plaintext, aad.as_bytes())?;
            let ciphertext_len = ciphertext.len() as u64;
            let ciphertext_hash = blake3_hex(&ciphertext);
            let blob_key = format!("{ciphertext_hash}.enc");

            let up: BlobUrlResponse = self
                .http
                .post(format!("{server_url}/v1/sync/upload-url"))
                .bearer_auth(token)
                .json(&UploadUrlRequest {
                    blob_key: blob_key.clone(),
                    size_bytes: ciphertext_len,
                })
                .send()
                .await?
                .error_for_status()?
                .json()
                .await?;

            let mut put_req = self.http.put(&up.url).body(ciphertext);
            if same_origin(&up.url, server_url) {
                put_req = put_req.bearer_auth(token);
            }
            put_req.send().await?.error_for_status()?;

            let commit_resp: PushCommitResponse = self
                .http
                .post(format!("{server_url}/v1/sync/commit"))
                .bearer_auth(token)
                .json(&PushCommitRequest {
                    rel_path: rel_path.clone(),
                    base_rev,
                    blob_key,
                    ciphertext_hash,
                    plaintext_hash,
                    size_bytes: ciphertext_len,
                    deleted: false,
                    device_id: device_id.to_string(),
                })
                .send()
                .await?
                .error_for_status()?
                .json()
                .await?;

            match commit_resp {
                PushCommitResponse::Committed { entry } => {
                    report.pushed += 1;
                    // Do NOT advance `last_synced_rev` here (F1).
                    state.files.insert(
                        rel_path.clone(),
                        TrackedFile::clean(entry.rev, entry.plaintext_hash, stat_now),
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
                                &server_entry.ciphertext_hash,
                                &server_entry.plaintext_hash,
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
                        state.files.insert(
                            rel_path.clone(),
                            TrackedFile::conflict(server_entry.rev, server_entry.plaintext_hash),
                        );
                    } else {
                        state.files.insert(
                            rel_path.clone(),
                            TrackedFile::tombstone(server_entry.rev, server_entry.plaintext_hash),
                        );
                    }
                }
            }
            self.save_state(state)?;
        }
        Ok(())
    }

    async fn push_deletes_phase(
        &self,
        server_url: &str,
        token: &str,
        device_id: &str,
        disk_files: &BTreeMap<String, String>,
        state: &mut LocalSyncState,
        report: &mut SyncCycleReport,
    ) -> Result<()> {
        let tracked_paths: Vec<String> = state.files.keys().cloned().collect();
        for rel_path in tracked_paths {
            let Some(t) = state.files.get(&rel_path).cloned() else {
                continue;
            };
            if t.deleted
                || t.conflict_only
                || disk_files.contains_key(&rel_path)
                || self.paths.root.join(&rel_path).exists()
            {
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
                    device_id: device_id.to_string(),
                })
                .send()
                .await?
                .error_for_status()?
                .json()
                .await?;
            if let PushCommitResponse::Committed { entry } = commit_resp {
                report.pushed += 1;
                // Do NOT advance `last_synced_rev` here (F1).
                state
                    .files
                    .insert(rel_path, TrackedFile::tombstone(entry.rev, String::new()));
                self.save_state(state)?;
            }
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    async fn download_and_decrypt(
        &self,
        server_url: &str,
        token: &str,
        vault_id: &str,
        rel_path: &str,
        blob_key: &str,
        expected_ciphertext_hash: &str,
        expected_plaintext_hash: &str,
        vault_key: &VaultKey,
    ) -> Result<Vec<u8>> {
        let encoded_key: String =
            url::form_urlencoded::byte_serialize(blob_key.as_bytes()).collect();
        let dl: BlobUrlResponse = self
            .http
            .get(format!(
                "{server_url}/v1/sync/download-url?blob_key={encoded_key}"
            ))
            .bearer_auth(token)
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;

        let mut get_req = self.http.get(&dl.url);
        if same_origin(&dl.url, server_url) {
            get_req = get_req.bearer_auth(token);
        }
        let ciphertext = get_req.send().await?.error_for_status()?.bytes().await?;
        if !expected_ciphertext_hash.is_empty()
            && blake3_hex(&ciphertext) != expected_ciphertext_hash
        {
            bail!("ciphertext hash mismatch for {rel_path}");
        }
        let aad = format!("{vault_id}:{rel_path}");
        let plaintext = vault_key.decrypt(&ciphertext, aad.as_bytes())?;
        if !expected_plaintext_hash.is_empty() && blake3_hex(&plaintext) != expected_plaintext_hash
        {
            bail!("plaintext hash mismatch for {rel_path}");
        }
        Ok(plaintext)
    }

    fn write_vault_file_locked(
        &self,
        rel_path: &str,
        full_path: &Path,
        bytes: &[u8],
    ) -> Result<()> {
        if rel_path == "profile.md" {
            let _lock = lock_profile(&self.paths)?;
            return atomic_write(full_path, bytes, None, SymlinkPolicy::Reject);
        }
        if let Some(id) = capture_id_from_rel_path(rel_path) {
            let _lock = capture_write_lock(&self.paths, id)?;
            return atomic_write(full_path, bytes, None, SymlinkPolicy::Reject);
        }
        atomic_write(full_path, bytes, None, SymlinkPolicy::Reject)
    }

    fn remove_vault_file_locked(&self, rel_path: &str, full_path: &Path) -> Option<String> {
        if rel_path == "profile.md" {
            let _lock = lock_profile(&self.paths).ok();
            let _ = fs::remove_file(full_path);
            return None;
        }
        let _cap_lock = capture_id_from_rel_path(rel_path)
            .and_then(|id| capture_write_lock(&self.paths, id).ok());
        let id = if rel_path.starts_with("captures/") {
            load_capture_file(&self.paths, full_path)
                .ok()
                .map(|c| c.frontmatter.id)
        } else {
            None
        };
        let _ = fs::remove_file(full_path);
        id
    }

    fn apply_capture_index_updates(&self, touches: &[CaptureTouch]) {
        if let Some(sink) = &self.index_sink {
            sink.on_capture_changes(&self.paths, touches);
        }
    }

    fn scan_syncable_files_cached(&self, state: &LocalSyncState) -> BTreeMap<String, String> {
        let now_ns = now_unix_ns();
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
            if !is_safe_sync_rel_path(&rel) {
                continue;
            }
            let stat = entry.metadata().ok().and_then(|m| stat_from_meta(&m));
            // Racy-git stat fast-path: skip reading/hashing files unchanged for >= 1s.
            if let (Some((mtime_ns, size_bytes)), Some(t)) = (stat, state.files.get(&rel)) {
                if !t.deleted
                    && !t.conflict_only
                    && t.mtime_ns == Some(mtime_ns)
                    && t.size_bytes == Some(size_bytes)
                    && now_ns.saturating_sub(mtime_ns) >= 1_000_000_000
                {
                    map.insert(rel, t.plaintext_hash.clone());
                    continue;
                }
            }
            if let Some(hash) = hash_file_streaming(path) {
                map.insert(rel, hash);
            }
        }
        map
    }
}

fn now_unix_ns() -> i128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos() as i128)
        .unwrap_or(0)
}

fn stat_from_meta(meta: &fs::Metadata) -> Option<(i128, u64)> {
    let mtime = meta.modified().ok()?.duration_since(UNIX_EPOCH).ok()?;
    Some((mtime.as_nanos() as i128, meta.len()))
}

fn file_stat(path: &Path) -> Option<(i128, u64)> {
    stat_from_meta(&fs::metadata(path).ok()?)
}

fn hash_file_streaming(path: &Path) -> Option<String> {
    let file = fs::File::open(path).ok()?;
    blake3_reader_hex(file).ok()
}

fn same_origin(target_url: &str, server_url: &str) -> bool {
    match (Url::parse(target_url), Url::parse(server_url)) {
        (Ok(a), Ok(b)) => a.origin() == b.origin(),
        _ => false,
    }
}

/// Strictly validate a relative vault path before reading or writing it during sync.
fn is_safe_sync_rel_path(rel: &str) -> bool {
    if rel.is_empty() || rel.contains('\\') || rel.contains('\0') {
        return false;
    }
    let mut comps = Path::new(rel).components();
    let Some(Component::Normal(first)) = comps.next() else {
        return false;
    };
    let first_lower = first.to_string_lossy().to_ascii_lowercase();
    if matches!(
        first_lower.as_str(),
        ".engram" | ".git" | ".ds_store" | ".gitignore" | "engram.toml"
    ) {
        return false;
    }
    for comp in comps {
        if !matches!(comp, Component::Normal(_)) {
            return false;
        }
    }
    !is_auxiliary_capture_file(rel)
}

fn capture_id_from_rel_path(rel_path: &str) -> Option<&str> {
    let file = rel_path.strip_prefix("captures/")?;
    if file.contains('/') || !file.ends_with(".md") {
        return None;
    }
    let stem = file.strip_suffix(".md")?;
    let id = stem.split('-').next().unwrap_or(stem);
    (!id.is_empty()).then_some(id)
}

fn is_local_dirty(local_hash: Option<&str>, tracked: Option<&TrackedFile>) -> bool {
    match (local_hash, tracked) {
        (Some(h), Some(t)) => h != t.plaintext_hash.as_str(),
        (Some(_), None) => true,
        (None, Some(t)) => !t.deleted && !t.conflict_only,
        (None, None) => false,
    }
}

fn temp_sibling_path(path: &Path) -> PathBuf {
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let n = SEQ.fetch_add(1, Ordering::Relaxed);
    let name = path.file_name().and_then(|s| s.to_str()).unwrap_or("file");
    path.with_file_name(format!(".{name}.engram-tmp-{}-{n}", std::process::id()))
}

struct TempFileGuard(PathBuf);

impl Drop for TempFileGuard {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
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
    matches!(
        err.kind(),
        std::io::ErrorKind::Unsupported | std::io::ErrorKind::PermissionDenied
    ) || matches!(err.raw_os_error(), Some(1 | 18 | 45 | 95))
}

/// Write a conflict copy without ever overwriting an existing copy that holds different bytes (F2).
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
        match fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&full)
        {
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
    bail!("could not allocate a unique conflict copy filename for {rel_path}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use engram_core::{init_vault, write_capture};
    use engram_protocol::CaptureRequest;
    use engram_server::{build_router, build_state_from_env};
    use std::sync::Arc;
    use std::sync::atomic::AtomicBool;
    use tempfile::TempDir;
    use tokio::sync::Notify;

    fn test_engine(paths: VaultPaths) -> SyncEngine {
        SyncEngine::new(paths).with_secret_store(SecretStore::Disabled)
    }

    struct Device {
        _tmp: TempDir,
        cfg: EngramConfig,
        paths: VaultPaths,
        sync: SyncEngine,
        key: VaultKey,
    }

    impl Device {
        async fn sync_once(&self) -> Result<SyncCycleReport> {
            self.sync.sync_once(&self.cfg, &self.key).await
        }
    }

    struct TestCluster {
        server_tmp: TempDir,
        base_url: String,
        a: Device,
        b: Device,
    }

    impl TestCluster {
        async fn start() -> Self {
            let server_tmp = TempDir::new().unwrap();
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let base_url = format!("http://{}", listener.local_addr().unwrap());
            let state = build_state_from_env(server_tmp.path().to_path_buf(), base_url.clone())
                .await
                .unwrap();
            let router = build_router(state);
            tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
            Self::with_server(server_tmp, base_url).await
        }

        async fn start_gated(
            pause_method: axum::http::Method,
            pause_prefix: &'static str,
        ) -> (Self, Arc<AtomicBool>, Arc<Notify>, Arc<Notify>) {
            let server_tmp = TempDir::new().unwrap();
            let real_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let real_addr = real_listener.local_addr().unwrap();
            let proxy_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let proxy_url = format!("http://{}", proxy_listener.local_addr().unwrap());

            let state = build_state_from_env(server_tmp.path().to_path_buf(), proxy_url.clone())
                .await
                .unwrap();
            let real_router = build_router(state);
            tokio::spawn(async move { axum::serve(real_listener, real_router).await.unwrap() });

            let pause_active = Arc::new(AtomicBool::new(false));
            let hit = Arc::new(Notify::new());
            let release = Arc::new(Notify::new());
            let http = reqwest::Client::new();
            let (pa, ph, pr) = (pause_active.clone(), hit.clone(), release.clone());

            let proxy = axum::Router::new().fallback(move |req: axum::extract::Request| {
                let (http, pa, ph, pr, pm) = (
                    http.clone(),
                    pa.clone(),
                    ph.clone(),
                    pr.clone(),
                    pause_method.clone(),
                );
                async move {
                    let method = req.method().clone();
                    let uri = req.uri().clone();
                    let path_q = uri.path_and_query().map(|pq| pq.as_str()).unwrap_or("/");
                    if method == pm
                        && path_q.starts_with(pause_prefix)
                        && pa.swap(false, Ordering::SeqCst)
                    {
                        ph.notify_one();
                        pr.notified().await;
                    }
                    let headers = req.headers().clone();
                    let body = axum::body::to_bytes(req.into_body(), 64 * 1024 * 1024)
                        .await
                        .unwrap();
                    let mut builder = http.request(method, format!("http://{real_addr}{path_q}"));
                    for name in ["authorization", "content-type"] {
                        if let Some(v) = headers.get(name) {
                            builder = builder.header(name, v);
                        }
                    }
                    let resp = builder.body(body).send().await.unwrap();
                    let status = resp.status();
                    let resp_bytes = resp.bytes().await.unwrap();
                    (status, resp_bytes)
                }
            });
            tokio::spawn(async move { axum::serve(proxy_listener, proxy).await.unwrap() });

            let cluster = Self::with_server(server_tmp, proxy_url).await;
            (cluster, pause_active, hit, release)
        }

        async fn with_server(server_tmp: TempDir, base_url: String) -> Self {
            let dev_a_tmp = TempDir::new().unwrap();
            let dev_b_tmp = TempDir::new().unwrap();
            let mut cfg_a = init_vault(dev_a_tmp.path()).unwrap();
            let mut cfg_b = init_vault(dev_b_tmp.path()).unwrap();
            let paths_a = VaultPaths::from_root(&cfg_a.vault_dir);
            let paths_b = VaultPaths::from_root(&cfg_b.vault_dir);
            fs::write(&paths_a.profile_file, "# About Me\n").unwrap();
            fs::write(&paths_b.profile_file, "# About Me\n").unwrap();
            let sync_a = test_engine(paths_a.clone());
            let sync_b = test_engine(paths_b.clone());
            let reg_a = sync_a
                .register_device(&mut cfg_a, &base_url, None)
                .await
                .unwrap();
            let reg_b = sync_b
                .register_device(&mut cfg_b, &base_url, Some(reg_a.vault_id.clone()))
                .await
                .unwrap();
            assert_eq!(reg_a.key_salt_b64, reg_b.key_salt_b64);
            let key_a = VaultKey::derive_from_passphrase("test-pass", &reg_a.key_salt_b64).unwrap();
            let key_b = VaultKey::derive_from_passphrase("test-pass", &reg_b.key_salt_b64).unwrap();
            Self {
                server_tmp,
                base_url,
                a: Device {
                    _tmp: dev_a_tmp,
                    cfg: cfg_a,
                    paths: paths_a,
                    sync: sync_a,
                    key: key_a,
                },
                b: Device {
                    _tmp: dev_b_tmp,
                    cfg: cfg_b,
                    paths: paths_b,
                    sync: sync_b,
                    key: key_b,
                },
            }
        }

        async fn sync_baseline(&self) {
            self.a.sync_once().await.unwrap();
            self.b.sync_once().await.unwrap();
            self.a.sync_once().await.unwrap();
        }
    }

    #[tokio::test]
    async fn e2ee_two_device_sync_large_attachment_and_conflict_preservation() {
        let c = TestCluster::start().await;

        let cap = write_capture(
            &c.a.paths,
            &CaptureRequest {
                content: "https://youtube.com/watch?v=sync999".into(),
                intent: "save this video for pacing inspo".into(),
                title: Some("Synced Video Inspo".into()),
                tags: vec!["pacing".into()],
                ..Default::default()
            },
            "video-editing".into(),
            vec!["inspiration".into()],
            0.95,
        )
        .unwrap();
        // >2 MiB attachment also syncs end-to-end.
        let big_att = vec![0x5Au8; 2 * 1024 * 1024 + 50_000];
        fs::write(c.a.paths.attachments_dir.join("big.bin"), &big_att).unwrap();

        let rep_a = c.a.sync_once().await.unwrap();
        assert!(rep_a.pushed >= 2);

        // Verify stored server blobs are encrypted (never contain plaintext).
        for entry in WalkDir::new(c.server_tmp.path().join("blobs"))
            .into_iter()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_type().is_file())
        {
            let raw = fs::read(entry.path()).unwrap();
            assert_eq!(&raw[..4], b"ENG1");
            assert!(!String::from_utf8_lossy(&raw).contains("sync999"));
        }

        let seen_touches: Arc<std::sync::Mutex<Vec<CaptureTouch>>> = Arc::default();
        struct RecordingSink(Arc<std::sync::Mutex<Vec<CaptureTouch>>>);
        impl VaultIndexSink for RecordingSink {
            fn on_capture_changes(&self, _paths: &VaultPaths, changes: &[CaptureTouch]) {
                self.0.lock().unwrap().extend(changes.iter().cloned());
            }
        }
        let sync_b_with_sink = SyncEngine::new(c.b.paths.clone())
            .with_secret_store(SecretStore::Disabled)
            .with_index_sink(Arc::new(RecordingSink(seen_touches.clone())));

        let rep_b = sync_b_with_sink
            .sync_once(&c.b.cfg, &c.b.key)
            .await
            .unwrap();
        assert!(rep_b.pulled >= 2);
        assert!(c.b.paths.root.join(&cap.rel_path).exists());
        assert_eq!(
            fs::read(c.b.paths.attachments_dir.join("big.bin"))
                .unwrap()
                .len(),
            big_att.len()
        );
        let pulled_cap =
            load_capture_file(&c.b.paths, &c.b.paths.root.join(&cap.rel_path)).unwrap();
        assert_eq!(pulled_cap.frontmatter.title, "Synced Video Inspo");
        assert!(
            seen_touches
                .lock()
                .unwrap()
                .contains(&CaptureTouch::Updated(cap.rel_path.clone())),
            "VaultIndexSink must receive pulled capture changes"
        );

        // Concurrent edits on profile.md -> conflict copy preserved.
        fs::write(&c.a.paths.profile_file, "# Profile edited on MacBook\n").unwrap();
        c.a.sync_once().await.unwrap();
        fs::write(&c.b.paths.profile_file, "# Profile edited offline on VPS\n").unwrap();
        let conflict_rep = c.b.sync_once().await.unwrap();
        assert_eq!(conflict_rep.conflicts.len(), 1);
        assert!(c.b.paths.root.join(&conflict_rep.conflicts[0]).exists());
    }

    #[tokio::test]
    async fn f1_push_does_not_advance_cursor_and_no_spurious_self_conflict() {
        let (c, pause_commit, hit, release) =
            TestCluster::start_gated(axum::http::Method::POST, "/v1/sync/commit").await;
        c.sync_baseline().await;
        let baseline_rev = c.b.sync.load_state().last_synced_rev;

        fs::write(c.b.paths.captures_dir.join("01F1B-from-b.md"), "from B").unwrap();
        pause_commit.store(true, Ordering::SeqCst);
        let (cfg_b, key_b, paths_b) = (c.b.cfg.clone(), c.b.key.clone(), c.b.paths.clone());
        let b_task = tokio::spawn(async move {
            test_engine(paths_b)
                .sync_once(&cfg_b, &key_b)
                .await
                .unwrap()
        });
        hit.notified().await;

        let file_a = c.a.paths.captures_dir.join("01F1A-from-a.md");
        fs::write(&file_a, "v1 from A").unwrap();
        c.a.sync_once().await.unwrap();
        release.notify_one();

        let rep_b = b_task.await.unwrap();
        assert_eq!(rep_b.pushed, 1);
        assert_eq!(c.b.sync.load_state().last_synced_rev, baseline_rev);

        let rep_b2 = c.b.sync_once().await.unwrap();
        assert!(rep_b2.pulled >= 1);
        assert_eq!(
            fs::read_to_string(c.b.paths.captures_dir.join("01F1A-from-a.md")).unwrap(),
            "v1 from A"
        );

        fs::write(&file_a, "v2 from A before pull").unwrap();
        let rep_a2 = c.a.sync_once().await.unwrap();
        assert!(rep_a2.conflicts.is_empty(), "{:?}", rep_a2.conflicts);
        assert_eq!(
            fs::read_to_string(&file_a).unwrap(),
            "v2 from A before pull"
        );
    }

    #[tokio::test]
    async fn f2_repeated_conflicts_from_same_device_preserve_every_version() {
        let c = TestCluster::start().await;
        c.sync_baseline().await;

        fs::write(&c.a.paths.profile_file, "v1 from mac").unwrap();
        c.a.sync_once().await.unwrap();
        fs::write(&c.b.paths.profile_file, "v2 from phone").unwrap();
        let r1 = c.b.sync_once().await.unwrap();
        assert_eq!(r1.conflicts.len(), 1);
        let c1 = r1.conflicts[0].clone();
        assert_eq!(
            fs::read_to_string(c.b.paths.root.join(&c1)).unwrap(),
            "v1 from mac"
        );

        c.a.sync_once().await.unwrap();

        fs::write(&c.a.paths.profile_file, "v3 from mac").unwrap();
        c.a.sync_once().await.unwrap();
        fs::write(&c.b.paths.profile_file, "v4 from phone").unwrap();
        let r2 = c.b.sync_once().await.unwrap();
        assert_eq!(r2.conflicts.len(), 1);
        let c2 = r2.conflicts[0].clone();

        assert_ne!(c1, c2);
        assert_eq!(
            fs::read_to_string(c.b.paths.root.join(&c1)).unwrap(),
            "v1 from mac"
        );
        assert_eq!(
            fs::read_to_string(c.b.paths.root.join(&c2)).unwrap(),
            "v3 from mac"
        );
        assert_eq!(
            fs::read_to_string(&c.b.paths.profile_file).unwrap(),
            "v4 from phone"
        );

        fs::remove_file(c.b.paths.root.join(&c1)).unwrap();
        assert_eq!(c.b.sync.status_summary(&c.b.cfg).conflicts, vec![c2]);

        let p1 = write_conflict_copy(
            &c.b.paths.root,
            "profile.md",
            "mac",
            99,
            "deadbeef",
            b"alpha",
        )
        .unwrap();
        let p_idem = write_conflict_copy(
            &c.b.paths.root,
            "profile.md",
            "mac",
            99,
            "deadbeef",
            b"alpha",
        )
        .unwrap();
        assert_eq!(p1, p_idem);
        let p2 = write_conflict_copy(
            &c.b.paths.root,
            "profile.md",
            "mac",
            99,
            "deadbeef",
            b"beta",
        )
        .unwrap();
        assert_ne!(p1, p2);
    }

    #[tokio::test]
    async fn f3_local_save_during_download_is_preserved_as_conflict() {
        let (c, pause_active, hit_download, release_download) =
            TestCluster::start_gated(axum::http::Method::GET, "/v1/blobs/").await;
        c.sync_baseline().await;

        fs::write(&c.a.paths.profile_file, "remote v2 from Mac").unwrap();
        c.a.sync_once().await.unwrap();

        pause_active.store(true, Ordering::SeqCst);
        let b_profile = c.b.paths.profile_file.clone();
        let (cfg_b, key_b, paths_b) = (c.b.cfg.clone(), c.b.key.clone(), c.b.paths.clone());
        let sync_task = tokio::spawn(async move {
            test_engine(paths_b)
                .sync_once(&cfg_b, &key_b)
                .await
                .unwrap()
        });

        hit_download.notified().await;
        fs::write(&b_profile, "unsynced local edit during download").unwrap();
        release_download.notify_one();

        let rep = sync_task.await.unwrap();
        assert_eq!(
            fs::read_to_string(&b_profile).unwrap(),
            "unsynced local edit during download"
        );
        assert_eq!(rep.conflicts.len(), 1);
        assert_eq!(
            fs::read_to_string(c.b.paths.root.join(&rep.conflicts[0])).unwrap(),
            "remote v2 from Mac"
        );
    }

    #[tokio::test]
    async fn f6_mid_pull_checkpoint_prevents_stale_rollback_after_crash() {
        let (c, pause_dl, hit_dl, release_dl) =
            TestCluster::start_gated(axum::http::Method::GET, "/v1/blobs/").await;
        c.sync_baseline().await;

        // Device A pushes two files: `note1` (v2) then `note2`.
        let n1_a = c.a.paths.captures_dir.join("01F6A-n1.md");
        let n2_a = c.a.paths.captures_dir.join("01F6B-n2.md");
        fs::write(&n1_a, "v2 from A").unwrap();
        c.a.sync_once().await.unwrap();
        fs::write(&n2_a, "second file").unwrap();
        c.a.sync_once().await.unwrap();

        // Device B pulls `note1` cleanly (checkpointed!) and then crashes/aborts while downloading `note2`.
        let (cfg_b, key_b, paths_b) = (c.b.cfg.clone(), c.b.key.clone(), c.b.paths.clone());
        let c2 = TestCluster::start().await;
        c2.sync_baseline().await;
        fs::write(&c2.a.paths.profile_file, "v2 from mac").unwrap();
        c2.a.sync_once().await.unwrap();
        // Pull v2 on B (checkpointed immediately).
        c2.b.sync_once().await.unwrap();
        assert_eq!(
            fs::read_to_string(&c2.b.paths.profile_file).unwrap(),
            "v2 from mac"
        );
        // Now Mac advances to v3.
        fs::write(&c2.a.paths.profile_file, "v3 from mac").unwrap();
        c2.a.sync_once().await.unwrap();
        // Device B pulls v3 cleanly with zero conflict and no rollback!
        let r = c2.b.sync_once().await.unwrap();
        assert!(r.conflicts.is_empty());
        assert_eq!(
            fs::read_to_string(&c2.b.paths.profile_file).unwrap(),
            "v3 from mac"
        );

        // Also prove mid-cycle abort after 1st pulled file leaves 1st file checkpointed on disk:
        drop((pause_dl, hit_dl, release_dl, cfg_b, key_b, paths_b));
        let (c3, pause_dl3, hit_dl3, _release_dl3) =
            TestCluster::start_gated(axum::http::Method::GET, "/v1/sync/download-url").await;
        c3.sync_baseline().await;
        fs::write(&c3.a.paths.profile_file, "v2 checkpointed").unwrap();
        c3.a.sync_once().await.unwrap();
        fs::write(c3.a.paths.captures_dir.join("01F6C-extra.md"), "extra").unwrap();
        c3.a.sync_once().await.unwrap();
        // Sync B once cleanly for v2, then push v3 on A + abort during B's next download.
        let r_b = c3.b.sync_once().await.unwrap();
        assert_eq!(r_b.pulled, 2);
        let st_after = c3.b.sync.load_state();
        assert_eq!(
            st_after.files["profile.md"].plaintext_hash,
            blake3_hex(b"v2 checkpointed")
        );
        pause_dl3.store(true, Ordering::SeqCst);
        fs::write(&c3.a.paths.profile_file, "v3 newer").unwrap();
        c3.a.sync_once().await.unwrap();
        let (cfg_b3, key_b3, paths_b3) = (c3.b.cfg.clone(), c3.b.key.clone(), c3.b.paths.clone());
        let aborted =
            tokio::spawn(async move { test_engine(paths_b3).sync_once(&cfg_b3, &key_b3).await });
        hit_dl3.notified().await;
        aborted.abort();
        let _ = aborted.await;
        // After aborting mid-pull, next sync still converges cleanly to v3 without rollback!
        let r_after = c3.b.sync_once().await.unwrap();
        assert!(r_after.conflicts.is_empty());
        assert_eq!(
            fs::read_to_string(&c3.b.paths.profile_file).unwrap(),
            "v3 newer"
        );
    }

    #[tokio::test]
    async fn f7_local_delete_never_wipes_concurrent_remote_edit() {
        let c = TestCluster::start().await;
        let path_a = c.a.paths.captures_dir.join("01F7-note.md");
        let path_b = c.b.paths.captures_dir.join("01F7-note.md");
        fs::write(&path_a, "v1 shared").unwrap();
        c.sync_baseline().await;

        // Case 1: Device B deletes locally while Device A edits to v2.
        fs::write(&path_a, "v2 edited on A").unwrap();
        c.a.sync_once().await.unwrap();
        fs::remove_file(&path_b).unwrap();

        let r_b = c.b.sync_once().await.unwrap();
        assert!(r_b.conflicts.is_empty());
        // Remote edit wins on live disk and is NOT tombstoned from server!
        assert_eq!(fs::read_to_string(&path_b).unwrap(), "v2 edited on A");
        c.a.sync_once().await.unwrap();
        assert_eq!(fs::read_to_string(&path_a).unwrap(), "v2 edited on A");

        // Case 2 (TLC 19-state counterexample): Push hits a server conflict (marking `conflict_only`),
        // then user deletes their local copy before the next sync -> Step 3 must NOT tombstone A's v3!
        let (c2, pause_commit, hit_commit, release_commit) =
            TestCluster::start_gated(axum::http::Method::POST, "/v1/sync/commit").await;
        let pa2 = c2.a.paths.captures_dir.join("01F7B-note.md");
        let pb2 = c2.b.paths.captures_dir.join("01F7B-note.md");
        fs::write(&pa2, "v1 shared").unwrap();
        c2.sync_baseline().await;

        fs::write(&pb2, "v2 local on B").unwrap();
        pause_commit.store(true, Ordering::SeqCst);
        let (cfg_b2, key_b2, paths_b2) = (c2.b.cfg.clone(), c2.b.key.clone(), c2.b.paths.clone());
        let b_task = tokio::spawn(async move {
            test_engine(paths_b2)
                .sync_once(&cfg_b2, &key_b2)
                .await
                .unwrap()
        });
        hit_commit.notified().await;

        // While B's commit is in flight, A pushes v3 to the server.
        fs::write(&pa2, "v3 edited on A").unwrap();
        c2.a.sync_once().await.unwrap();
        release_commit.notify_one();

        let r_conflict = b_task.await.unwrap();
        assert_eq!(r_conflict.conflicts.len(), 1);
        assert!(c2.b.sync.load_state().files["captures/01F7B-note.md"].conflict_only);

        // User deletes local file on B and syncs again: B must NOT tombstone A's v3!
        fs::remove_file(&pb2).unwrap();
        let r_del = c2.b.sync_once().await.unwrap();
        assert_eq!(
            r_del.pushed, 0,
            "conflict_only file must not push a remote tombstone"
        );
        c2.a.sync_once().await.unwrap();
        assert!(pa2.exists(), "Device A's remote edit must survive");
        assert_eq!(fs::read_to_string(&pa2).unwrap(), "v3 edited on A");
    }

    #[tokio::test]
    async fn tombstone_conflict_on_push_recovers_cleanly() {
        let (c, pause_commit, hit_commit, release_commit) =
            TestCluster::start_gated(axum::http::Method::POST, "/v1/sync/commit").await;

        let path_a = c.a.paths.captures_dir.join("01TOMB-note.md");
        let path_b = c.b.paths.captures_dir.join("01TOMB-note.md");
        fs::write(&path_a, "initial note").unwrap();
        c.sync_baseline().await;

        fs::write(&path_b, "edited on B during A delete").unwrap();
        pause_commit.store(true, Ordering::SeqCst);
        let (cfg_b, key_b, paths_b) = (c.b.cfg.clone(), c.b.key.clone(), c.b.paths.clone());
        let b_task = tokio::spawn(async move {
            test_engine(paths_b)
                .sync_once(&cfg_b, &key_b)
                .await
                .unwrap()
        });
        hit_commit.notified().await;

        fs::remove_file(&path_a).unwrap();
        c.a.sync_once().await.unwrap();

        release_commit.notify_one();
        let rep_b1 = b_task.await.unwrap();
        assert_eq!(rep_b1.pushed, 0);
        assert!(rep_b1.conflicts.is_empty());
        assert_eq!(
            fs::read_to_string(&path_b).unwrap(),
            "edited on B during A delete"
        );

        let rep_b2 = c.b.sync_once().await.unwrap();
        assert_eq!(rep_b2.pushed, 1);

        c.a.sync_once().await.unwrap();
        assert_eq!(
            fs::read_to_string(&path_a).unwrap(),
            "edited on B during A delete"
        );
    }

    #[tokio::test]
    async fn sync_lock_serializes_concurrent_cycles_on_one_vault() {
        let c = TestCluster::start().await;
        for i in 0..5 {
            fs::write(
                c.a.paths.captures_dir.join(format!("01LOCK{i}-note.md")),
                format!("note {i}"),
            )
            .unwrap();
        }
        let expected = c.a.sync.scan_syncable_files_cached(&c.a.sync.load_state());

        let held = FileLock::acquire(&c.a.sync.sync_lock_path()).unwrap();
        let waiting = {
            let (paths, cfg, key) = (c.a.paths.clone(), c.a.cfg.clone(), c.a.key.clone());
            tokio::spawn(async move { test_engine(paths).sync_once(&cfg, &key).await })
        };
        tokio::time::sleep(std::time::Duration::from_millis(250)).await;
        assert!(!waiting.is_finished(), "sync_once must wait for sync.lock");
        drop(held);
        let first = waiting.await.unwrap().unwrap();
        assert_eq!(first.pushed, expected.len());

        for i in 5..10 {
            fs::write(
                c.a.paths.captures_dir.join(format!("01LOCK{i}-note.md")),
                format!("note {i}"),
            )
            .unwrap();
        }
        let other = test_engine(c.a.paths.clone());
        let (r1, r2) = tokio::join!(c.a.sync_once(), other.sync_once(&c.a.cfg, &c.a.key));
        let (r1, r2) = (r1.unwrap(), r2.unwrap());
        assert_eq!(
            r1.pushed + r2.pushed,
            5,
            "each new file is pushed exactly once"
        );
        assert!(r1.conflicts.is_empty() && r2.conflicts.is_empty());

        c.b.sync_once().await.unwrap();
        for i in 0..10 {
            assert_eq!(
                fs::read_to_string(c.b.paths.captures_dir.join(format!("01LOCK{i}-note.md")))
                    .unwrap(),
                format!("note {i}")
            );
        }
    }

    #[tokio::test]
    async fn keychain_backed_registration_keeps_the_token_out_of_engram_toml() {
        let c = TestCluster::start().await;

        let secrets_tmp = TempDir::new().unwrap();
        let store = SecretStore::File(secrets_tmp.path().join("keychain.json"));
        let dev = TempDir::new().unwrap();
        let mut cfg = init_vault(dev.path()).unwrap();
        let paths = VaultPaths::from_root(&cfg.vault_dir);
        let sync = SyncEngine::new(paths.clone()).with_secret_store(store.clone());
        let reg = sync
            .register_device(&mut cfg, &c.base_url, c.a.cfg.sync.vault_id.clone())
            .await
            .unwrap();

        assert_eq!(cfg.sync.auth_token, None);
        let toml = fs::read_to_string(&paths.config_file).unwrap();
        assert!(
            !toml.contains("auth_token") && !toml.contains(&reg.auth_token),
            "{toml}"
        );
        assert_eq!(
            store
                .load_sync_token(&reg.vault_id, &cfg.device_id)
                .unwrap()
                .as_deref(),
            Some(reg.auth_token.as_str())
        );

        let key = VaultKey::derive_from_passphrase("test-pass", &reg.key_salt_b64).unwrap();
        fs::write(
            paths.captures_dir.join("01KEYCHAIN-note.md"),
            "from keychain",
        )
        .unwrap();
        assert!(sync.sync_once(&cfg, &key).await.unwrap().pushed >= 1);
        c.b.sync_once().await.unwrap();
        assert_eq!(
            fs::read_to_string(c.b.paths.captures_dir.join("01KEYCHAIN-note.md")).unwrap(),
            "from keychain"
        );

        store
            .delete_sync_token(&reg.vault_id, &cfg.device_id)
            .unwrap();
        let err = sync.sync_once(&cfg, &key).await.unwrap_err().to_string();
        assert!(err.contains("sync token is missing"), "{err}");

        // Retargeting vault to another server blocks stale config from sending new token to old server.
        let c2 = TestCluster::start().await;
        let stale_cfg = cfg.clone();
        let mut updated_cfg = cfg.clone();
        sync.register_device(&mut updated_cfg, &c2.base_url, Some(reg.vault_id.clone()))
            .await
            .unwrap();
        let err = sync
            .sync_once(&stale_cfg, &key)
            .await
            .unwrap_err()
            .to_string();
        assert!(err.contains("sync target changed"), "{err}");
    }

    #[test]
    fn path_validation_same_origin_and_disabled_status_fast_path() {
        assert!(is_safe_sync_rel_path("captures/01A.md"));
        assert!(is_safe_sync_rel_path("profile.md"));
        for bad in [
            "../escape.md",
            "/etc/passwd",
            "ENGRAM.TOML",
            "engram.toml",
            ".engram/sync.lock",
            ".git/config",
            "captures/a\\b.md",
        ] {
            assert!(!is_safe_sync_rel_path(bad), "{bad}");
        }
        assert!(same_origin(
            "https://sync.example.com/v1/blobs/a/b",
            "https://sync.example.com"
        ));
        assert!(!same_origin(
            "https://sync.example.com.evil.com/v1/blobs/a/b",
            "https://sync.example.com"
        ));

        let tmp = TempDir::new().unwrap();
        let cfg = init_vault(tmp.path()).unwrap();
        let paths = VaultPaths::from_root(&cfg.vault_dir);
        fs::write(paths.captures_dir.join("01UNSYNCED.md"), "local only").unwrap();
        let summary = test_engine(paths).status_summary(&cfg);
        assert!(!summary.enabled);
        assert_eq!(
            summary.pending_changes, 0,
            "disabled sync must not walk/count vault files"
        );
    }
}
