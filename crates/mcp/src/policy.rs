use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::path::PathBuf;
use thatthing_core::{SymlinkPolicy, VaultPaths, atomic_write};

pub const POLICY_FILE_NAME: &str = "agent-policy.toml";
pub const DEFAULT_PROFILE: &str = "default";
const MAX_PROFILE_NAME: usize = 64;

pub fn policy_path(paths: &VaultPaths) -> PathBuf {
    paths.local_state_dir.join(POLICY_FILE_NAME)
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ProfileAccess {
    None,
    #[default]
    Read,
    Write,
}

impl ProfileAccess {
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "none" | "off" | "no" => Some(Self::None),
            "read" => Some(Self::Read),
            "write" => Some(Self::Write),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Read => "read",
            Self::Write => "write",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct AgentRule {
    pub read: bool,
    pub write: bool,
    pub delete: bool,
    pub video: bool,
    pub profile: ProfileAccess,
    pub spaces: Vec<String>,
}

impl Default for AgentRule {
    fn default() -> Self {
        Self {
            read: true,
            write: false,
            delete: false,
            video: true,
            profile: ProfileAccess::Read,
            spaces: vec!["*".into()],
        }
    }
}

impl AgentRule {
    pub fn unrestricted() -> Self {
        Self {
            read: true,
            write: true,
            delete: true,
            video: true,
            profile: ProfileAccess::Write,
            spaces: vec!["*".into()],
        }
    }

    pub fn scope(&self) -> SpaceScope {
        SpaceScope::from_list(&self.spaces)
    }

    pub fn summary(&self) -> String {
        let flag = |on: bool| if on { "yes" } else { "no" };
        format!(
            "read={} write={} delete={} video={} profile={} spaces={}",
            flag(self.read),
            flag(self.write),
            flag(self.delete),
            flag(self.video),
            self.profile.as_str(),
            self.scope()
        )
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct AgentPolicyFile {
    pub default: AgentRule,
    pub profiles: BTreeMap<String, AgentRule>,
}

impl AgentPolicyFile {
    pub fn parse(raw: &str) -> Result<Self> {
        let file: Self = toml::from_str(raw)?;
        for name in file.profiles.keys() {
            validate_profile_name(name)?;
        }
        Ok(file)
    }

    pub fn rule(&self, profile: &str) -> &AgentRule {
        if profile == DEFAULT_PROFILE {
            return &self.default;
        }
        self.profiles.get(profile).unwrap_or(&self.default)
    }

    pub fn rule_mut(&mut self, profile: &str) -> &mut AgentRule {
        if profile == DEFAULT_PROFILE {
            return &mut self.default;
        }
        self.profiles.entry(profile.to_string()).or_default()
    }
}

pub fn validate_profile_name(name: &str) -> Result<()> {
    if name.is_empty()
        || name.len() > MAX_PROFILE_NAME
        || !name
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '-' | '_' | '.'))
    {
        bail!(
            "invalid agent profile name {name:?}: use 1-{MAX_PROFILE_NAME} lowercase letters, digits, `-`, `_` or `.`"
        );
    }
    Ok(())
}

pub fn load_policy_file(paths: &VaultPaths) -> Result<Option<AgentPolicyFile>> {
    let path = policy_path(paths);
    let raw = match std::fs::read_to_string(&path) {
        Ok(raw) => raw,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e).with_context(|| format!("failed to read {}", path.display())),
    };
    AgentPolicyFile::parse(&raw)
        .map(Some)
        .with_context(|| format!("{} is not a valid agent policy", path.display()))
}

pub fn save_policy_file(paths: &VaultPaths, file: &AgentPolicyFile) -> Result<PathBuf> {
    let path = policy_path(paths);
    std::fs::create_dir_all(&paths.local_state_dir)?;
    let mut out = String::from(
        "# That Thing MCP agent permissions. Local to this Mac, never synced.\n# See docs/agent-access.md. Edit by hand or with `thing agents set`.\n\n",
    );
    out.push_str(&toml::to_string_pretty(file)?);
    atomic_write(&path, out.as_bytes(), Some(0o600), SymlinkPolicy::Reject)?;
    Ok(path)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SpaceScope {
    All,
    Only(BTreeSet<String>),
}

impl SpaceScope {
    pub fn from_list(list: &[String]) -> Self {
        let mut set = BTreeSet::new();
        for raw in list {
            let slug = normalize_space(raw);
            if slug == "*" {
                return Self::All;
            }
            if !slug.is_empty() {
                set.insert(slug);
            }
        }
        Self::Only(set)
    }

    pub fn allows(&self, space: &str) -> bool {
        match self {
            Self::All => true,
            Self::Only(set) => set.contains(&normalize_space(space)),
        }
    }

    pub fn is_all(&self) -> bool {
        matches!(self, Self::All)
    }

    pub fn single(&self) -> Option<&str> {
        match self {
            Self::Only(set) if set.len() == 1 => set.iter().next().map(String::as_str),
            _ => None,
        }
    }

    pub fn first(&self) -> Option<&str> {
        match self {
            Self::All => None,
            Self::Only(set) => set.iter().next().map(String::as_str),
        }
    }
}

impl fmt::Display for SpaceScope {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::All => f.write_str("*"),
            Self::Only(set) if set.is_empty() => f.write_str("(none)"),
            Self::Only(set) => f.write_str(&set.iter().cloned().collect::<Vec<_>>().join(",")),
        }
    }
}

