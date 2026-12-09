//! Managed SQLite connection pool (`BrainPool`): one persistent serialized writer connection
//! plus a bounded pool of read-only WAL connections (`query_only = ON`).
//!
//! Eliminates per-request `BrainIndex::open` overhead, keeps SQLite prepared-statement caches
//! warm across requests, serializes in-process writes cleanly (avoiding `SQLITE_BUSY` storms),
//! and lets concurrent HTTP/MCP readers run in parallel under WAL mode.

use crate::sqlite::BrainIndex;
use anyhow::Result;
use std::ops::Deref;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

const MAX_IDLE_READERS: usize = 4;

#[cfg(unix)]
fn file_identity(path: &Path) -> Option<(u64, u64)> {
    use std::os::unix::fs::MetadataExt;
    let m = std::fs::metadata(path).ok()?;
    Some((m.dev(), m.ino()))
}

#[cfg(not(unix))]
fn file_identity(path: &Path) -> Option<(u64, u64)> {
    let m = std::fs::metadata(path).ok()?;
    Some((m.len(), 0))
}

struct PooledReader {
    index: BrainIndex,
    #[cfg(unix)]
    identity: Option<(u64, u64)>,
}

struct WriterSlot {
    index: BrainIndex,
    #[cfg(unix)]
    identity: Option<(u64, u64)>,
}

/// Persistent SQLite pool for a single vault's `index.sqlite`.
pub struct BrainPool {
    db_path: PathBuf,
    writer: Mutex<WriterSlot>,
    readers: Mutex<Vec<PooledReader>>,
}

impl BrainPool {
    /// Open and initialize the vault's SQLite index once, returning a pooled writer + reader set.
    pub fn open(db_path: impl Into<PathBuf>) -> Result<Self> {
        let db_path = db_path.into();
        let writer_idx = BrainIndex::open(&db_path)?;
        #[cfg(unix)]
        let identity = file_identity(&db_path);
        Ok(Self {
            db_path,
            writer: Mutex::new(WriterSlot {
                index: writer_idx,
                #[cfg(unix)]
                identity,
            }),
            readers: Mutex::new(Vec::with_capacity(MAX_IDLE_READERS)),
        })
    }

    pub fn db_path(&self) -> &Path {
        &self.db_path
    }

    /// Acquire the serialized writer connection (reopening automatically if the DB file was replaced).
    pub fn write(&self) -> Result<BrainWriteGuard<'_>> {
        let mut guard = self.writer.lock().unwrap_or_else(|p| p.into_inner());
        #[cfg(unix)]
        {
            let cur = file_identity(&self.db_path);
            if cur != guard.identity {
                guard.index = BrainIndex::open(&self.db_path)?;
                guard.identity = file_identity(&self.db_path);
                // Drop stale reader handles pointing at the unlinked inode.
                self.readers
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .clear();
            }
        }
        Ok(BrainWriteGuard { guard })
    }

    /// Checkout a read-only WAL connection from the pool (or open a fresh one if all pooled readers
    /// are busy). Automatically returns to the pool when dropped.
    pub fn read(&self) -> Result<BrainReadGuard<'_>> {
        #[cfg(unix)]
        let cur_id = file_identity(&self.db_path);

        let reused = {
            let mut pool = self.readers.lock().unwrap_or_else(|p| p.into_inner());
            let mut picked = None;
            while let Some(r) = pool.pop() {
                #[cfg(unix)]
                if r.identity != cur_id {
                    continue;
                }
                picked = Some(r);
                break;
            }
            picked
        };

        let reader = match reused {
            Some(r) => r,
            None => {
                // Ensure the DB exists & schema is ready if a caller deleted the file externally.
                if !self.db_path.exists() {
                    let _ = self.write()?;
                }
                let index = BrainIndex::open_readonly(&self.db_path)?;
                PooledReader {
                    index,
                    #[cfg(unix)]
                    identity: file_identity(&self.db_path),
                }
            }
        };
        Ok(BrainReadGuard {
            pool: self,
            reader: Some(reader),
        })
    }

    /// Run a read-only query against a pooled WAL reader.
    pub fn with_read<T>(&self, f: impl FnOnce(&BrainIndex) -> Result<T>) -> Result<T> {
        let guard = self.read()?;
        f(&guard)
    }

    /// Run a write/mutation against the serialized writer connection.
    pub fn with_write<T>(&self, f: impl FnOnce(&BrainIndex) -> Result<T>) -> Result<T> {
        let guard = self.write()?;
        f(&guard)
    }
}

pub struct BrainWriteGuard<'a> {
    guard: std::sync::MutexGuard<'a, WriterSlot>,
}

impl Deref for BrainWriteGuard<'_> {
    type Target = BrainIndex;
    fn deref(&self) -> &Self::Target {
        &self.guard.index
    }
}

pub struct BrainReadGuard<'a> {
    pool: &'a BrainPool,
    reader: Option<PooledReader>,
}

impl Deref for BrainReadGuard<'_> {
    type Target = BrainIndex;
    fn deref(&self) -> &Self::Target {
        &self
            .reader
            .as_ref()
            .expect("reader present until drop")
            .index
    }
}

impl Drop for BrainReadGuard<'_> {
    fn drop(&mut self) {
        if let Some(reader) = self.reader.take() {
            let mut pool = self.pool.readers.lock().unwrap_or_else(|p| p.into_inner());
            if pool.len() < MAX_IDLE_READERS {
                pool.push(reader);
            }
        }
    }
}
