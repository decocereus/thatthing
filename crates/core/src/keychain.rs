use anyhow::{Context, Result, bail};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use thatthing_protocol::ThatThingConfig;

use crate::config::expand_tilde;
use crate::fs_util::{FileLock, SymlinkPolicy, atomic_write};

pub const KEYCHAIN_BACKEND_ENV: &str = "THATTHING_KEYCHAIN_BACKEND";
pub const SYNC_TOKEN_SERVICE: &str = "app.thatthing.sync";

const MAX_ACCOUNT_PART_BYTES: usize = 200;
/// Kept well under macOS `/usr/bin/security -i`'s 4096-byte `fgets` line buffer (after
/// adding the command template and account name).
const MAX_TOKEN_BYTES: usize = 3072;
const MAX_SECURITY_CMD_BYTES: usize = 4095;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SecretStore {
    Disabled,
    File(PathBuf),
    MacKeychain,
}

impl SecretStore {
    pub fn from_env() -> Self {
        Self::parse(std::env::var(KEYCHAIN_BACKEND_ENV).ok().as_deref())
    }

    pub fn parse(value: Option<&str>) -> Self {
        let Some(value) = value.map(str::trim).filter(|v| !v.is_empty()) else {
            return Self::platform_default();
        };
        if let Some(path) = value.strip_prefix("file:") {
            let path = path.trim();
            return if path.is_empty() {
                Self::Disabled
            } else {
                Self::File(expand_tilde(path))
            };
        }
        match value.to_ascii_lowercase().as_str() {
            "keychain" | "macos" | "default" => Self::platform_default(),
            _ => Self::Disabled,
        }
    }

    pub fn platform_default() -> Self {
        if cfg!(target_os = "macos") {
            Self::MacKeychain
        } else {
            Self::Disabled
        }
    }

    pub fn is_enabled(&self) -> bool {
        !matches!(self, Self::Disabled)
    }

    pub fn store_sync_token(&self, vault_id: &str, device_id: &str, token: &str) -> Result<bool> {
        match self {
            Self::Disabled => Ok(false),
            Self::File(path) => {
                let account = sync_account(vault_id, device_id)?;
                check_token(token)?;
                let _lock = lock_file_store(path)?;
                let mut map = read_file_store(path)?;
                map.insert(file_key(SYNC_TOKEN_SERVICE, &account), token.to_string());
                write_file_store(path, &map)?;
                Ok(true)
            }
            Self::MacKeychain => {
                let account = sync_account(vault_id, device_id)?;
                check_token(token)?;
                mac::store(SYNC_TOKEN_SERVICE, &account, token)
            }
        }
    }

    pub fn load_sync_token(&self, vault_id: &str, device_id: &str) -> Result<Option<String>> {
        match self {
            Self::Disabled => Ok(None),
            Self::File(path) => {
                let account = sync_account(vault_id, device_id)?;
                Ok(read_file_store(path)?.remove(&file_key(SYNC_TOKEN_SERVICE, &account)))
            }
            Self::MacKeychain => mac::load(SYNC_TOKEN_SERVICE, &sync_account(vault_id, device_id)?),
        }
    }

    pub fn has_sync_token(&self, vault_id: &str, device_id: &str) -> Result<bool> {
        match self {
            Self::Disabled => Ok(false),
            Self::File(path) => {
                let account = sync_account(vault_id, device_id)?;
                Ok(read_file_store(path)?.contains_key(&file_key(SYNC_TOKEN_SERVICE, &account)))
            }
            Self::MacKeychain => {
                mac::exists(SYNC_TOKEN_SERVICE, &sync_account(vault_id, device_id)?)
            }
        }
    }

    pub fn delete_sync_token(&self, vault_id: &str, device_id: &str) -> Result<()> {
        match self {
            Self::Disabled => Ok(()),
            Self::File(path) => {
                let account = sync_account(vault_id, device_id)?;
                let _lock = lock_file_store(path)?;
                let mut map = read_file_store(path)?;
                if map
                    .remove(&file_key(SYNC_TOKEN_SERVICE, &account))
                    .is_some()
                {
                    write_file_store(path, &map)?;
                }
                Ok(())
            }
            Self::MacKeychain => {
                mac::delete(SYNC_TOKEN_SERVICE, &sync_account(vault_id, device_id)?)
            }
        }
    }