pub fn normalize_space(raw: &str) -> String {
    raw.trim()
        .trim_start_matches("space:")
        .trim()
        .to_ascii_lowercase()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolClass {
    Read,
    Video,
    Write,
    Delete,
    SpaceCreate,
    SpaceDelete,
    ProfileRead,
    ProfileWrite,
    Unknown,
}

impl ToolClass {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Read => "read",
            Self::Video => "video",
            Self::Write => "write",
            Self::Delete => "delete",
            Self::SpaceCreate => "space_create",
            Self::SpaceDelete => "space_delete",
            Self::ProfileRead => "profile_read",
            Self::ProfileWrite => "profile_write",
            Self::Unknown => "unknown",
        }
    }
}

pub fn classify(tool: &str) -> ToolClass {
    match tool {
        "brain_search" | "brain_recall" | "brain_recent" | "brain_get" | "brain_related"
        | "brain_graph" | "brain_review" | "brain_list_spaces" | "setup_status" => ToolClass::Read,
        "brain_video_transcript" | "brain_video_frames" => ToolClass::Video,
        "brain_capture"
        | "brain_capture_batch"
        | "brain_update"
        | "brain_link"
        | "brain_unlink" => ToolClass::Write,
        "brain_delete" => ToolClass::Delete,
        "brain_space_create" => ToolClass::SpaceCreate,
        "brain_space_delete" => ToolClass::SpaceDelete,
        "brain_profile_get" => ToolClass::ProfileRead,
        "brain_profile_update" => ToolClass::ProfileWrite,
        _ => ToolClass::Unknown,
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PolicyDenied(pub String);

impl fmt::Display for PolicyDenied {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "permission denied: {}", self.0)
    }
}

impl std::error::Error for PolicyDenied {}

pub fn deny(reason: impl Into<String>) -> anyhow::Error {
    anyhow::Error::new(PolicyDenied(reason.into()))
}

#[derive(Debug, Clone)]
pub struct EffectivePolicy {
    pub profile: String,
    pub trusted: bool,
    pub configured: bool,
    rule: Result<AgentRule, String>,
}

