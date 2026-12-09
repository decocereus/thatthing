//! Shared atomic file writes, cross-process OS file locks, and small string/URL helpers.

use anyhow::{Context, Result, bail};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use url::Url;

static TMP_SEQ: AtomicU64 = AtomicU64::new(0);

/// How [`atomic_write`] treats an existing symlink at `dest`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SymlinkPolicy {
    /// Refuse to write if `dest` exists and is not a regular file (e.g. `profile.md`).
    Reject,
    /// Write through to the canonical symlink target, keeping its permissions (e.g. harness configs).
    Follow,
    /// Atomically replace `dest` directly without resolving symlinks.
    Replace,
}

/// Exclusive cross-process OS advisory lock (`flock` / `LockFileEx`).
pub struct FileLock(fs::File);

impl FileLock {
    fn open_lock_file(path: &Path) -> Result<fs::File> {
        if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
            fs::create_dir_all(parent)
                .with_context(|| format!("failed to create {}", parent.display()))?;
        }
        let mut opts = fs::OpenOptions::new();
        opts.create(true).truncate(false).read(true).write(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        opts.open(path)
            .with_context(|| format!("failed to open {}", path.display()))
    }

    pub fn acquire(path: &Path) -> Result<Self> {
        let file = Self::open_lock_file(path)?;
        file.lock()
            .with_context(|| format!("failed to lock {}", path.display()))?;
        Ok(Self(file))
    }

    pub fn try_acquire(path: &Path) -> Result<Option<Self>> {
        let file = Self::open_lock_file(path)?;
        match file.try_lock() {
            Ok(()) => Ok(Some(Self(file))),
            Err(fs::TryLockError::WouldBlock) => Ok(None),
            Err(fs::TryLockError::Error(e)) => {
                Err(e).with_context(|| format!("failed to lock {}", path.display()))
            }
        }
    }
}

impl Drop for FileLock {
    fn drop(&mut self) {
        let _ = self.0.unlock();
    }
}

/// Atomically write `bytes` to `dest` via a sibling `.engram-tmp-*` file + `sync_all` + `rename`.
///
/// When `mode` is `Some(m)` on Unix, the temp file is created with mode `m` *before* writing any
/// bytes (so secrets are never briefly world-readable). When `mode` is `None` and `dest` exists,
/// its existing permissions are preserved at creation time.
pub fn atomic_write(
    dest: &Path,
    bytes: &[u8],
    mode: Option<u32>,
    policy: SymlinkPolicy,
) -> Result<()> {
    let target: PathBuf = match fs::symlink_metadata(dest) {
        Ok(meta) if meta.file_type().is_symlink() => match policy {
            SymlinkPolicy::Reject => bail!("refusing to overwrite symlink {}", dest.display()),
            SymlinkPolicy::Follow => fs::canonicalize(dest)
                .with_context(|| format!("failed to resolve {}", dest.display()))?,
            SymlinkPolicy::Replace => dest.to_path_buf(),
        },
        Ok(meta) if !meta.file_type().is_file() => {
            bail!("refusing to overwrite non-regular file {}", dest.display());
        }
        _ => dest.to_path_buf(),
    };

    let parent = target
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent).with_context(|| format!("failed to create {}", parent.display()))?;

    #[cfg(unix)]
    let effective_mode: Option<u32> = mode.or_else(|| {
        use std::os::unix::fs::PermissionsExt;
        fs::metadata(&target)
            .ok()
            .map(|m| m.permissions().mode() & 0o777)
    });
    #[cfg(not(unix))]
    let _ = mode;

    let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp = parent.join(format!(".engram-tmp-{}-{seq}.tmp", std::process::id()));

    let write_res = (|| -> Result<()> {
        let mut opts = fs::OpenOptions::new();
        opts.create_new(true).write(true);
        #[cfg(unix)]
        if let Some(m) = effective_mode {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(m);
        }
        let mut f = opts
            .open(&tmp)
            .with_context(|| format!("failed to create temp file {}", tmp.display()))?;
        f.write_all(bytes)?;
        f.sync_all()?;
        Ok(())
    })();
    if let Err(e) = write_res {
        let _ = fs::remove_file(&tmp);
        return Err(e).with_context(|| format!("failed to write {}", target.display()));
    }
    if let Err(e) = fs::rename(&tmp, &target) {
        let _ = fs::remove_file(&tmp);
        return Err(e).with_context(|| format!("failed to replace {}", target.display()));
    }
    Ok(())
}

/// Truncate `s` to at most `max` Unicode scalar values, appending `…` if truncated (single pass).
pub fn truncate_chars(s: &str, max: usize) -> String {
    let mut chars = s.chars();
    let mut out: String = chars.by_ref().take(max).collect();
    if chars.next().is_some() {
        out.push('…');
    }
    out
}

/// Collapse runs of Unicode whitespace to single ASCII spaces and trim ends.
pub fn collapse_whitespace(s: &str) -> String {
    let mut out = String::with_capacity(s.len().min(256));
    for word in s.split_whitespace() {
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(word);
    }
    out
}

/// Validate a configured `http://` or `https://` endpoint URL (rejects credentials/query/fragment).
pub fn validate_http_url(raw: &str) -> Result<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        bail!("URL cannot be empty");
    }
    let url = Url::parse(trimmed).map_err(|_| anyhow::anyhow!("URL is not valid"))?;
    if !matches!(url.scheme(), "http" | "https") {
        bail!("URL must start with http:// or https://");
    }
    if url.host_str().is_none() {
        bail!("URL must include a host");
    }
    if !url.username().is_empty() || url.password().is_some() {
        bail!("URL cannot carry embedded credentials");
    }
    if url.query().is_some() || url.fragment().is_some() {
        bail!("URL cannot carry a query string or fragment");
    }
    Ok(trimmed.trim_end_matches('/').to_string())
}
