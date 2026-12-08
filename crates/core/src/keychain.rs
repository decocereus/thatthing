//! Where the sync bearer token (`sync.auth_token`) lives.
//!
//! On macOS the token goes into the login Keychain through `/usr/bin/security`, so it never sits
//! in plaintext in `engram.toml`. `ENGRAM_KEYCHAIN_BACKEND` picks another store:
//!
//! - `none` / `disabled`: no secret store. The token stays in `engram.toml` (mode `0600`).
//! - `file:<path>`: a `0600` JSON file, so tests run the whole store/load/delete path without
//!   touching the real Keychain.
//!
//! Every other platform uses the disabled store.

use anyhow::{Context, Result, anyhow, bail};
use engram_protocol::EngramConfig;
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use crate::config::{VaultPaths, save_config};

/// Environment variable that selects the secret store (see the module docs).
pub const KEYCHAIN_BACKEND_ENV: &str = "ENGRAM_KEYCHAIN_BACKEND";
/// Keychain service name for sync tokens.
pub const SYNC_TOKEN_SERVICE: &str = "ai.engram.sync";

const MAX_ACCOUNT_PART_BYTES: usize = 200;
/// Kept well under macOS `/usr/bin/security -i`'s 4096-byte `fgets` line buffer (after
/// adding the command template and account name).
const MAX_TOKEN_BYTES: usize = 3072;
const MAX_SECURITY_CMD_BYTES: usize = 4095;

/// A place to keep secrets outside `engram.toml`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SecretStore {
    /// No store: `store` returns `Ok(false)`, `load` returns `Ok(None)`.
    Disabled,
    /// A `0600` JSON object of `"<service>/<account>": "<secret>"` at this path.
    File(PathBuf),
    /// The macOS login Keychain, through `/usr/bin/security`.
    MacKeychain,
}

impl SecretStore {
    /// The store `ENGRAM_KEYCHAIN_BACKEND` names, else the platform default.
    pub fn from_env() -> Self {
        Self::parse(std::env::var(KEYCHAIN_BACKEND_ENV).ok().as_deref())
    }

    /// Parse an `ENGRAM_KEYCHAIN_BACKEND` value. Unset or empty means the platform default. An
    /// unrecognized value disables the store rather than guessing.
    pub fn parse(value: Option<&str>) -> Self {
        let Some(value) = value.map(str::trim).filter(|v| !v.is_empty()) else {
            return Self::platform_default();
        };
        if let Some(path) = value.strip_prefix("file:") {
            let path = path.trim();
            return if path.is_empty() { Self::Disabled } else { Self::File(PathBuf::from(path)) };
        }
        match value.to_ascii_lowercase().as_str() {
            "keychain" | "macos" | "default" => Self::platform_default(),
            _ => Self::Disabled,
        }
    }

    /// The macOS Keychain on macOS, else no store.
    pub fn platform_default() -> Self {
        if cfg!(target_os = "macos") { Self::MacKeychain } else { Self::Disabled }
    }

    pub fn is_enabled(&self) -> bool {
        !matches!(self, Self::Disabled)
    }

    /// Store the sync token for `(vault_id, device_id)`, replacing any earlier one. `Ok(false)`
    /// when this store is disabled, so the caller keeps the token in `engram.toml`.
    pub fn store_sync_token(&self, vault_id: &str, device_id: &str, token: &str) -> Result<bool> {
        if !self.is_enabled() {
            return Ok(false);
        }
        let account = sync_account(vault_id, device_id)?;
        check_token(token)?;
        match self {
            Self::Disabled => Ok(false),
            Self::File(path) => {
                let _lock = lock_file_store(path)?;
                let mut map = read_file_store(path)?;
                map.insert(file_key(&account), token.to_string());
                write_file_store(path, &map)?;
                Ok(true)
            }
            Self::MacKeychain => mac::store(&account, token),
        }
    }

