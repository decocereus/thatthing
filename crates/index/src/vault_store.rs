//! Unified [`VaultStore`] façade: coordinates Markdown vault files, cross-process `flock` locks,
//! `engram.toml` config updates, and the pooled SQLite index ([`BrainPool`]) through one type so
//! every caller (daemon HTTP API, MCP server, CLI, file watcher, and sync sink) preserves all
//! capture-lifecycle invariants by construction.

use crate::decisions::DecisionEngine;
use crate::pipeline::{
    CaptureOutcome, SpaceError, analyze_capture_on, apply_auto_links, apply_capture_patch,
    capture_with_enrichment_on, capture_without_enrichment_on, create_space, delete_capture_locked,
    delete_space, enrich_capture_on, link_capture, read_capture_indexed, unlink_capture,
    update_capture, validate_capture_patch,
};
use crate::pool::BrainPool;
use crate::sqlite::BrainIndex;
use anyhow::Result;
use engram_core::{VaultPaths, capture_write_lock, load_capture_file, load_or_init_config};
use engram_protocol::{
    CaptureItem, CaptureLink, CapturePatchRequest, CaptureRequest, EngramConfig, LinkSource,
    LinkTargetKind, SpaceDef,
};
use std::collections::HashSet;
use std::fmt;
use std::path::Path;
use std::sync::Arc;

/// Outcome of a typed [`VaultStore::patch_capture`] call.
#[derive(Debug, Clone)]
pub struct PatchOutcome {
    pub item: CaptureItem,
    pub changed: bool,
    pub ocr_merged: bool,
}

/// Typed error for [`VaultStore::patch_capture`].
#[derive(Debug)]
pub enum PatchError {
    NotFound(String),
    Invalid(String),
    Other(anyhow::Error),
}

impl fmt::Display for PatchError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotFound(m) | Self::Invalid(m) => f.write_str(m),
            Self::Other(e) => write!(f, "{e:#}"),
        }
    }
}

impl std::error::Error for PatchError {}

impl From<anyhow::Error> for PatchError {
    fn from(e: anyhow::Error) -> Self {
        Self::Other(e)
    }
}

/// Summary of incremental index changes produced by [`VaultStore::sync_vault_changes`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SyncIndexDelta {
    pub upserted_ids: Vec<String>,
    pub removed_ids: Vec<String>,
    pub profile_changed: bool,
}

/// Single choke point for vault file + lock + SQLite index operations.
#[derive(Clone)]
pub struct VaultStore {
    paths: VaultPaths,
    pool: Arc<BrainPool>,
}

impl VaultStore {
    /// Open (initializing config + SQLite schema if needed) a [`VaultStore`] for `vault_root`.
    pub fn open(vault_root: impl AsRef<Path>) -> Result<Self> {
        let (paths, _cfg) = load_or_init_config(vault_root.as_ref())?;
        let pool = Arc::new(BrainPool::open(&paths.index_db)?);
        Ok(Self { paths, pool })
    }

    pub fn paths(&self) -> &VaultPaths {
        &self.paths
    }

    pub fn pool(&self) -> &Arc<BrainPool> {
        &self.pool
    }

    /// Load the latest `engram.toml` (initializing defaults if missing).
    pub fn load_config(&self) -> Result<EngramConfig> {
        Ok(load_or_init_config(&self.paths.root)?.1)
    }

    /// Execute a read-only SQLite query on a pooled WAL reader connection.
    pub fn read<T>(&self, f: impl FnOnce(&BrainIndex) -> Result<T>) -> Result<T> {
        self.pool.with_read(f)
    }

    /// Execute a write SQLite operation on the serialized writer connection.
    pub fn write<T>(&self, f: impl FnOnce(&BrainIndex) -> Result<T>) -> Result<T> {
        self.pool.with_write(f)
    }

    /// Resolve an exact capture ID or unique prefix via a pooled reader.
    pub fn resolve_id(&self, id_or_prefix: &str) -> Result<Option<String>> {
        self.read(|idx| idx.resolve_id(id_or_prefix))
    }

