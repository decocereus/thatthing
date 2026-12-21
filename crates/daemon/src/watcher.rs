use crate::state::DaemonState;
use anyhow::Result;
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use thatthing_core::{VaultPaths, capture_write_lock, parse_capture_markdown, synced_focus_dir};
use thatthing_index::{BrainIndex, VaultStore};
use thatthing_protocol::DaemonEventKind;

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum PathChange {
    Ignored,
    ProfileChanged,
    Upserted(String),
    Removed(Vec<String>),
}

pub(crate) fn spawn_capture_watcher(paths: VaultPaths, state: DaemonState) -> Result<()> {
    use notify_debouncer_mini::{new_debouncer, notify::RecursiveMode};

    std::fs::create_dir_all(&paths.captures_dir)?;
    let (tx, rx) = std::sync::mpsc::channel();
    let mut debouncer = new_debouncer(std::time::Duration::from_millis(400), tx)?;
    let runtime = tokio::runtime::Handle::current();
    debouncer
        .watcher()
        .watch(&paths.captures_dir, RecursiveMode::Recursive)?;
    let _ = debouncer
        .watcher()
        .watch(&paths.root, RecursiveMode::NonRecursive);
    let focus_dir = synced_focus_dir(&paths);
    let mut watching_focus = focus_dir.exists()
        && debouncer
            .watcher()
            .watch(&focus_dir, RecursiveMode::Recursive)
            .is_ok();
    let canon_root = std::fs::canonicalize(&paths.root).ok();

    std::thread::Builder::new()
        .name("thatthing-capture-watcher".into())
        .spawn(move || {
            let mut debouncer = debouncer;
            let _runtime = runtime.enter();
            let bus = &state.events;
            for res in rx {
                match res {
                    Ok(events) => {
                        let raw_paths: Vec<PathBuf> =
                            events.into_iter().map(|ev| ev.path).collect();
                        let mut focus_config_touched = false;
                        let mut focus_events_touched = false;
                        for p in &raw_paths {
                            if let Some(rel) =
                                vault_rel_path(state.store.paths(), canon_root.as_deref(), p)
                                && (rel == "focus" || rel.starts_with("focus/"))
                            {
                                if !watching_focus && focus_dir.exists() {
                                    watching_focus = debouncer
                                        .watcher()
                                        .watch(&focus_dir, RecursiveMode::Recursive)
                                        .is_ok();
                                }
                                if rel == "focus/config.toml" {
                                    focus_config_touched = true;
                                } else {
                                    focus_events_touched = true;
                                }
                            }
                        }
                        if focus_events_touched || focus_config_touched {
                            let applied = state.focus.ingest_synced_events().unwrap_or(0);
                            if applied > 0 || focus_config_touched {
                                bus.emit(DaemonEventKind::FocusChanged, None);
                            }
                        }
                        let changes =
                            sync_capture_batch_on(&state.store, canon_root.as_deref(), raw_paths);
                        for change in changes {
                            match change {
                                PathChange::Ignored => {}
                                PathChange::ProfileChanged => {
                                    bus.emit(DaemonEventKind::ProfileChanged, None);
                                }
                                PathChange::Upserted(id) => {
                                    bus.emit(DaemonEventKind::CaptureUpdated, Some(id.clone()));
                                    state.queue_embedding(id);
                                }
                                PathChange::Removed(ids) if ids.is_empty() => {
                                    bus.emit(DaemonEventKind::CaptureDeleted, None);
                                }
                                PathChange::Removed(ids) => {
                                    for id in ids {
                                        bus.emit(DaemonEventKind::CaptureDeleted, Some(id));
                                    }
                                }
                            }
                        }
                    }
                    Err(e) => tracing::warn!("capture watcher error: {e:?}"),
                }
            }
        })?;
    Ok(())
}