    /// Moves the sync token for `vault_id`/`device_id` from the item stored under
    /// `old_service` to [`SYNC_TOKEN_SERVICE`]. Returns whether a token moved. Reads the old
    /// item once and touches nothing when the store is disabled or holds no old token.
    pub fn move_sync_token(
        &self,
        old_service: &str,
        vault_id: &str,
        device_id: &str,
    ) -> Result<bool> {
        if old_service == SYNC_TOKEN_SERVICE {
            return Ok(false);
        }
        let account = sync_account(vault_id, device_id)?;
        match self {
            Self::Disabled => Ok(false),
            Self::File(path) => {
                let _lock = lock_file_store(path)?;
                let mut map = read_file_store(path)?;
                let Some(token) = map.remove(&file_key(old_service, &account)) else {
                    return Ok(false);
                };
                map.entry(file_key(SYNC_TOKEN_SERVICE, &account))
                    .or_insert(token);
                write_file_store(path, &map)?;
                Ok(true)
            }
            Self::MacKeychain => {
                let Some(token) = mac::load(old_service, &account)? else {
                    return Ok(false);
                };
                if !mac::exists(SYNC_TOKEN_SERVICE, &account)? {
                    check_token(&token)?;
                    mac::store(SYNC_TOKEN_SERVICE, &account, &token)?;
                }
                mac::delete(old_service, &account)?;
                Ok(true)
            }
        }
    }

    pub fn resolve_sync_token(&self, cfg: &ThatThingConfig) -> Option<String> {
        let stored = cfg
            .sync
            .vault_id
            .as_deref()
            .and_then(|vault| self.load_sync_token(vault, &cfg.device_id).ok().flatten());
        stored
            .or_else(|| cfg.sync.auth_token.clone())
            .filter(|t| !t.trim().is_empty())
    }
}

/// Both parts are passed to `security -i` inside double quotes, so control characters, quotes,
/// backslashes, and `:` (delimiter) are rejected rather than escaped.
pub fn sync_account(vault_id: &str, device_id: &str) -> Result<String> {
    for (what, part) in [("vault id", vault_id), ("device id", device_id)] {
        let part = part.trim();
        if part.is_empty() {
            bail!("sync {what} is empty");
        }
        if part.len() > MAX_ACCOUNT_PART_BYTES {
            bail!("sync {what} is too long");
        }
        if part
            .chars()
            .any(|c| c.is_control() || matches!(c, ':' | '"' | '\'' | '\\' | '`'))
        {
            bail!("sync {what} contains characters the Keychain account cannot hold");
        }
    }
    Ok(format!("{}:{}", vault_id.trim(), device_id.trim()))
}

fn check_token(token: &str) -> Result<()> {
    if token.is_empty() || token.len() > MAX_TOKEN_BYTES {
        bail!("sync token is empty or too long");
    }
    if token
        .chars()
        .any(|c| c.is_whitespace() || c.is_control() || matches!(c, '"' | '\'' | '\\' | '`'))
    {
        bail!("sync token contains characters the Keychain cannot hold");
    }
    Ok(())
}

fn lock_file_store(path: &Path) -> Result<FileLock> {
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("secrets");
    FileLock::acquire(&parent.join(format!(".{name}.lock")))
}

fn file_key(service: &str, account: &str) -> String {
    format!("{service}/{account}")
}