impl EffectivePolicy {
    pub fn resolve(paths: &VaultPaths, launch_profile: Option<&str>) -> Self {
        let trusted = launch_profile.is_some();
        let profile = launch_profile.unwrap_or(DEFAULT_PROFILE).to_string();
        match load_policy_file(paths) {
            Ok(None) => Self {
                profile,
                trusted,
                configured: false,
                rule: Ok(AgentRule::unrestricted()),
            },
            Ok(Some(file)) => Self {
                rule: Ok(file.rule(&profile).clone()),
                profile,
                trusted,
                configured: true,
            },
            Err(e) => Self {
                profile,
                trusted,
                configured: true,
                rule: Err(format!("{e:#}")),
            },
        }
    }

    pub fn from_rule(profile: &str, rule: AgentRule) -> Self {
        Self {
            profile: profile.to_string(),
            trusted: true,
            configured: true,
            rule: Ok(rule),
        }
    }

    pub fn rule(&self) -> Option<&AgentRule> {
        self.rule.as_ref().ok()
    }

    pub fn scope(&self) -> SpaceScope {
        self.rule()
            .map(AgentRule::scope)
            .unwrap_or_else(|| SpaceScope::Only(BTreeSet::new()))
    }

    pub fn check(&self, class: ToolClass) -> Result<(), PolicyDenied> {
        let rule = self.rule.as_ref().map_err(|e| {
            PolicyDenied(format!(
                "the agent policy file is invalid, so every tool is blocked ({e})"
            ))
        })?;
        let who = &self.profile;
        let need = |ok: bool, what: &str| {
            if ok {
                Ok(())
            } else {
                Err(PolicyDenied(format!(
                    "agent profile `{who}` is not allowed to {what}"
                )))
            }
        };
        match class {
            ToolClass::Read => need(rule.read, "read captures"),
            ToolClass::Video => need(rule.read && rule.video, "fetch video transcripts or frames"),
            ToolClass::Write => need(rule.write, "change captures or links"),
            ToolClass::Delete => need(rule.delete, "archive or delete captures"),
            ToolClass::SpaceCreate => {
                need(rule.write, "create spaces")?;
                need(
                    rule.scope().is_all(),
                    "create spaces while limited to some spaces",
                )
            }
            ToolClass::SpaceDelete => {
                need(rule.delete, "delete spaces")?;
                need(
                    rule.scope().is_all(),
                    "delete spaces while limited to some spaces",
                )
            }
            ToolClass::ProfileRead => need(
                rule.profile != ProfileAccess::None,
                "read the personal profile",
            ),
            ToolClass::ProfileWrite => need(
                rule.profile == ProfileAccess::Write,
                "update the personal profile",
            ),
            ToolClass::Unknown => {
                if self.configured {
                    Err(PolicyDenied(format!(
                        "tool is not covered by the agent policy for `{who}`"
                    )))
                } else {
                    Ok(())
                }
            }
        }
    }

    pub fn require_space(&self, space: &str) -> Result<()> {
        if self.scope().allows(space) {
            Ok(())
        } else {
            Err(deny(format!(
                "agent profile `{}` cannot access space `{}`",
                self.profile,
                normalize_space(space)
            )))
        }
    }