    /// O(1) capture read using the indexed `rel_path`, falling back to disk prefix lookup.
    pub fn read_capture(&self, id_or_prefix: &str) -> Result<Option<CaptureItem>> {
        self.read(|idx| {
            let target = idx.resolve_id(id_or_prefix)?;
            match target {
                Some(full) => read_capture_indexed(&self.paths, idx, &full),
                None => read_capture_indexed(&self.paths, idx, id_or_prefix),
            }
        })
    }

    /// Save a capture with synchronous link enrichment (when applicable).
    pub async fn capture_with_enrichment(
        &self,
        cfg: &EngramConfig,
        req: CaptureRequest,
    ) -> Result<CaptureOutcome> {
        capture_with_enrichment_on(&self.paths, &self.pool, cfg, req).await
    }

    /// Save a capture immediately without network enrichment.
    pub fn capture_without_enrichment(
        &self,
        cfg: &EngramConfig,
        req: CaptureRequest,
    ) -> Result<CaptureOutcome> {
        self.write(|idx| capture_without_enrichment_on(&self.paths, idx, cfg, req))
    }

    /// Enrich an existing capture in place (network outside locks; merge under cross-process lock).
    pub async fn enrich_capture(
        &self,
        cfg: &EngramConfig,
        id: &str,
    ) -> Result<Option<CaptureItem>> {
        enrich_capture_on(&self.paths, &self.pool, cfg, id).await
    }

    /// Run Decisions analysis on an existing capture and merge under cross-process lock.
    pub async fn analyze_capture(
        &self,
        cfg: &EngramConfig,
        engine: &dyn DecisionEngine,
        semantic: Option<(&str, f32)>,
        capture_id: &str,
    ) -> Result<Option<(CaptureItem, bool)>> {
        analyze_capture_on(&self.paths, &self.pool, cfg, engine, semantic, capture_id).await
    }

    /// Validate and apply a typed [`CapturePatchRequest`] under the capture's cross-process write lock.
    pub fn patch_capture(
        &self,
        id_or_prefix: &str,
        req: &CapturePatchRequest,
        link_source: LinkSource,
    ) -> std::result::Result<PatchOutcome, PatchError> {
        self.write(|idx| {
            let Some(resolved_id) = idx.resolve_id(id_or_prefix)? else {
                return Ok(Err(PatchError::NotFound(format!(
                    "capture not found: {id_or_prefix}"
                ))));
            };
            let validated = match validate_capture_patch(idx, &resolved_id, req, link_source) {
                Ok(v) => v,
                Err(msg) => return Ok(Err(PatchError::Invalid(msg))),
            };
            let mut changed = false;
            let mut ocr_merged = false;
            let Some(item) = update_capture(&self.paths, idx, &resolved_id, |item| {
                let (c, o) = apply_capture_patch(item, &validated, link_source);
                changed = c;
                ocr_merged = o;
                Ok(c)
            })?
            else {
                return Ok(Err(PatchError::NotFound(format!(
                    "capture not found: {id_or_prefix}"
                ))));
            };
            Ok(Ok(PatchOutcome {
                item,
                changed,
                ocr_merged,
            }))
        })?
    }

    /// Locked read-modify-write for one capture, updating SQLite atomically afterward.
    pub fn update_capture<F>(&self, id: &str, mutate: F) -> Result<Option<CaptureItem>>
    where
        F: FnOnce(&mut CaptureItem) -> Result<bool>,
    {
        self.write(|idx| update_capture(&self.paths, idx, id, mutate))
    }

    /// Permanently delete a capture (Markdown + attachment + SQLite row) under its cross-process lock.
    pub fn delete_capture(&self, id: &str) -> Result<Option<CaptureItem>> {
        self.write(|idx| delete_capture_locked(&self.paths, idx, id))
    }

    /// Create a new space in `engram.toml` under `config.lock`.
    pub fn create_space(
        &self,
        name: &str,
        slug_override: Option<&str>,
        description: &str,
    ) -> std::result::Result<(SpaceDef, Vec<SpaceDef>), SpaceError> {
        create_space(&self.paths, name, slug_override, description)
    }