    /// The stored sync token for `(vault_id, device_id)`, if any.
    pub fn load_sync_token(&self, vault_id: &str, device_id: &str) -> Result<Option<String>> {
        if !self.is_enabled() {
            return Ok(None);
        }
        let account = sync_account(vault_id, device_id)?;
        match self {
            Self::Disabled => Ok(None),
            Self::File(path) => Ok(read_file_store(path)?.remove(&file_key(&account))),
            Self::MacKeychain => mac::load(&account),
        }
    }

    /// Whether a sync token is stored for `(vault_id, device_id)`. Never reads the secret itself.
    pub fn has_sync_token(&self, vault_id: &str, device_id: &str) -> Result<bool> {
        if !self.is_enabled() {
            return Ok(false);
        }
        let account = sync_account(vault_id, device_id)?;
        match self {
            Self::Disabled => Ok(false),
            Self::File(path) => Ok(read_file_store(path)?.contains_key(&file_key(&account))),
            Self::MacKeychain => mac::exists(&account),
        }
    }

    /// Remove the sync token for `(vault_id, device_id)`. Removing a missing token is not an error.
    pub fn delete_sync_token(&self, vault_id: &str, device_id: &str) -> Result<()> {
        if !self.is_enabled() {
            return Ok(());
        }
        let account = sync_account(vault_id, device_id)?;
        match self {
            Self::Disabled => Ok(()),
            Self::File(path) => {
                let _lock = lock_file_store(path)?;
                let mut map = read_file_store(path)?;
                if map.remove(&file_key(&account)).is_some() {
                    write_file_store(path, &map)?;
                }
                Ok(())
            }
            Self::MacKeychain => mac::delete(&account),
        }
    }

    /// The bearer token for `cfg`'s sync vault: this store first, then a legacy
    /// `sync.auth_token` still in `engram.toml`.
    pub fn resolve_sync_token(&self, cfg: &EngramConfig) -> Option<String> {
        let stored = cfg
            .sync
            .vault_id
            .as_deref()
            .and_then(|vault| self.load_sync_token(vault, &cfg.device_id).ok().flatten());
        stored.or_else(|| cfg.sync.auth_token.clone()).filter(|t| !t.trim().is_empty())
    }

    /// Move a plaintext `sync.auth_token` out of `engram.toml` into this store. Returns whether it
    /// moved. The token is removed from `engram.toml` only after the store has it, under the
    /// cross-process config lock after reloading the latest `engram.toml`.
    pub fn migrate_legacy_sync_token(&self, paths: &VaultPaths, cfg: &mut EngramConfig) -> Result<bool> {
        if cfg.sync.vault_id.is_none() || cfg.sync.auth_token.is_none() {
            return Ok(false);
        }
        let _file_lock = crate::lock_config(paths)?;
        let mut latest = crate::load_config(paths)?;
        let (Some(vault), Some(token)) = (latest.sync.vault_id.clone(), latest.sync.auth_token.clone()) else {
            *cfg = latest;
            return Ok(false);
        };
        if !self.store_sync_token(&vault, &latest.device_id, &token)? {
            return Ok(false);
        }
        latest.sync.auth_token = None;
        save_config(paths, &latest)?;
        *cfg = latest;
        Ok(true)
    }
}

/// [`SecretStore::store_sync_token`] on the store `ENGRAM_KEYCHAIN_BACKEND` selects.
pub fn store_sync_token(vault_id: &str, device_id: &str, token: &str) -> Result<bool> {
    SecretStore::from_env().store_sync_token(vault_id, device_id, token)
}

/// [`SecretStore::load_sync_token`] on the store `ENGRAM_KEYCHAIN_BACKEND` selects.
pub fn load_sync_token(vault_id: &str, device_id: &str) -> Result<Option<String>> {
    SecretStore::from_env().load_sync_token(vault_id, device_id)
}

/// [`SecretStore::delete_sync_token`] on the store `ENGRAM_KEYCHAIN_BACKEND` selects.
pub fn delete_sync_token(vault_id: &str, device_id: &str) -> Result<()> {
    SecretStore::from_env().delete_sync_token(vault_id, device_id)
}

/// [`SecretStore::resolve_sync_token`] on the store `ENGRAM_KEYCHAIN_BACKEND` selects.
pub fn resolve_sync_token(cfg: &EngramConfig) -> Option<String> {
    SecretStore::from_env().resolve_sync_token(cfg)
}