    pub fn filter_tool_list(&self, tools: &Value) -> Value {
        let Some(list) = tools.as_array() else {
            return tools.clone();
        };
        Value::Array(
            list.iter()
                .filter(|t| {
                    let name = t.get("name").and_then(Value::as_str).unwrap_or("");
                    self.check(classify(name)).is_ok()
                })
                .cloned()
                .collect(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn missing_file_is_unrestricted_and_configured_defaults_are_read_only() {
        let tmp = TempDir::new().unwrap();
        let paths = VaultPaths::from_root(tmp.path());
        let open = EffectivePolicy::resolve(&paths, Some("cursor"));
        assert!(!open.configured);
        for class in [
            ToolClass::Write,
            ToolClass::Delete,
            ToolClass::SpaceDelete,
            ToolClass::ProfileWrite,
            ToolClass::Unknown,
        ] {
            assert!(open.check(class).is_ok());
        }

        std::fs::create_dir_all(&paths.local_state_dir).unwrap();
        std::fs::write(policy_path(&paths), "[profiles.codex]\nwrite = true\n").unwrap();
        let def = EffectivePolicy::resolve(&paths, None);
        assert_eq!(def.profile, "default");
        assert!(def.check(ToolClass::Read).is_ok());
        assert!(def.check(ToolClass::ProfileRead).is_ok());
        assert!(def.check(ToolClass::Write).is_err());
        assert!(def.check(ToolClass::Delete).is_err());
        assert!(def.check(ToolClass::ProfileWrite).is_err());
        assert!(def.check(ToolClass::Unknown).is_err());

        let codex = EffectivePolicy::resolve(&paths, Some("codex"));
        assert!(codex.check(ToolClass::Write).is_ok());
        assert!(codex.check(ToolClass::Delete).is_err());
        assert!(codex.check(ToolClass::SpaceCreate).is_ok());

        let stranger = EffectivePolicy::resolve(&paths, Some("unlisted"));
        assert!(stranger.check(ToolClass::Write).is_err());
    }

    #[test]
    fn invalid_file_blocks_everything() {
        let tmp = TempDir::new().unwrap();
        let paths = VaultPaths::from_root(tmp.path());
        std::fs::create_dir_all(&paths.local_state_dir).unwrap();
        std::fs::write(policy_path(&paths), "[default]\nwrite = \"maybe\"\n").unwrap();
        let p = EffectivePolicy::resolve(&paths, Some("codex"));
        let err = p.check(ToolClass::Read).unwrap_err();
        assert!(err.to_string().contains("invalid"), "{err}");

        std::fs::write(policy_path(&paths), "[default]\nwirte = true\n").unwrap();
        assert!(
            EffectivePolicy::resolve(&paths, None)
                .check(ToolClass::Read)
                .is_err()
        );

        std::fs::write(policy_path(&paths), "[profiles.\"Bad Name\"]\n").unwrap();
        assert!(
            EffectivePolicy::resolve(&paths, None)
                .check(ToolClass::Read)
                .is_err()
        );
    }

    #[test]
    fn space_scope_and_space_admin_rules() {
        let rule = AgentRule {
            write: true,
            delete: true,
            spaces: vec!["Coding".into(), " space:design ".into()],
            ..AgentRule::default()
        };
        let scope = rule.scope();
        assert!(scope.allows("coding") && scope.allows("DESIGN"));
        assert!(!scope.allows("inbox"));
        let p = EffectivePolicy::from_rule("t3", rule);
        assert!(p.check(ToolClass::SpaceCreate).is_err());
        assert!(p.check(ToolClass::SpaceDelete).is_err());
        assert!(p.require_space("inbox").is_err());
        assert!(p.require_space("coding").is_ok());
        let none = SpaceScope::from_list(&[]);
        assert!(!none.allows("inbox"));
    }

    #[test]
    fn save_round_trips_and_validates_names() {
        let tmp = TempDir::new().unwrap();
        let paths = VaultPaths::from_root(tmp.path());
        let mut file = AgentPolicyFile::default();
        file.rule_mut("claude-code").write = true;
        file.rule_mut("default").profile = ProfileAccess::None;
        save_policy_file(&paths, &file).unwrap();
        let loaded = load_policy_file(&paths).unwrap().unwrap();
        assert_eq!(loaded, file);
        assert!(validate_profile_name("claude-code").is_ok());
        assert!(validate_profile_name("Claude Code").is_err());
        assert!(validate_profile_name("").is_err());
    }

    #[test]
    fn every_shipped_tool_is_classified() {
        let tools: Value = serde_json::from_str(include_str!("tools.json")).unwrap();
        for t in tools.as_array().unwrap() {
            let name = t["name"].as_str().unwrap();
            assert_ne!(
                classify(name),
                ToolClass::Unknown,
                "{name} has no policy class"
            );
        }
    }
}
