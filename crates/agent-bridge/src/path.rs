//! Where harness CLIs live. GUI apps and launchd daemons start with a bare `PATH`, so the
//! user's login shell is asked for theirs and common install dirs are added.

use crate::proc::run_bounded;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// Longest the login shell may take to print its `PATH`.
pub const LOGIN_SHELL_TIMEOUT: Duration = Duration::from_secs(2);

const PATH_START_SENTINEL: &str = "__ENGRAM_PATH_START__";
const PATH_END_SENTINEL: &str = "__ENGRAM_PATH_END__";

/// Dirs every spawned harness gets at the end of its `PATH`, so `#!/usr/bin/env` and basic
/// tools work even when the search dirs are narrowed (tests). They never hold harness CLIs.
const SYSTEM_DIRS: &[&str] = &["/usr/bin", "/bin", "/usr/sbin", "/sbin"];

/// Extract the colon-delimited `PATH` printed between our sentinels, ignoring login banners
/// or `.zlogout`/`.bash_logout` output before or after them.
fn extract_sentinel_path(stdout: &str) -> Option<String> {
    let (_, after_start) = stdout.rsplit_once(PATH_START_SENTINEL)?;
    let (between, _) = after_start.split_once(PATH_END_SENTINEL)?;
    let trimmed = between.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_string())
}

/// The login shell's `PATH`, or `None` when `$SHELL` is unset, not an absolute path to an
/// executable file, fails, or takes longer than `timeout`.
pub async fn login_shell_path(timeout: Duration) -> Option<String> {
    let shell = PathBuf::from(std::env::var_os("SHELL")?);
    if !shell.is_absolute() || !is_executable_file(&shell) {
        return None;
    }
    // `printenv PATH` emits the colon-separated env var across sh, bash, zsh and fish.
    let cmd = format!("printf {PATH_START_SENTINEL}; printenv PATH; printf {PATH_END_SENTINEL}");
    let current_path = std::env::var_os("PATH").unwrap_or_default();
    let out = run_bounded(&shell, &["-lc", &cmd], &current_path, timeout).await.ok()?;
    if !out.success {
        return None;
    }
    extract_sentinel_path(&out.stdout)
}

/// User tool dirs where harness CLIs are commonly installed.
pub fn well_known_dirs(home: Option<&Path>) -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if let Some(home) = home {
        dirs.push(home.join(".local/bin"));
        dirs.push(home.join(".bun/bin"));
        dirs.push(home.join(".opencode/bin"));
    }
    dirs.push(PathBuf::from("/opt/homebrew/bin"));
    dirs.push(PathBuf::from("/usr/local/bin"));
    if let Some(home) = home {
        dirs.push(home.join(".cargo/bin"));
    }
    dirs
}

/// Login-shell entries first, then [`well_known_dirs`], then the current `PATH`. Empty and
/// repeated entries are dropped; the first occurrence keeps its place.
pub fn merge_search_dirs(login_path: Option<&str>, current_path: Option<&str>, home: Option<&Path>) -> Vec<PathBuf> {
    let split = |p: Option<&str>| -> Vec<PathBuf> {
        p.map(|p| std::env::split_paths(p).collect()).unwrap_or_default()
    };
    let mut out: Vec<PathBuf> = Vec::new();
    for dir in split(login_path)
        .into_iter()
        .chain(well_known_dirs(home))
        .chain(split(current_path))
    {
        if dir.is_absolute() && !out.contains(&dir) {
            out.push(dir);
        }
    }
    out
}

/// Resolve the dirs harness CLIs are searched in, asking the login shell (bounded by
/// [`LOGIN_SHELL_TIMEOUT`]) and falling back to the current `PATH`.
pub async fn resolve_search_dirs() -> Vec<PathBuf> {
    let login = login_shell_path(LOGIN_SHELL_TIMEOUT).await;
    let current = std::env::var("PATH").ok();
    merge_search_dirs(login.as_deref(), current.as_deref(), dirs::home_dir().as_deref())
}

/// The first executable regular file called `name` in `dirs`.
pub fn find_binary_in_dirs(name: &str, dirs: &[PathBuf]) -> Option<PathBuf> {
    if name.is_empty() || name.contains('/') {
        return None;
    }
    dirs.iter().map(|d| d.join(name)).find(|p| is_executable_file(p))
}

