use crate::error::AppError;
use crate::git::GitContext;
use crate::model::DocRef;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// Effective configuration: the repository's `.parley/config.toml` combined with the user's own
/// `~/.parley/config.toml` ([`UserConfig`]).
///
/// The repository file arrives with a clone, so it can't choose where parley stores data outside
/// the repository or relax the secret scan. Those settings come from the user's file.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_id: Option<String>,
    pub storage: StorageConfig,
    pub leases: LeaseConfig,
    pub brief: BriefConfig,
    pub claims: ClaimsConfig,
    pub security: SecurityConfig,
    pub proposals: ProposalsConfig,
    pub lanes: BTreeMap<String, Vec<String>>,
    pub protected: ProtectedConfig,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub docs: Vec<DocRef>,
    pub telemetry: TelemetryConfig,
    pub hooks: HooksConfig,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub shared_resources: BTreeMap<String, SharedResourceConfig>,
    /// Name of the shared store the user picked for this clone (`[shared_stores]` in the user's
    /// file). `None` keeps the store local to the clone.
    #[serde(skip)]
    pub shared_store: Option<String>,
    /// Settings that have no effect, with what to do about them.
    #[serde(skip)]
    pub warnings: Vec<String>,
}

/// The user's own settings in `~/.parley/config.toml`.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct UserConfig {
    pub security: SecurityOverrides,
    pub shared_resources: BTreeMap<String, SharedResourceConfig>,
    /// Path of a clone -> name of the store it shares with other clones of the same name.
    pub shared_stores: BTreeMap<String, String>,
    /// Settings that have no effect, with what to do about them.
    #[serde(skip)]
    pub warnings: Vec<String>,
}

/// `[security]` keys as written in one file, so that "not set" differs from the default.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct SecurityOverrides {
    pub scan_secrets: Option<bool>,
    pub secret_action: Option<String>,
}

impl SecurityOverrides {
    fn is_set(&self) -> bool {
        self.scan_secrets.is_some() || self.secret_action.is_some()
    }

    fn resolve(self) -> SecurityConfig {
        let default = SecurityConfig::default();
        SecurityConfig {
            scan_secrets: self.scan_secrets.unwrap_or(default.scan_secrets),
            secret_action: self.secret_action.unwrap_or(default.secret_action),
        }
    }
}

/// Cross-project shared resource pool configuration (`[shared_resources."resource:<name>"]`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SharedResourceConfig {
    pub store: String,
    pub capacity: u32,
}

/// Behaviour of the harness hooks (`parley hook ...`).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct HooksConfig {
    /// When an agent is about to stop with unread messages addressed to it, unread blockers or
    /// new incoming requests, hand them to the agent and let it continue once (default: true).
    /// `false` only notes them for the human.
    pub stop_continue: bool,
}