    /// Delete a space (persisting `engram.toml` first), reassign its captures to `inbox` with
    /// `group = None`, and update SQLite incrementally.
    pub fn delete_space(
        &self,
        slug: &str,
    ) -> std::result::Result<(Vec<String>, Vec<SpaceDef>), SpaceError> {
        let mut guard = self.pool.write().map_err(SpaceError::Other)?;
        // Deref guard as &BrainIndex.
        let idx: &BrainIndex = &guard;
        let res = delete_space(&self.paths, idx, slug);
        // Keep `guard` alive across the entire sweep so writers stay ordered.
        let _ = &mut guard;
        res
    }

    /// Add or upgrade an explicit link on `source_id`.
    pub fn link_capture(
        &self,
        source_id: &str,
        link: CaptureLink,
    ) -> Result<Option<(CaptureItem, bool)>> {
        self.write(|idx| link_capture(&self.paths, idx, source_id, link))
    }

    /// Remove an explicit link from whichever endpoint stores it.
    pub fn unlink_capture(
        &self,
        source_id: &str,
        target: &str,
        target_kind: Option<LinkTargetKind>,
    ) -> Result<Option<(CaptureItem, Vec<String>)>> {
        self.write(|idx| unlink_capture(&self.paths, idx, source_id, target, target_kind))
    }

    /// Merge embedding-based Tier 1 `auto` links onto `capture_id`.
    pub fn apply_auto_links(
        &self,
        capture_id: &str,
        model: &str,
        floor: f32,
    ) -> Result<Option<CaptureItem>> {
        self.write(|idx| apply_auto_links(&self.paths, idx, capture_id, model, floor))
    }

    /// Incrementally reconcile a batch of external vault path changes (from the file watcher or
    /// sync pulls) into SQLite.
    ///
    /// Always upserts existing paths BEFORE processing removed paths, preserving the
    /// `RenamePreservesTelemetry` invariant so renames never cascade-delete embeddings or activity.
    pub fn sync_vault_changes(
        &self,
        changed_rel_paths: &[String],
        removed_rel_paths: &[String],
    ) -> Result<SyncIndexDelta> {
        let mut delta = SyncIndexDelta::default();
        let mut upserted_set = HashSet::new();

        self.write(|idx| {
            // Phase 1: upsert all existing capture files first.
            for rel in changed_rel_paths {
                let norm = rel.replace('\\', "/");
                if norm == "profile.md" {
                    delta.profile_changed = true;
                    continue;
                }
                if !is_capture_rel_path(&norm) {
                    continue;
                }
                let full = self.paths.root.join(&norm);
                if !full.is_file() {
                    continue;
                }
                if let Ok(item) = load_capture_file(&self.paths, &full) {
                    let id = item.frontmatter.id.clone();
                    let _lock = capture_write_lock(&self.paths, &id)?;
                    // Re-read under lock so we never index stale pre-edit content.
                    if full.is_file()
                        && let Ok(fresh) = load_capture_file(&self.paths, &full)
                    {
                        idx.upsert_capture(&fresh)?;
                        if upserted_set.insert(fresh.frontmatter.id.clone()) {
                            delta.upserted_ids.push(fresh.frontmatter.id);
                        }
                    }
                }
            }

            // Phase 2: delete only IDs still mapped to removed paths (renames already moved rel_path).
            for rel in removed_rel_paths {
                let norm = rel.replace('\\', "/");
                if norm == "profile.md" {
                    delta.profile_changed = true;
                    continue;
                }
                if !is_capture_rel_path(&norm) {
                    continue;
                }
                let full = self.paths.root.join(&norm);
                if full.is_file() {
                    continue;
                }
                for id in idx.ids_for_rel_path(&norm)? {
                    if upserted_set.contains(&id) {
                        continue;
                    }
                    let _lock = capture_write_lock(&self.paths, &id)?;
                    // Re-check under lock in case another writer recreated or renamed the capture.
                    if idx.rel_path_for_id(&id)?.as_deref() == Some(norm.as_str()) && !full.exists()
                    {
                        idx.delete_capture(&id)?;
                        delta.removed_ids.push(id);
                    }
                }
            }
            Ok(())
        })?;

        Ok(delta)
    }
}