/// `PATH` for a spawned harness: the search dirs plus the system dirs.
pub fn child_path_env(dirs: &[PathBuf]) -> OsString {
    let mut all: Vec<PathBuf> = dirs.to_vec();
    for sys in SYSTEM_DIRS {
        let sys = PathBuf::from(sys);
        if !all.contains(&sys) {
            all.push(sys);
        }
    }
    std::env::join_paths(all.iter().filter(|d| !d.as_os_str().to_string_lossy().contains(':')))
        .unwrap_or_default()
}

#[cfg(unix)]
pub fn is_executable_file(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(path).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
}

#[cfg(not(unix))]
pub fn is_executable_file(path: &Path) -> bool {
    path.is_file()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn write_file(path: &Path, mode: u32) {
        std::fs::write(path, "#!/bin/sh\n").unwrap();
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
    }

    #[test]
    fn merge_orders_login_then_well_known_then_current_without_duplicates() {
        let home = Path::new("/home/u");
        let dirs = merge_search_dirs(
            Some("/login/bin:/opt/homebrew/bin::/login/bin"),
            Some("/usr/bin:/home/u/.local/bin:/cur/bin"),
            Some(home),
        );
        let expected: Vec<PathBuf> = [
            "/login/bin",
            "/opt/homebrew/bin",
            "/home/u/.local/bin",
            "/home/u/.bun/bin",
            "/home/u/.opencode/bin",
            "/usr/local/bin",
            "/home/u/.cargo/bin",
            "/usr/bin",
            "/cur/bin",
        ]
        .iter()
        .map(PathBuf::from)
        .collect();
        assert_eq!(dirs, expected);
    }

    #[test]
    fn merge_without_login_shell_still_has_well_known_and_current() {
        let dirs = merge_search_dirs(None, Some(".:relative/bin:/cur/bin"), None);
        assert_eq!(dirs, vec![PathBuf::from("/opt/homebrew/bin"), "/usr/local/bin".into(), "/cur/bin".into()]);
    }

    #[test]
    fn sentinel_extracts_path_between_banners_and_logout_noise() {
        let raw = "Welcome banner\n__ENGRAM_PATH_START__/opt/homebrew/bin:/usr/bin\n__ENGRAM_PATH_END__logout msg\n";
        assert_eq!(extract_sentinel_path(raw).as_deref(), Some("/opt/homebrew/bin:/usr/bin"));
        assert_eq!(extract_sentinel_path("no sentinels here"), None);
    }

    #[test]
    fn find_binary_needs_an_executable_regular_file() {
        let a = tempfile::TempDir::new().unwrap();
        let b = tempfile::TempDir::new().unwrap();
        write_file(&a.path().join("tool"), 0o644);
        std::fs::create_dir(a.path().join("dir-tool")).unwrap();
        write_file(&b.path().join("tool"), 0o755);
        let dirs = vec![a.path().to_path_buf(), b.path().to_path_buf()];
        assert_eq!(find_binary_in_dirs("tool", &dirs), Some(b.path().join("tool")));
        assert_eq!(find_binary_in_dirs("dir-tool", &dirs), None);
        assert_eq!(find_binary_in_dirs("missing", &dirs), None);
        assert_eq!(find_binary_in_dirs("../tool", &dirs), None);

        write_file(&a.path().join("tool"), 0o700);
        assert_eq!(find_binary_in_dirs("tool", &dirs), Some(a.path().join("tool")));
    }

    #[test]
    fn child_path_appends_system_dirs_once() {
        let env = child_path_env(&[PathBuf::from("/x/bin"), PathBuf::from("/usr/bin")]);
        assert_eq!(env.to_string_lossy(), "/x/bin:/usr/bin:/bin:/usr/sbin:/sbin");
    }

    #[tokio::test]
    async fn resolve_falls_back_to_current_path() {
        // Whatever the host shell does, the current PATH is always included.
        let dirs = resolve_search_dirs().await;
        let current = std::env::var("PATH").unwrap_or_default();
        for d in std::env::split_paths(&current).filter(|d| !d.as_os_str().is_empty()) {
            assert!(dirs.contains(&d), "{} missing", d.display());
        }
    }
}