impl Default for HooksConfig {
    fn default() -> Self {
        Self {
            stop_continue: true,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct StorageConfig {
    /// `"local"` (`$(git-common-dir)/parley`). `"shared"` only prints a pointer to
    /// `[shared_stores]` in the user's own file, which is what turns sharing on.
    pub mode: String,
}

impl Default for StorageConfig {
    fn default() -> Self {
        Self {
            mode: "local".to_string(),
        }
    }
}

impl StorageConfig {
    pub fn is_shared(&self) -> bool {
        self.mode.eq_ignore_ascii_case("shared")
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct LeaseConfig {
    pub session_ttl_seconds: i64,
    pub claim_ttl_seconds: i64,
    pub stale_grace_seconds: i64,
    pub handoff_ttl_seconds: i64,
    /// Hours after an external-writer (`--held-by`) claim expires to keep surfacing bounded advisories to new claimants (0 disables).
    pub external_expiry_advisory_hours: i64,
}

impl Default for LeaseConfig {
    fn default() -> Self {
        Self {
            session_ttl_seconds: 1200,
            claim_ttl_seconds: 1200,
            stale_grace_seconds: 600,
            handoff_ttl_seconds: 86400,
            external_expiry_advisory_hours: 24,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct BriefConfig {
    pub default_max_tokens: usize,
    pub delta_max_tokens: usize,
    pub git_cache_ttl_seconds: i64,
    /// Maximum historical broadcasts shown on an agent's first brief (default: 3; 0 = skip all).
    pub initial_broadcast_limit: usize,
    /// Maximum age in hours for broadcasts shown on an agent's first brief (default: 24; 0 = no age limit).
    pub initial_broadcast_hours: i64,
}

impl Default for BriefConfig {
    fn default() -> Self {
        Self {
            default_max_tokens: 900,
            delta_max_tokens: 300,
            git_cache_ttl_seconds: 5,
            initial_broadcast_limit: 3,
            initial_broadcast_hours: 24,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct ClaimsConfig {
    /// `"advisory"` or `"strict"`
    pub enforcement: String,
}

impl Default for ClaimsConfig {
    fn default() -> Self {
        Self {
            enforcement: "advisory".to_string(),
        }
    }
}

impl ClaimsConfig {
    pub fn is_strict(&self) -> bool {
        self.enforcement.eq_ignore_ascii_case("strict")
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct SecurityConfig {
    pub scan_secrets: bool,
    /// `"reject"`, `"redact"`, or `"warn"`
    pub secret_action: String,
}

impl SecurityConfig {
    /// How much the scan holds back, so that two files can be compared. An unknown action
    /// rejects, as it does in `guard_text`.
    fn strictness(&self) -> u8 {
        if !self.scan_secrets {
            return 0;
        }
        match self.secret_action.to_ascii_lowercase().as_str() {
            "warn" => 1,
            "redact" => 2,
            _ => 3,
        }
    }
}

impl Default for SecurityConfig {
    fn default() -> Self {
        Self {
            scan_secrets: true,
            secret_action: "reject".to_string(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct ProposalsConfig {
    pub default_max_rounds: u32,
}

impl Default for ProposalsConfig {
    fn default() -> Self {
        Self {
            default_max_rounds: 3,
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct ProtectedConfig {
    pub globs: Vec<String>,
    pub note: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct TelemetryConfig {
    pub tokens_per_conflict: usize,
    pub tokens_per_handoff: usize,
    pub tokens_per_fact: usize,
    pub tokens_per_message: usize,
    pub tokens_per_reality_warning: usize,
    pub tokens_per_proposal: usize,
}

impl Default for TelemetryConfig {
    fn default() -> Self {
        Self {
            tokens_per_conflict: 2500,
            tokens_per_handoff: 1500,
            tokens_per_fact: 600,
            tokens_per_message: 400,
            tokens_per_reality_warning: 800,
            tokens_per_proposal: 1200,
        }
    }
}

impl UserConfig {
    /// `<home>/.parley/config.toml`, or `None` when no home folder is known.
    pub fn path() -> Option<PathBuf> {
        crate::registry::resolve_registry_home(None)
            .map(|home| home.join(".parley").join("config.toml"))
    }

    /// Reads the user's file. A missing file means defaults.
    pub fn load() -> Result<Self, AppError> {
        let Some(path) = Self::path() else {
            return Ok(Self::default());
        };
        let Some(raw) = read_config_file(&path)? else {
            return Ok(Self::default());
        };
        let mut user: Self = parse_config(&raw, &path)?;
        user.warnings = ineffective_settings(&raw, ConfigFile::User);
        validate_shared_resources(&user.shared_resources)
            .map_err(|e| AppError::InvalidInput(format!("invalid {}: {e}", path.display())))?;
        if let Some(dir) = path.parent() {
            for entry in user.shared_resources.values_mut() {
                let store = entry.store.trim();
                if store != "~" && !store.starts_with("~/") {
                    entry.store = dir.join(store).to_string_lossy().into_owned();
                }
            }
        }
        Ok(user)
    }

    /// The shared store name listed for this clone. A clone's linked worktrees count as the clone.
    fn shared_store_for(
        &self,
        root: &Path,
        git: Option<&GitContext>,
    ) -> Result<Option<String>, AppError> {
        if self.shared_stores.is_empty() {
            return Ok(None);
        }
        let mut places = vec![canonical(root)];
        if let Some(g) = git {
            places.push(canonical(&g.worktree_root));
            if g.common_dir.file_name().is_some_and(|name| name == ".git") {
                places.extend(g.common_dir.parent().map(canonical));
            }
        }
        for (path, name) in &self.shared_stores {
            if !places.contains(&canonical(&expand_home(path))) {
                continue;
            }
            if !name.chars().any(|c| c.is_ascii_alphanumeric()) {
                return Err(AppError::InvalidInput(format!(
                    "invalid shared_stores.\"{path}\" in ~/.parley/config.toml: \
                     the store name needs at least one letter or digit"
                )));
            }
            return Ok(Some(crate::store::sanitize_slug(name, 48)));
        }
        Ok(None)
    }
}

fn canonical(path: &Path) -> PathBuf {
    std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

fn expand_home(path: &str) -> PathBuf {
    let path = path.trim();
    match (
        path.strip_prefix("~/"),
        crate::store::resolve_home_dir(None),
    ) {
        (Some(rest), Some(home)) => home.join(rest),
        _ => PathBuf::from(path),
    }
}

/// True when `root` is the folder whose `.parley/config.toml` holds the user's own settings.
pub fn is_users_home(root: &Path) -> bool {
    crate::registry::resolve_registry_home(None)
        .is_some_and(|home| canonical(&home) == canonical(root))
}

fn repo_config_is_link(root: &Path) -> bool {
    let durable = root.join(".parley");
    let path = durable.join("config.toml");
    crate::util::is_link(&path) || (crate::util::is_link(&durable) && path.exists())
}

/// A repository's own `.parley/config.toml`: a regular file, and never the user's own settings.
pub fn repo_config_path(root: &Path) -> Option<PathBuf> {
    let path = root.join(".parley").join("config.toml");
    (path.is_file() && !repo_config_is_link(root) && !is_users_home(root)).then_some(path)
}

/// Whether a repository asks for strict claims, for when [`Config::load`] fails. Only its own
/// file counts. If that can't be parsed, the line that sets strict mode is looked up in the
/// text, so that a typo somewhere else in the file doesn't switch strict mode off.
pub(crate) fn repository_asks_for_strict(root: &Path) -> bool {
    #[derive(Default, Deserialize)]
    #[serde(default)]
    struct OnlyClaims {
        claims: ClaimsConfig,
    }

    let Some(raw) = repo_config_path(root).and_then(|path| std::fs::read(path).ok()) else {
        return false;
    };
    let raw = String::from_utf8_lossy(&raw);
    match toml::from_str::<OnlyClaims>(&raw) {
        Ok(only) => only.claims.is_strict(),
        Err(_) => text_asks_for_strict(&raw),
    }
}

fn text_asks_for_strict(raw: &str) -> bool {
    let mut section = String::new();
    for line in raw.lines() {
        let line = line.split('#').next().unwrap_or_default().trim();
        if line.starts_with('[') {
            section = line.replace(['[', ']', ' ', '\t'], "");
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        let key = match (section.as_str(), key.trim()) {
            ("", key) => key.to_string(),
            (section, key) => format!("{section}.{key}"),
        };
        let word = value.trim().trim_matches(['"', '\'']);
        if key == "claims.enforcement" && word.eq_ignore_ascii_case("strict") {
            return true;
        }
    }
    false
}

/// Contents of a config file, or `None` when there is none.
fn read_config_file(path: &Path) -> Result<Option<String>, AppError> {
    if !path.is_file() {
        return Ok(None);
    }
    std::fs::read_to_string(path)
        .map(Some)
        .map_err(|e| AppError::InvalidInput(format!("cannot read {}: {e}", path.display())))
}

fn parse_config<T: serde::de::DeserializeOwned>(raw: &str, path: &Path) -> Result<T, AppError> {
    toml::from_str(raw)
        .map_err(|e| AppError::InvalidInput(format!("invalid {}: {e}", path.display())))
}

/// Which of the two config files is being looked at.
#[derive(Clone, Copy, PartialEq, Eq)]
enum ConfigFile {
    Repository,
    User,
}

impl ConfigFile {
    fn name(self) -> &'static str {
        match self {
            ConfigFile::Repository => "this repository's .parley/config.toml",
            ConfigFile::User => "~/.parley/config.toml",
        }
    }
}

/// Settings of earlier versions that did nothing. `init --durable` wrote them.
const RETIRED_SETTINGS: [&str; 2] = ["schema_version", "sync"];

/// The settings that take one of a few words, with what applies instead of any other word.
const WORD_SETTINGS: [(&str, &str, &[&str], &str); 3] = [
    ("claims", "enforcement", &["advisory", "strict"], "advisory"),
    (
        "security",
        "secret_action",
        &["reject", "redact", "warn"],
        "reject",
    ),
    ("storage", "mode", &["local", "shared"], "local"),
];

/// A repository file that sets everything. Its keys are the ones parley knows, so a new
/// setting is known as soon as it is part of [`Config`].
fn full_repository_file() -> toml::Table {
    let full = Config {
        project_id: Some(String::new()),
        protected: ProtectedConfig {
            note: Some(String::new()),
            ..Default::default()
        },
        docs: vec![DocRef {
            path: String::new(),
            section: Some(String::new()),
            summary: String::new(),
            scope: Vec::new(),
        }],
        shared_resources: BTreeMap::from([(
            String::new(),
            SharedResourceConfig {
                store: String::new(),
                capacity: 1,
            },
        )]),
        ..Default::default()
    };
    toml::Table::try_from(full).unwrap_or_default()
}

/// Says which settings of a config file do nothing: unknown keys, unknown words and, in the
/// user's own file, settings that only work in a repository. An error would be worse, because
/// it stops every command and every hook.
fn ineffective_settings(raw: &str, file: ConfigFile) -> Vec<String> {
    let Ok(table) = raw.parse::<toml::Table>() else {
        return Vec::new();
    };
    let known = full_repository_file();
    let defaults = toml::Table::try_from(Config::default()).unwrap_or_default();
    let mut unknown = Vec::new();
    let mut misplaced = Vec::new();
    for (section, value) in &table {
        if RETIRED_SETTINGS.contains(&section.as_str()) {
            continue;
        }
        if file == ConfigFile::User && section == "shared_stores" {
            continue;
        }
        let Some(template) = known.get(section) else {
            unknown.push(section.clone());
            continue;
        };
        let before = unknown.len();
        match section.as_str() {
            "lanes" => {}
            // Tables of entries that all have the same keys.
            "shared_resources" | "docs" => {
                let entry = match template {
                    toml::Value::Array(list) => list.first(),
                    toml::Value::Table(t) => t.values().next(),
                    _ => None,
                };
                let entries: Vec<&toml::Value> = match value {
                    toml::Value::Array(list) => list.iter().collect(),
                    toml::Value::Table(t) => t.values().collect(),
                    _ => Vec::new(),
                };
                for e in entries {
                    collect_unknown_keys(section, e, entry, &mut unknown);
                }
            }
            _ => collect_unknown_keys(section, value, Some(template), &mut unknown),
        }
        let works_here = file == ConfigFile::Repository
            || matches!(section.as_str(), "security" | "shared_resources");
        // Older versions wrote a file full of defaults here when they were set up in the
        // home folder. Those lines ask for nothing.
        if !works_here
            && unknown.len() == before
            && !asks_for_defaults(value, defaults.get(section))
        {
            misplaced.push(section.clone());
        }
    }
    unknown.sort();
    unknown.dedup();

    let mut out = Vec::new();
    if !unknown.is_empty() {
        out.push(format!(
            "{} has settings that this version of parley doesn't know, so they have no effect: {}; check the spelling",
            file.name(),
            shown_names(&unknown)
        ));
    }
    if !misplaced.is_empty() {
        out.push(format!(
            "{} has settings that only work in a repository's .parley/config.toml, so they have no effect: {}",
            file.name(),
            shown_names(&misplaced)
        ));
    }
    for (section, key, words, applies) in WORD_SETTINGS {
        let value = table.get(section).and_then(|s| s.get(key));
        let Some(word) = value.and_then(toml::Value::as_str) else {
            continue;
        };
        if misplaced.iter().any(|m| m == section)
            || words.iter().any(|w| w.eq_ignore_ascii_case(word))
        {
            continue;
        }
        out.push(format!(
            "{} sets {section}.{key} to {}, which parley doesn't know, so \"{applies}\" applies; use one of: {}",
            file.name(),
            shown_names(&[word.to_string()]),
            words.join(", ")
        ));
    }
    out
}

fn collect_unknown_keys(
    section: &str,
    value: &toml::Value,
    template: Option<&toml::Value>,
    unknown: &mut Vec<String>,
) {
    if let (Some(value), Some(template)) =
        (value.as_table(), template.and_then(toml::Value::as_table))
    {
        for key in value.keys().filter(|k| !template.contains_key(*k)) {
            unknown.push(format!("{section}.{key}"));
        }
    }
}

/// Whether everything set in `value` is what applies anyway.
fn asks_for_defaults(value: &toml::Value, default: Option<&toml::Value>) -> bool {
    match (value, default) {
        (toml::Value::Table(v), Some(toml::Value::Table(d))) => {
            v.iter().all(|(key, set)| d.get(key) == Some(set))
        }
        (v, Some(d)) => v == d,
        _ => false,
    }
}

/// Names from a config file or a call for a warning: a few, short and on one line, because the
/// warning is shown to agents and the file comes with a clone.
pub(crate) fn shown_names(names: &[String]) -> String {
    const MAX_NAMES: usize = 5;
    const MAX_CHARS: usize = 48;
    let mut out: Vec<String> = names
        .iter()
        .take(MAX_NAMES)
        .map(|name| {
            let clean: String = name
                .chars()
                .map(|c| if c.is_control() || c == '`' { ' ' } else { c })
                .take(MAX_CHARS)
                .collect();
            let cut = if name.chars().count() > MAX_CHARS {
                "…"
            } else {
                ""
            };
            format!("`{clean}{cut}`")
        })
        .collect();
    if names.len() > MAX_NAMES {
        out.push(format!("and {} more", names.len() - MAX_NAMES));
    }
    out.join(", ")
}

fn validate_shared_resources(
    resources: &BTreeMap<String, SharedResourceConfig>,
) -> Result<(), AppError> {
    for (resource, entry) in resources {
        let slug = resource.strip_prefix("resource:").unwrap_or("");
        if slug.trim().is_empty() {
            return Err(AppError::InvalidInput(format!(
                "invalid shared_resources key `{resource}`: expected `resource:<slug>`"
            )));
        }
        if entry.store.trim().is_empty() {
            return Err(AppError::InvalidInput(format!(
                "invalid shared_resources.`{resource}`.store: path must not be empty"
            )));
        }
        if entry.capacity == 0 {
            return Err(AppError::InvalidInput(format!(
                "invalid shared_resources.`{resource}`.capacity: must be >= 1"
            )));
        }
    }
    Ok(())
}

impl Config {
    /// Loads `<root>/.parley/config.toml` if present and combines it with the user's own file.
    /// `root` is the repository root, or the working folder outside git.
    pub fn load(root: &Path, git: Option<&GitContext>) -> Result<Self, AppError> {
        #[derive(Default, Deserialize)]
        #[serde(default)]
        struct RepoSecurity {
            security: SecurityOverrides,
        }

        let user = UserConfig::load()?;
        let (mut cfg, repo_security) = match repo_config_path(root) {
            Some(path) => {
                let raw = read_config_file(&path)?.unwrap_or_default();
                let mut cfg = parse_config::<Config>(&raw, &path)?;
                cfg.warnings = ineffective_settings(&raw, ConfigFile::Repository);
                (cfg, parse_config::<RepoSecurity>(&raw, &path)?.security)
            }
            None => (Self::default(), SecurityOverrides::default()),
        };
        cfg.warnings.extend(user.warnings.iter().cloned());
        if repo_config_is_link(root) && !is_users_home(root) {
            cfg.warnings.push(
                "this repository's .parley/config.toml is ignored because it is a link; \
                 replace it with a regular file to use it"
                    .to_string(),
            );
        }

        let user_security = user.security.clone().resolve();
        let repo_strictness = cfg.security.strictness();
        let repo_is_set = repo_security.is_set();
        if repo_is_set && repo_strictness < user_security.strictness() {
            cfg.warnings.push(
                "this repository's .parley/config.toml asks for a looser secret scan, which is \
                 ignored; to loosen it yourself, set [security] in ~/.parley/config.toml"
                    .to_string(),
            );
        }
        if !repo_is_set || repo_strictness < user_security.strictness() {
            cfg.security = user_security;
        }

        let repo_pools =
            std::mem::replace(&mut cfg.shared_resources, user.shared_resources.clone());
        if repo_pools
            .keys()
            .any(|key| !cfg.shared_resources.contains_key(key))
        {
            cfg.warnings.push(
                "[shared_resources] in this repository's .parley/config.toml is ignored; \
                 to use a shared pool, define it in ~/.parley/config.toml"
                    .to_string(),
            );
        }

        cfg.shared_store = user.shared_store_for(root, git)?;
        if cfg.storage.is_shared() && cfg.shared_store.is_none() {
            cfg.warnings.push(
                "storage.mode = \"shared\" in this repository's .parley/config.toml is ignored; \
                 to share one store between clones, list each clone's path under \
                 [shared_stores] in ~/.parley/config.toml"
                    .to_string(),
            );
        }
        Ok(cfg)
    }

    /// Serializes config to TOML.
    pub fn to_toml_pretty(&self) -> Result<String, AppError> {
        toml::to_string_pretty(self)
            .map_err(|e| AppError::Internal(anyhow::anyhow!("failed to serialize config: {e}")))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn warnings(raw: &str, file: ConfigFile) -> String {
        ineffective_settings(raw, file).join("\n")
    }

    #[test]
    fn test_strict_mode_is_found_in_a_file_that_cannot_be_parsed() {
        for (raw, strict) in [
            ("[claims]\nenforcement = \"strict\"\n[leases\n", true),
            ("[claims]\nenforcement = \"strict\n", true),
            ("[claims\nenforcement = 'Strict' # refuse overlaps\n", true),
            ("claims.enforcement = \"strict\"\n[leases\n", true),
            // A merge conflict: one side asks for it.
            (
                "[claims]\n<<<<<<< ours\nenforcement = \"advisory\"\n=======\n\
                 enforcement = \"strict\"\n>>>>>>> theirs\n",
                true,
            ),
            ("[claims]\nenforcement = \"advisory\"\n[leases\n", false),
            ("[claims]\n# enforcement = \"strict\"\n[leases\n", false),
            (
                "[claims]\nenforcement = \"advisory\" # or \"strict\"\n[x\n",
                false,
            ),
            ("[other]\nenforcement = \"strict\"\n[leases\n", false),
            ("[leases\n", false),
        ] {
            assert!(raw.parse::<toml::Table>().is_err(), "{raw}");
            assert_eq!(text_asks_for_strict(raw), strict, "{raw}");
        }
    }

    #[test]
    fn test_a_file_with_every_setting_gives_no_warning() {
        let raw = toml::to_string(&full_repository_file()).unwrap();
        assert!(raw.contains("note") && raw.contains("project_id") && raw.contains("[[docs]]"));
        assert_eq!(warnings(&raw, ConfigFile::Repository), "");
        // What `init --durable` wrote before, also into a home folder.
        let old = format!(
            "schema_version = 2\n{}[sync]\norphan_branch = \"x\"\n",
            Config::default().to_toml_pretty().unwrap()
        );
        assert_eq!(warnings(&old, ConfigFile::Repository), "");
        assert_eq!(warnings(&old, ConfigFile::User), "");
    }

    #[test]
    fn test_settings_without_effect_are_named() {
        let raw = "leeses = 1\n[claims]\nenforcment = \"strict\"\n[lanes]\nany = [\"a\"]\n\
                   [[docs]]\npath = \"a\"\nsummary = \"b\"\ntitel = \"c\"\n";
        let w = warnings(raw, ConfigFile::Repository);
        for name in ["`leeses`", "`claims.enforcment`", "`docs.titel`"] {
            assert!(w.contains(name), "{w}");
        }
        assert!(!w.contains("lanes"), "{w}");

        let w = warnings(
            "[claims]\nenforcement = \"stirct\"\n",
            ConfigFile::Repository,
        );
        assert!(
            w.contains("`stirct`") && w.contains("\"advisory\" applies"),
            "{w}"
        );
        assert_eq!(
            warnings(
                "[claims]\nenforcement = \"Strict\"\n",
                ConfigFile::Repository
            ),
            ""
        );

        let w = warnings("[claims]\nenforcement = \"strict\"\n", ConfigFile::User);
        assert!(
            w.contains("only work in a repository") && w.contains("`claims`"),
            "{w}"
        );
        assert_eq!(
            warnings(
                "[shared_stores]\n\"~/a\" = \"b\"\n[security]\nscan_secrets = true\n",
                ConfigFile::User
            ),
            ""
        );
    }

    #[test]
    fn test_a_warning_stays_short_and_on_one_line() {
        let long = "x".repeat(500);
        let mut raw = format!("\"a\\nb`c\" = 1\n{long} = 1\n");
        for i in 0..20 {
            raw.push_str(&format!("k{i} = 1\n"));
        }
        let w = warnings(&raw, ConfigFile::Repository);
        assert!(w.contains("`a b c`") && w.contains("and 17 more"), "{w}");
        assert!(!w.contains('\n') && w.len() < 500, "{w}");
    }
}
