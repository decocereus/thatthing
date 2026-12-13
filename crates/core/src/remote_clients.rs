//! One named token per remote MCP client. The client's name is also its permission profile.
use crate::config::VaultPaths;
use crate::fs_util::{FileLock, SymlinkPolicy, atomic_write};
use anyhow::{Context, Result, bail, ensure};
use chrono::{DateTime, TimeDelta, Utc};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use uuid::Uuid;

/// Name shown for remote clients that use the one token the tunnel has always had.
pub const SHARED_REMOTE_CLIENT: &str = "default";
/// Header the tunnel sets to the client's name, so the daemon can tell remote requests from local ones.
pub const REMOTE_CLIENT_HEADER: &str = "x-thatthing-remote";
const SEEN_EVERY: TimeDelta = TimeDelta::minutes(1);

#[derive(Debug, Clone, Serialize, Deserialize)]
struct StoredClient {
    /// Only the hash is kept, so reading this file doesn't give anyone access.
    token_hash: String,
    created_at: DateTime<Utc>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    rotated_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Seen {
    at: DateTime<Utc>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    app: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct RemoteClient {
    pub name: String,
    /// `None` for the shared token.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub created_at: Option<DateTime<Utc>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rotated_at: Option<DateTime<Utc>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_seen: Option<DateTime<Utc>>,
    /// The app name the client last reported about itself.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub app: Option<String>,
}

fn tokens_path(paths: &VaultPaths) -> PathBuf {
    paths.local_state_dir.join("remote-clients.json")
}

/// Kept apart from the tokens, so the daemon noting a visit can never bring back a token being revoked.
fn seen_path(paths: &VaultPaths) -> PathBuf {
    paths.local_state_dir.join("remote-clients-seen.json")
}

fn load<T: DeserializeOwned>(path: &Path) -> Result<BTreeMap<String, T>> {
    match std::fs::read(path) {
        Ok(raw) => {
            serde_json::from_slice(&raw).with_context(|| format!("{} is not valid", path.display()))
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(BTreeMap::new()),
        Err(e) => Err(e).with_context(|| format!("failed to read {}", path.display())),
    }
}

fn save<T: Serialize>(path: &Path, map: &BTreeMap<String, T>) -> Result<()> {
    let raw = serde_json::to_vec_pretty(map)?;
    atomic_write(path, &raw, Some(0o600), SymlinkPolicy::Reject)
}

fn edit<T, R>(
    path: PathBuf,
    change: impl FnOnce(&mut BTreeMap<String, T>) -> Result<R>,
) -> Result<R>
where
    T: Serialize + DeserializeOwned,
{
    let _lock = FileLock::acquire(&path.with_extension("lock"))?;
    let mut map = load(&path)?;
    let out = change(&mut map)?;
    save(&path, &map)?;
    Ok(out)
}

fn hash(token: &str) -> blake3::Hash {
    blake3::hash(token.as_bytes())
}

/// Two v4 UUIDs hold 244 random bits, so a plain hash of the token is enough.
fn new_token() -> String {
    format!(
        "eng_mcp_{}{}",
        Uuid::new_v4().simple(),
        Uuid::new_v4().simple()
    )
}

/// Returns the client's token. It can't be read again later, only replaced.
pub fn create_remote_client(paths: &VaultPaths, name: &str) -> Result<String> {
    ensure!(
        name != SHARED_REMOTE_CLIENT,
        "`{SHARED_REMOTE_CLIENT}` is the shared token; choose another name"
    );
    let token = new_token();
    edit(
        tokens_path(paths),
        |clients: &mut BTreeMap<_, StoredClient>| {
            ensure!(
                !clients.contains_key(name),
                "`{name}` already has a token; rotate it to get a new one"
            );
            clients.insert(
                name.to_string(),
                StoredClient {
                    token_hash: hash(&token).to_hex().to_string(),
                    created_at: Utc::now(),
                    rotated_at: None,
                },
            );
            Ok(())
        },
    )?;
    Ok(token)
}

pub fn rotate_remote_client(paths: &VaultPaths, name: &str) -> Result<String> {
    let token = new_token();
    edit(
        tokens_path(paths),
        |clients: &mut BTreeMap<_, StoredClient>| {
            let Some(client) = clients.get_mut(name) else {
                bail!("no remote client named `{name}`");
            };
            client.token_hash = hash(&token).to_hex().to_string();
            client.rotated_at = Some(Utc::now());
            Ok(())
        },
    )?;
    Ok(token)
}

pub fn revoke_remote_client(paths: &VaultPaths, name: &str) -> Result<()> {
    edit(
        tokens_path(paths),
        |clients: &mut BTreeMap<_, StoredClient>| {
            ensure!(
                clients.remove(name).is_some(),
                "no remote client named `{name}`"
            );
            Ok(())
        },
    )
}

pub fn remote_client_for_token(paths: &VaultPaths, token: &str) -> Result<Option<String>> {
    let given = hash(token);
    let clients: BTreeMap<String, StoredClient> = load(&tokens_path(paths))?;
    // Comparing `blake3::Hash` values takes the same time whether or not they match.
    Ok(clients
        .into_iter()
        .find(|(_, c)| blake3::Hash::from_hex(&c.token_hash).is_ok_and(|h| h == given))
        .map(|(name, _)| name))
}

pub fn record_remote_client(paths: &VaultPaths, name: &str, app: Option<&str>) -> Result<()> {
    let path = seen_path(paths);
    let now = Utc::now();
    let fresh = |seen: &BTreeMap<String, Seen>| {
        seen.get(name)
            .is_some_and(|s| now - s.at < SEEN_EVERY && (app.is_none() || s.app.as_deref() == app))
    };
    if load(&path).is_ok_and(|seen| fresh(&seen)) {
        return Ok(());
    }
    edit(path, |seen: &mut BTreeMap<String, Seen>| {
        let app = app
            .map(str::to_string)
            .or_else(|| seen.get(name).and_then(|s| s.app.clone()));
        seen.insert(name.to_string(), Seen { at: now, app });
        Ok(())
    })
}

/// Every named client, plus the shared token once something has used it.
pub fn list_remote_clients(paths: &VaultPaths) -> Result<Vec<RemoteClient>> {
    let clients: BTreeMap<String, StoredClient> = load(&tokens_path(paths))?;
    let mut seen: BTreeMap<String, Seen> = load(&seen_path(paths)).unwrap_or_default();
    let mut out = Vec::new();
    if let Some(shared) = seen.remove(SHARED_REMOTE_CLIENT) {
        out.push(RemoteClient {
            name: SHARED_REMOTE_CLIENT.into(),
            created_at: None,
            rotated_at: None,
            last_seen: Some(shared.at),
            app: shared.app,
        });
    }
    for (name, client) in clients {
        // A visit from before this token existed belongs to a revoked client with the same name.
        let visit = seen.remove(&name).filter(|s| s.at >= client.created_at);
        out.push(RemoteClient {
            name,
            created_at: Some(client.created_at),
            rotated_at: client.rotated_at,
            last_seen: visit.as_ref().map(|s| s.at),
            app: visit.and_then(|s| s.app),
        });
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn tokens_work_until_replaced_or_revoked_and_are_never_stored() {
        let tmp = TempDir::new().unwrap();
        let paths = VaultPaths::from_root(tmp.path());
        let who = |token: &str| remote_client_for_token(&paths, token).unwrap();
        assert_eq!(who("anything"), None);

        let zuko = create_remote_client(&paths, "zuko").unwrap();
        let iris = create_remote_client(&paths, "iris").unwrap();
        assert_eq!(who(&zuko).as_deref(), Some("zuko"));
        assert_eq!(who(&iris).as_deref(), Some("iris"));
        assert_eq!(who(""), None);
        let stored = std::fs::read_to_string(tokens_path(&paths)).unwrap();
        assert!(!stored.contains(&zuko[8..]), "the token itself was stored");
        assert!(create_remote_client(&paths, "zuko").is_err());
        assert!(create_remote_client(&paths, SHARED_REMOTE_CLIENT).is_err());

        let rotated = rotate_remote_client(&paths, "zuko").unwrap();
        assert_eq!((who(&zuko), who(&rotated).as_deref()), (None, Some("zuko")));
        revoke_remote_client(&paths, "zuko").unwrap();
        assert_eq!(who(&rotated), None);
        assert_eq!(who(&iris).as_deref(), Some("iris"));
        assert!(rotate_remote_client(&paths, "zuko").is_err());
        assert!(revoke_remote_client(&paths, "zuko").is_err());
    }

    #[test]
    fn visits_are_listed_per_client() {
        let tmp = TempDir::new().unwrap();
        let paths = VaultPaths::from_root(tmp.path());
        create_remote_client(&paths, "zuko").unwrap();
        assert!(list_remote_clients(&paths).unwrap()[0].last_seen.is_none());

        record_remote_client(&paths, "zuko", Some("Grok")).unwrap();
        record_remote_client(&paths, "zuko", None).unwrap();
        record_remote_client(&paths, SHARED_REMOTE_CLIENT, None).unwrap();
        let listed = list_remote_clients(&paths).unwrap();
        assert_eq!(listed[0].name, SHARED_REMOTE_CLIENT);
        assert!(listed[0].created_at.is_none());
        assert_eq!(listed[1].app.as_deref(), Some("Grok"));
        assert!(listed[1].last_seen.is_some());

        revoke_remote_client(&paths, "zuko").unwrap();
        create_remote_client(&paths, "zuko").unwrap();
        assert!(list_remote_clients(&paths).unwrap()[1].last_seen.is_none());
    }
}