/// The Keychain account for a device in a vault: `<vault_id>:<device_id>`.
///
/// Both parts are passed to `security -i` inside double quotes, so control characters, quotes
/// and backslashes are rejected rather than escaped.
pub fn sync_account(vault_id: &str, device_id: &str) -> Result<String> {
    for (what, part) in [("vault id", vault_id), ("device id", device_id)] {
        let part = part.trim();
        if part.is_empty() {
            bail!("sync {what} is empty");
        }
        if part.len() > MAX_ACCOUNT_PART_BYTES {
            bail!("sync {what} is too long");
        }
        if part.chars().any(|c| c.is_control() || matches!(c, '"' | '\'' | '\\' | '`')) {
            bail!("sync {what} contains characters the Keychain account cannot hold");
        }
    }
    Ok(format!("{}:{}", vault_id.trim(), device_id.trim()))
}

/// Reject tokens that could break out of a quoted `security -i` argument or exceed macOS's
/// 4096-byte `security -i` line buffer. Errors never repeat the token.
fn check_token(token: &str) -> Result<()> {
    if token.is_empty() || token.len() > MAX_TOKEN_BYTES {
        bail!("sync token is empty or too long");
    }
    if token.chars().any(|c| c.is_whitespace() || c.is_control() || matches!(c, '"' | '\'' | '\\' | '`')) {
        bail!("sync token contains characters the Keychain cannot hold");
    }
    Ok(())
}

fn lock_file_store(path: &Path) -> Result<fs::File> {
    let parent = path.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent).with_context(|| format!("failed to create {}", parent.display()))?;
    let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("secrets");
    let lock_path = parent.join(format!(".{name}.lock"));
    let mut opts = fs::OpenOptions::new();
    opts.create(true).truncate(false).read(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let file = opts.open(&lock_path).with_context(|| format!("failed to open {}", lock_path.display()))?;
    file.lock().with_context(|| format!("failed to lock {}", lock_path.display()))?;
    Ok(file)
}

fn file_key(account: &str) -> String {
    format!("{SYNC_TOKEN_SERVICE}/{account}")
}