fn is_capture_rel_path(rel: &str) -> bool {
    if !rel.starts_with("captures/") || !rel.ends_with(".md") {
        return false;
    }
    let name = Path::new(rel)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("");
    !name.starts_with('.') && !name.contains(".conflict-") && !name.contains(".tmp")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sqlite::CaptureFilter;
    use chrono::{Duration, Utc};
    use engram_core::{init_vault, save_capture_item, write_capture};
    use engram_protocol::CaptureRequest;
    use tempfile::TempDir;

    #[test]
    fn pool_handles_concurrent_readers_and_cursor_pagination() {
        let tmp = TempDir::new().unwrap();
        let cfg = init_vault(tmp.path()).unwrap();
        let store = VaultStore::open(&cfg.vault_dir).unwrap();
        let paths = store.paths();

        // Create 5 captures with deterministic timestamps, 2 pinned.
        let base = Utc::now() - Duration::hours(10);
        let mut ids = Vec::new();
        for i in 0..5 {
            let mut item = write_capture(
                paths,
                &CaptureRequest {
                    content: format!("Item {i}"),
                    intent: format!("intent {i}"),
                    title: Some(format!("Title {i}")),
                    ..Default::default()
                },
                "inbox".into(),
                vec![],
                0.9,
            )
            .unwrap();
            item.frontmatter.captured_at = base + Duration::minutes(i as i64);
            item.frontmatter.pinned = i == 1 || i == 3;
            save_capture_item(paths, &item).unwrap();
            store.write(|idx| idx.upsert_capture(&item)).unwrap();
            ids.push(item.frontmatter.id);
        }

        // Keyset pagination newest-first: 2 + 2 + 1 = all 5 without duplicates or drops.
        let mut seen = Vec::new();
        let mut cur: Option<String> = None;
        let filter = CaptureFilter {
            limit: 2,
            ..Default::default()
        };
        loop {
            let (page, next) = store
                .read(|idx| idx.list_filtered_page(&filter, cur.as_deref()))
                .unwrap();
            seen.extend(page.into_iter().map(|h| h.id));
            if next.is_none() {
                break;
            }
            cur = next;
        }
        let mut expected_newest = ids.clone();
        expected_newest.reverse();
        assert_eq!(seen, expected_newest);

        // Pinned-first pagination puts pinned items (3, 1) before (4, 2, 0).
        let mut seen_pinned = Vec::new();
        let mut cur: Option<String> = None;
        let pfilter = CaptureFilter {
            limit: 2,
            pinned_first: true,
            ..Default::default()
        };
        loop {
            let (page, next) = store
                .read(|idx| idx.list_filtered_page(&pfilter, cur.as_deref()))
                .unwrap();
            seen_pinned.extend(page.into_iter().map(|h| h.id));
            if next.is_none() {
                break;
            }
            cur = next;
        }
        assert_eq!(
            seen_pinned,
            vec![
                ids[3].clone(),
                ids[1].clone(),
                ids[4].clone(),
                ids[2].clone(),
                ids[0].clone()
            ]
        );

        // Invalid or mismatched cursor fails cleanly.
        assert!(
            store
                .read(|idx| idx.list_filtered_page(&filter, Some("not-base64!!!")))
                .is_err()
        );
        let (_, first_pinned_cur) = store
            .read(|idx| idx.list_filtered_page(&pfilter, None))
            .unwrap();
        assert!(
            store
                .read(|idx| idx.list_filtered_page(&filter, first_pinned_cur.as_deref()))
                .is_err()
        );

        // Activity cursor pagination across 3 accessed captures.
        for id in [&ids[0], &ids[1], &ids[2]] {
            store
                .write(|idx| idx.record_access(id, true, Some("claude-code")))
                .unwrap();
        }
        let (a1, acur) = store
            .read(|idx| idx.list_activity_page(None, None, 2, None))
            .unwrap();
        assert_eq!(a1.len(), 2);
        assert!(acur.is_some());
        let (a2, acur2) = store
            .read(|idx| idx.list_activity_page(None, None, 2, acur.as_deref()))
            .unwrap();
        assert_eq!(a2.len(), 1);
        assert!(acur2.is_none());

        // Concurrent readers on separate threads share the WAL pool cleanly.
        std::thread::scope(|s| {
            let handles: Vec<_> = (0..6)
                .map(|_| {
                    let st = store.clone();
                    s.spawn(move || st.read(|idx| idx.count()).unwrap())
                })
                .collect();
            for h in handles {
                assert_eq!(h.join().unwrap(), 5);
            }
        });
    }
}