fn read_file_store(path: &Path) -> Result<BTreeMap<String, String>> {
    match fs::read_to_string(path) {
        Ok(text) if text.trim().is_empty() => Ok(BTreeMap::new()),
        Ok(text) => serde_json::from_str(&text)
            .with_context(|| format!("secret file {} is not valid JSON", path.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(BTreeMap::new()),
        Err(e) => Err(e).with_context(|| format!("failed to read secret file {}", path.display())),
    }
}

fn write_file_store(path: &Path, map: &BTreeMap<String, String>) -> Result<()> {
    let bytes = serde_json::to_vec_pretty(map)?;
    atomic_write(path, &bytes, Some(0o600), SymlinkPolicy::Reject)
}

mod mac {
    use super::MAX_SECURITY_CMD_BYTES;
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

    fn run(args: &[&str], stdin: Option<&str>) -> Result<Ran> {
        if !cfg!(target_os = "macos") {
            bail!("the macOS Keychain is not available on this platform");
        }
        let child = Command::new(SECURITY)
            .args(args)
            .stdin(if stdin.is_some() {
                Stdio::piped()
            } else {
                Stdio::null()
            })
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .context("could not run /usr/bin/security")?;
        let mut guard = ChildGuard(Some(child));
        if let Some(input) = stdin {
            let mut pipe = guard
                .get_mut()
                .stdin
                .take()
                .context("security has no stdin")?;
            pipe.write_all(input.as_bytes())
                .context("could not talk to /usr/bin/security")?;
        }
        let stdout = guard
            .get_mut()
            .stdout
            .take()
            .context("security has no stdout")?;
        let stderr = guard
            .get_mut()
            .stderr
            .take()
            .context("security has no stderr")?;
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
            if let Some(status) = guard
                .get_mut()
                .try_wait()
                .context("could not wait for /usr/bin/security")?
            {
                guard.disarm();
                break status;
            }
            if started.elapsed() >= TIMEOUT {
                drop(guard);
                let _ = out_reader.join();
                let _ = err_reader.join();
                return Err(anyhow!(
                    "the Keychain did not answer within {}s",
                    TIMEOUT.as_secs()
                ));
            }
            std::thread::sleep(Duration::from_millis(10));
        };
        let stdout = out_reader.join().unwrap_or_default();
        let had_stderr = err_reader.join().unwrap_or(false);
        Ok(Ran {
            code: status.code(),
            stdout,
            had_stderr,
        })
    }

    pub(super) fn store(service: &str, account: &str, token: &str) -> Result<bool> {
        // `-U` replaces an existing item. The command goes over stdin so the token stays out of `ps`.
        let command = format!(
            "add-generic-password -U -l \"That Thing sync\" -s \"{service}\" -a \"{account}\" -w \"{token}\"\n"
        );
        if command.len() > MAX_SECURITY_CMD_BYTES {
            bail!("Keychain command exceeds macOS security line buffer");
        }
        let ran = run(&["-i"], Some(&command))?;
        // `/usr/bin/security -i` can exit 0 even when a piped subcommand fails (reporting on stderr).
        if ran.code != Some(0) || ran.had_stderr {
            bail!(
                "the Keychain refused the sync token (security exit {:?})",
                ran.code
            );
        }
        if !exists(service, account)? {
            bail!("the Keychain did not keep the sync token");
        }
        Ok(true)
    }

    pub(super) fn load(service: &str, account: &str) -> Result<Option<String>> {
        let ran = run(
            &["find-generic-password", "-s", service, "-a", account, "-w"],
            None,
        )?;
        match ran.code {
            Some(0) => {
                let token = String::from_utf8(ran.stdout)
                    .map_err(|_| anyhow!("the Keychain returned a non-UTF-8 sync token"))?;
                let token = token.trim_end_matches(['\n', '\r']).to_string();
                Ok((!token.is_empty()).then_some(token))
            }
            Some(NOT_FOUND) => Ok(None),
            code => {
                bail!("could not read the sync token from the Keychain (security exit {code:?})")
            }
        }
    }

    pub(super) fn exists(service: &str, account: &str) -> Result<bool> {
        let ran = run(
            &["find-generic-password", "-s", service, "-a", account],
            None,
        )?;
        match ran.code {
            Some(0) => Ok(true),
            Some(NOT_FOUND) => Ok(false),
            code => bail!("could not check the Keychain for a sync token (security exit {code:?})"),
        }
    }

    pub(super) fn delete(service: &str, account: &str) -> Result<()> {
        let ran = run(
            &["delete-generic-password", "-s", service, "-a", account],
            None,
        )?;
        match ran.code {
            Some(0) | Some(NOT_FOUND) => Ok(()),
            code => {
                bail!("could not delete the sync token from the Keychain (security exit {code:?})")
            }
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
        assert_eq!(
            SecretStore::parse(Some(" Disabled ")),
            SecretStore::Disabled
        );
        assert_eq!(
            SecretStore::parse(Some("file:/tmp/x.json")),
            SecretStore::File("/tmp/x.json".into())
        );
        assert_eq!(SecretStore::parse(Some("file:")), SecretStore::Disabled);
        assert_eq!(
            SecretStore::parse(Some("bogus")),
            SecretStore::Disabled,
            "a typo never means the real Keychain"
        );
        assert_eq!(SecretStore::parse(None), SecretStore::platform_default());
        assert_eq!(
            SecretStore::parse(Some("")),
            SecretStore::platform_default()
        );
        #[cfg(target_os = "macos")]
        assert_eq!(SecretStore::platform_default(), SecretStore::MacKeychain);
        #[cfg(not(target_os = "macos"))]
        assert_eq!(SecretStore::platform_default(), SecretStore::Disabled);
    }

    #[test]
    fn accounts_and_tokens_that_could_escape_quoting_are_rejected() {
        assert_eq!(sync_account(" v1 ", "dev").unwrap(), "v1:dev");
        for (vault, device) in [
            ("", "d"),
            ("v", " "),
            ("v:1", "d"),
            ("v", "d:1"),
            ("v\"x", "d"),
            ("v", "d\nadd-generic-password"),
            ("v\\", "d"),
            ("v'", "d"),
        ] {
            assert!(sync_account(vault, device).is_err(), "{vault:?} {device:?}");
        }
        assert!(sync_account(&"v".repeat(MAX_ACCOUNT_PART_BYTES + 1), "d").is_err());
        let multibyte = "é".repeat(MAX_TOKEN_BYTES / 2 + 1);
        assert!(multibyte.chars().count() < MAX_TOKEN_BYTES);
        assert!(check_token(&multibyte).is_err());
        assert!(check_token(&"a".repeat(MAX_TOKEN_BYTES + 1)).is_err());

        let tmp = TempDir::new().unwrap();
        let store = file_store(&tmp);
        for bad in ["", "has space", "quote\"d", "new\nline", "back\\slash"] {
            let err = store
                .store_sync_token("v", "d", bad)
                .unwrap_err()
                .to_string();
            assert!(
                bad.is_empty() || !err.contains(bad),
                "errors never echo the token: {err}"
            );
        }
        assert!(!tmp.path().join("keychain.json").exists());
    }

    fn sync_cfg(vault: Option<&str>, config_token: Option<&str>) -> ThatThingConfig {
        ThatThingConfig {
            version: 1,
            vault_dir: "/tmp/unused".into(),
            device_id: "dev-a".into(),
            device_name: "test".into(),
            spaces: vec![],
            decisions: Default::default(),
            sync: thatthing_protocol::SyncConfig {
                vault_id: vault.map(str::to_string),
                auth_token: config_token.map(str::to_string),
                ..Default::default()
            },
            embeddings: Default::default(),
            mcp_http_token: None,
            agent_bridge: Default::default(),
            video_transcription: Default::default(),
        }
    }

    #[test]
    fn file_store_round_trips_and_disabled_is_noop() {
        let disabled = SecretStore::Disabled;
        assert!(!disabled.store_sync_token("v", "d", "tok").unwrap());
        assert_eq!(disabled.load_sync_token("v", "d").unwrap(), None);
        assert!(!disabled.has_sync_token("v", "d").unwrap());
        disabled.delete_sync_token("v", "d").unwrap();

        let tmp = TempDir::new().unwrap();
        let store = file_store(&tmp);
        assert_eq!(store.load_sync_token("vault-1", "dev-a").unwrap(), None);
        assert!(
            store
                .store_sync_token("vault-1", "dev-a", "eng_first")
                .unwrap()
        );
        assert!(
            store
                .store_sync_token("vault-1", "dev-b", "eng_other")
                .unwrap()
        );
        assert!(
            store
                .store_sync_token("vault-1", "dev-a", "eng_second")
                .unwrap(),
            "replaces"
        );
        assert_eq!(
            store
                .load_sync_token("vault-1", "dev-a")
                .unwrap()
                .as_deref(),
            Some("eng_second")
        );
        assert!(store.has_sync_token("vault-1", "dev-b").unwrap());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(tmp.path().join("keychain.json"))
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        store.delete_sync_token("vault-1", "dev-a").unwrap();
        store.delete_sync_token("vault-1", "dev-a").unwrap();
        assert_eq!(store.load_sync_token("vault-1", "dev-a").unwrap(), None);
        assert_eq!(
            store
                .load_sync_token("vault-1", "dev-b")
                .unwrap()
                .as_deref(),
            Some("eng_other")
        );
    }

    #[test]
    fn resolve_prefers_the_store_then_config_token() {
        let tmp = TempDir::new().unwrap();
        let store = file_store(&tmp);
        let cfg = sync_cfg(Some("v1"), Some("eng_config"));
        assert_eq!(
            store.resolve_sync_token(&cfg).as_deref(),
            Some("eng_config")
        );
        store
            .store_sync_token("v1", "dev-a", "eng_keychain")
            .unwrap();
        assert_eq!(
            store.resolve_sync_token(&cfg).as_deref(),
            Some("eng_keychain")
        );
        assert_eq!(
            SecretStore::Disabled.resolve_sync_token(&cfg).as_deref(),
            Some("eng_config")
        );
        assert_eq!(store.resolve_sync_token(&sync_cfg(None, None)), None);
        fs::write(tmp.path().join("keychain.json"), "not json").unwrap();
        assert_eq!(
            store.resolve_sync_token(&cfg).as_deref(),
            Some("eng_config")
        );
    }
}