fn vault_rel_path(paths: &VaultPaths, canon_root: Option<&Path>, abs: &Path) -> Option<String> {
    let rel = abs
        .strip_prefix(&paths.root)
        .ok()
        .or_else(|| canon_root.and_then(|r| abs.strip_prefix(r).ok()))?;
    Some(rel.to_string_lossy().replace('\\', "/"))
}

pub(crate) fn sync_capture_batch_on(
    store: &VaultStore,
    canon_root: Option<&Path>,
    raw_paths: impl IntoIterator<Item = PathBuf>,
) -> Vec<PathChange> {
    store
        .write(|idx| {
            Ok(sync_capture_batch(
                store.paths(),
                idx,
                canon_root,
                raw_paths,
            ))
        })
        .unwrap_or_default()
}

pub(crate) fn sync_capture_batch(
    paths: &VaultPaths,
    idx: &BrainIndex,
    canon_root: Option<&Path>,
    raw_paths: impl IntoIterator<Item = PathBuf>,
) -> Vec<PathChange> {
    let mut seen = BTreeSet::new();
    let mut existing = Vec::new();
    let mut missing = Vec::new();
    for p in raw_paths {
        if !seen.insert(p.clone()) {
            continue;
        }
        if p.exists() {
            existing.push(p);
        } else {
            missing.push(p);
        }
    }
    let mut out = Vec::new();
    for p in existing.into_iter().chain(missing) {
        match sync_capture_path_with_root(paths, idx, canon_root, &p) {
            Ok(PathChange::Ignored) => {}
            Ok(change) => out.push(change),
            Err(e) => tracing::debug!("watcher skipped {}: {e:#}", p.display()),
        }
    }
    out
}

#[cfg(test)]
pub(crate) fn sync_capture_path(
    paths: &VaultPaths,
    idx: &BrainIndex,
    abs: &Path,
) -> Result<PathChange> {
    let canon = std::fs::canonicalize(&paths.root).ok();
    sync_capture_path_with_root(paths, idx, canon.as_deref(), abs)
}

fn sync_capture_path_with_root(
    paths: &VaultPaths,
    idx: &BrainIndex,
    canon_root: Option<&Path>,
    abs: &Path,
) -> Result<PathChange> {
    if abs.extension().and_then(|e| e.to_str()) != Some("md") {
        return Ok(PathChange::Ignored);
    }
    let Some(rel) = vault_rel_path(paths, canon_root, abs) else {
        return Ok(PathChange::Ignored);
    };
    if rel == "profile.md" {
        return Ok(PathChange::ProfileChanged);
    }
    if !rel.starts_with("captures/") || thatthing_core::is_auxiliary_capture_file(&rel) {
        return Ok(PathChange::Ignored);
    }
    if !abs.exists() {
        let mut removed = Vec::new();
        for old_id in idx.ids_for_rel_path(&rel)? {
            let _write = capture_write_lock(paths, &old_id)?;
            if !abs.exists() && idx.rel_path_for_id(&old_id)?.as_deref() == Some(rel.as_str()) {
                idx.delete_capture(&old_id)?;
                removed.push(old_id);
            }
        }
        if removed.is_empty() && abs.exists() {
            return Ok(PathChange::Ignored);
        }
        return Ok(PathChange::Removed(removed));
    }
    let probe_raw = std::fs::read_to_string(abs)?;
    let probe_item = parse_capture_markdown(&probe_raw, rel.clone())?;
    let _write = capture_write_lock(paths, &probe_item.frontmatter.id)?;
    if !abs.exists() {
        idx.delete_capture(&probe_item.frontmatter.id)?;
        return Ok(PathChange::Removed(vec![probe_item.frontmatter.id]));
    }
    let raw = std::fs::read_to_string(abs)?;
    let item = parse_capture_markdown(&raw, rel.clone())?;
    for old in idx.ids_for_rel_path(&rel)? {
        if old != item.frontmatter.id {
            idx.delete_capture(&old)?;
        }
    }
    idx.upsert_capture(&item)?;
    Ok(PathChange::Upserted(item.frontmatter.id))
}