fn read_file_store(path: &Path) -> Result<BTreeMap<String, String>> {
    match fs::read_to_string(path) {
        Ok(text) if text.trim().is_empty() => Ok(BTreeMap::new()),
        Ok(text) => serde_json::from_str(&text).with_context(|| format!("secret file {} is not valid JSON", path.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(BTreeMap::new()),
        Err(e) => Err(e).with_context(|| format!("failed to read secret file {}", path.display())),
    }
}

/// Write the file store atomically with mode `0600`.
fn write_file_store(path: &Path, map: &BTreeMap<String, String>) -> Result<()> {
    let parent = path.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent).with_context(|| format!("failed to create {}", parent.display()))?;
    let bytes = serde_json::to_vec_pretty(map)?;
    let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("secrets");
    static TMP_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let seq = TMP_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let tmp = parent.join(format!(".{name}.tmp.{}.{seq}", std::process::id()));
    {
        use std::io::Write;
        let mut opts = fs::OpenOptions::new();
        opts.create_new(true).write(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let mut f = opts.open(&tmp).with_context(|| format!("failed to create {}", tmp.display()))?;
        if let Err(e) = f.write_all(&bytes).and_then(|_| f.sync_all()) {
            let _ = fs::remove_file(&tmp);
            return Err(e).with_context(|| format!("failed to write {}", path.display()));
        }
    }
    fs::rename(&tmp, path).map_err(|e| {
        let _ = fs::remove_file(&tmp);
        anyhow!("failed to replace {}: {e}", path.display())
    })
}

/// `/usr/bin/security` calls. The token only ever travels on stdin or stdout, never in argv.
mod mac {
    use super::{MAX_SECURITY_CMD_BYTES, SYNC_TOKEN_SERVICE};
    use anyhow::{Context, Result, anyhow, bail};
    use std::io::{Read, Write};
    use std::process::{Child, Command, Stdio};
    use std::time::{Duration, Instant};

    const SECURITY: &str = "/usr/bin/security";
    const TIMEOUT: Duration = Duration::from_secs(5);
    /// `errSecItemNotFound`, as `security`'s exit status.
    const NOT_FOUND: i32 = 44;

    struct Ran {
        code: Option<i32>,
        stdout: Vec<u8>,
        had_stderr: bool,
    }

    /// Reaps `child` on early error so a failed `write_all` never leaks a zombie.
    struct ChildGuard(Option<Child>);

    impl ChildGuard {
        fn get_mut(&mut self) -> &mut Child {
            self.0.as_mut().expect("child still present")
        }
        fn disarm(&mut self) {
            self.0 = None;
        }
    }

    impl Drop for ChildGuard {
        fn drop(&mut self) {
            if let Some(mut c) = self.0.take() {
                let _ = c.kill();
                let _ = c.wait();
            }
        }
    }

    /// Run `security` with `args`, feeding `stdin` if given, killed after 5s. Neither stdout nor
    /// stderr is ever put in an error message.
    fn run(args: &[&str], stdin: Option<&str>) -> Result<Ran> {
        if !cfg!(target_os = "macos") {
            bail!("the macOS Keychain is not available on this platform");
        }
        let child = Command::new(SECURITY)
            .args(args)
            .stdin(if stdin.is_some() { Stdio::piped() } else { Stdio::null() })
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .context("could not run /usr/bin/security")?;
        let mut guard = ChildGuard(Some(child));
        if let Some(input) = stdin {
            let mut pipe = guard.get_mut().stdin.take().context("security has no stdin")?;
            pipe.write_all(input.as_bytes()).context("could not talk to /usr/bin/security")?;
        }
        let stdout = guard.get_mut().stdout.take().context("security has no stdout")?;
        let stderr = guard.get_mut().stderr.take().context("security has no stderr")?;
        let out_reader = std::thread::spawn(move || {
            let mut buf = Vec::new();
            let _ = stdout.take(16 * 1024).read_to_end(&mut buf);
            buf
        });
        let err_reader = std::thread::spawn(move || {
            let mut buf = Vec::new();
            let _ = stderr.take(4 * 1024).read_to_end(&mut buf);
            buf.iter().any(|b| !b.is_ascii_whitespace())
        });
        let started = Instant::now();
        let status = loop {
            if let Some(status) = guard.get_mut().try_wait().context("could not wait for /usr/bin/security")? {
                guard.disarm();
                break status;
            }
            if started.elapsed() >= TIMEOUT {
                drop(guard);
                let _ = out_reader.join();
                let _ = err_reader.join();
                return Err(anyhow!("the Keychain did not answer within {}s", TIMEOUT.as_secs()));
            }
            std::thread::sleep(Duration::from_millis(10));
        };
        let stdout = out_reader.join().unwrap_or_default();
        let had_stderr = err_reader.join().unwrap_or(false);
        Ok(Ran { code: status.code(), stdout, had_stderr })
    }

    pub(super) fn store(account: &str, token: &str) -> Result<bool> {
        // `-U` replaces an existing item. The command goes over stdin so the token stays out of `ps`.
        let command = format!(
            "add-generic-password -U -l \"Engram sync\" -s \"{SYNC_TOKEN_SERVICE}\" -a \"{account}\" -w \"{token}\"\n"
        );
        if command.len() > MAX_SECURITY_CMD_BYTES {
            bail!("Keychain command exceeds macOS security line buffer");
        }
        let ran = run(&["-i"], Some(&command))?;
        // `/usr/bin/security -i` can exit 0 even when a piped subcommand fails (reporting on stderr).
        if ran.code != Some(0) || ran.had_stderr {
            bail!("the Keychain refused the sync token (security exit {:?})", ran.code);
        }
        if !exists(account)? {
            bail!("the Keychain did not keep the sync token");
        }
        Ok(true)
    }

    pub(super) fn load(account: &str) -> Result<Option<String>> {
        let ran = run(&["find-generic-password", "-s", SYNC_TOKEN_SERVICE, "-a", account, "-w"], None)?;
        match ran.code {
            Some(0) => {
                let token = String::from_utf8(ran.stdout).map_err(|_| anyhow!("the Keychain returned a non-UTF-8 sync token"))?;
                let token = token.trim_end_matches(['\n', '\r']).to_string();
                Ok((!token.is_empty()).then_some(token))
            }
            Some(NOT_FOUND) => Ok(None),
            code => bail!("could not read the sync token from the Keychain (security exit {code:?})"),
        }
    }

    pub(super) fn exists(account: &str) -> Result<bool> {
        let ran = run(&["find-generic-password", "-s", SYNC_TOKEN_SERVICE, "-a", account], None)?;
        match ran.code {
            Some(0) => Ok(true),
            Some(NOT_FOUND) => Ok(false),
            code => bail!("could not check the Keychain for a sync token (security exit {code:?})"),
        }
    }

    pub(super) fn delete(account: &str) -> Result<()> {
        let ran = run(&["delete-generic-password", "-s", SYNC_TOKEN_SERVICE, "-a", account], None)?;
        match ran.code {
            Some(0) | Some(NOT_FOUND) => Ok(()),
            code => bail!("could not delete the sync token from the Keychain (security exit {code:?})"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    fn file_store(tmp: &TempDir) -> SecretStore {
        SecretStore::File(tmp.path().join("keychain.json"))
    }

    #[test]
    fn backend_selection_from_env_values() {
        assert_eq!(SecretStore::parse(Some("none")), SecretStore::Disabled);
        assert_eq!(SecretStore::parse(Some(" Disabled ")), SecretStore::Disabled);
        assert_eq!(SecretStore::parse(Some("file:/tmp/x.json")), SecretStore::File("/tmp/x.json".into()));
        assert_eq!(SecretStore::parse(Some("file:")), SecretStore::Disabled);
        assert_eq!(SecretStore::parse(Some("bogus")), SecretStore::Disabled, "a typo never means the real Keychain");
        assert_eq!(SecretStore::parse(None), SecretStore::platform_default());
        assert_eq!(SecretStore::parse(Some("")), SecretStore::platform_default());
        #[cfg(target_os = "macos")]
        assert_eq!(SecretStore::platform_default(), SecretStore::MacKeychain);
        #[cfg(not(target_os = "macos"))]
        assert_eq!(SecretStore::platform_default(), SecretStore::Disabled);
    }

    #[test]
    fn disabled_store_keeps_nothing() {
        let store = SecretStore::Disabled;
        assert!(!store.store_sync_token("v", "d", "tok").unwrap());
        assert_eq!(store.load_sync_token("v", "d").unwrap(), None);
        assert!(!store.has_sync_token("v", "d").unwrap());
        store.delete_sync_token("v", "d").unwrap();
    }

    #[test]
    fn file_store_round_trips_with_private_permissions() {
        let tmp = TempDir::new().unwrap();
        let store = file_store(&tmp);
        assert_eq!(store.load_sync_token("vault-1", "dev-a").unwrap(), None);
        assert!(store.store_sync_token("vault-1", "dev-a", "eng_first").unwrap());
        assert!(store.store_sync_token("vault-1", "dev-b", "eng_other").unwrap());
        assert!(store.store_sync_token("vault-1", "dev-a", "eng_second").unwrap(), "replaces");
        assert_eq!(store.load_sync_token("vault-1", "dev-a").unwrap().as_deref(), Some("eng_second"));
        assert!(store.has_sync_token("vault-1", "dev-b").unwrap());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(tmp.path().join("keychain.json")).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        store.delete_sync_token("vault-1", "dev-a").unwrap();
        store.delete_sync_token("vault-1", "dev-a").unwrap();
        assert_eq!(store.load_sync_token("vault-1", "dev-a").unwrap(), None);
        assert_eq!(store.load_sync_token("vault-1", "dev-b").unwrap().as_deref(), Some("eng_other"));
    }

    #[test]
    fn accounts_and_tokens_that_could_escape_quoting_are_rejected() {
        assert_eq!(sync_account(" v1 ", "dev").unwrap(), "v1:dev");
        for (vault, device) in [("", "d"), ("v", " "), ("v\"x", "d"), ("v", "d\nadd-generic-password"), ("v\\", "d"), ("v'", "d")] {
            assert!(sync_account(vault, device).is_err(), "{vault:?} {device:?}");
        }
        assert!(sync_account(&"v".repeat(MAX_ACCOUNT_PART_BYTES + 1), "d").is_err());
        // Multi-byte UTF-8 token exceeding byte limit (even if char count is smaller) is rejected.
        let multibyte = "é".repeat(MAX_TOKEN_BYTES / 2 + 1);
        assert!(multibyte.chars().count() < MAX_TOKEN_BYTES);
        assert!(check_token(&multibyte).is_err());
        assert!(check_token(&"a".repeat(MAX_TOKEN_BYTES + 1)).is_err());

        let tmp = TempDir::new().unwrap();
        let store = file_store(&tmp);
        for bad in ["", "has space", "quote\"d", "new\nline", "back\\slash"] {
            let err = store.store_sync_token("v", "d", bad).unwrap_err().to_string();
            assert!(bad.is_empty() || !err.contains(bad), "errors never echo the token: {err}");
        }
        assert!(!tmp.path().join("keychain.json").exists());
    }

    fn sync_cfg(vault: Option<&str>, legacy: Option<&str>) -> EngramConfig {
        let tmp = TempDir::new().unwrap();
        let mut cfg = crate::init_vault(tmp.path(), vec![]).unwrap();
        cfg.device_id = "dev-a".into();
        cfg.sync.vault_id = vault.map(str::to_string);
        cfg.sync.auth_token = legacy.map(str::to_string);
        cfg
    }

    #[test]
    fn resolve_prefers_the_store_then_the_legacy_config_token() {
        let tmp = TempDir::new().unwrap();
        let store = file_store(&tmp);
        let cfg = sync_cfg(Some("v1"), Some("eng_legacy"));
        assert_eq!(store.resolve_sync_token(&cfg).as_deref(), Some("eng_legacy"));
        store.store_sync_token("v1", "dev-a", "eng_keychain").unwrap();
        assert_eq!(store.resolve_sync_token(&cfg).as_deref(), Some("eng_keychain"));
        assert_eq!(SecretStore::Disabled.resolve_sync_token(&cfg).as_deref(), Some("eng_legacy"));
        assert_eq!(store.resolve_sync_token(&sync_cfg(None, None)), None);
        // An unreadable store still falls back to the legacy token.
        fs::write(tmp.path().join("keychain.json"), "not json").unwrap();
        assert_eq!(store.resolve_sync_token(&cfg).as_deref(), Some("eng_legacy"));
    }

    #[test]
    fn legacy_token_migrates_out_of_engram_toml() {
        let vault = TempDir::new().unwrap();
        let mut cfg = crate::init_vault(vault.path(), vec![]).unwrap();
        let paths = VaultPaths::from_root(vault.path());
        cfg.sync.vault_id = Some("v1".into());
        cfg.sync.auth_token = Some("eng_plaintext".into());
        save_config(&paths, &cfg).unwrap();

        assert!(!SecretStore::Disabled.migrate_legacy_sync_token(&paths, &mut cfg).unwrap());
        assert!(fs::read_to_string(&paths.config_file).unwrap().contains("eng_plaintext"));

        let secrets = TempDir::new().unwrap();
        let store = file_store(&secrets);
        assert!(store.migrate_legacy_sync_token(&paths, &mut cfg).unwrap());
        assert_eq!(cfg.sync.auth_token, None);
        let toml = fs::read_to_string(&paths.config_file).unwrap();
        assert!(!toml.contains("eng_plaintext") && !toml.contains("auth_token"), "{toml}");
        assert_eq!(store.resolve_sync_token(&cfg).as_deref(), Some("eng_plaintext"));
        assert!(!store.migrate_legacy_sync_token(&paths, &mut cfg).unwrap(), "nothing left to move");
    }
}
