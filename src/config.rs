use crate::error::AppError;
use crate::model::DocRef;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::Path;

/// Repository-level configuration stored in `.parley/config.toml`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    pub schema_version: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_id: Option<String>,
    pub storage: StorageConfig,
    pub leases: LeaseConfig,
    pub brief: BriefConfig,
    pub claims: ClaimsConfig,
    pub security: SecurityConfig,
    pub sync: SyncConfig,
    pub proposals: ProposalsConfig,
    pub lanes: BTreeMap<String, Vec<String>>,
    pub protected: ProtectedConfig,
    pub docs: Vec<DocRef>,
    pub telemetry: TelemetryConfig,
    pub hooks: HooksConfig,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub shared_resources: BTreeMap<String, SharedResourceConfig>,
}

/// Cross-project shared resource pool configuration (`[shared_resources."resource:<name>"]`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SharedResourceConfig {
    pub store: String,
    pub capacity: u32,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            schema_version: 2,
            project_id: None,
            storage: StorageConfig::default(),
            leases: LeaseConfig::default(),
            brief: BriefConfig::default(),
            claims: ClaimsConfig::default(),
            security: SecurityConfig::default(),
            sync: SyncConfig::default(),
            proposals: ProposalsConfig::default(),
            lanes: BTreeMap::new(),
            protected: ProtectedConfig::default(),
            docs: Vec::new(),
            telemetry: TelemetryConfig::default(),
            hooks: HooksConfig::default(),
            shared_resources: BTreeMap::new(),
        }
    }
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
    /// `"local"` (`$(git-common-dir)/parley`) or `"shared"` (`~/.local/share/parley/projects/<project_id>`)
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
pub struct SyncConfig {
    /// `"branch"` or `"orphan"`
    pub cross_machine_mode: String,
    pub orphan_branch: String,
}

impl Default for SyncConfig {
    fn default() -> Self {
        Self {
            cross_machine_mode: "branch".to_string(),
            orphan_branch: "parley-sync".to_string(),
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

impl Config {
    /// Loads `<repo_root>/.parley/config.toml` if present, otherwise returns `Config::default()`.
    pub fn load(repo_root: Option<&Path>) -> Result<Self, AppError> {
        let Some(root) = repo_root else {
            return Ok(Self::default());
        };
        let path = root.join(".parley").join("config.toml");
        if !path.is_file() {
            return Ok(Self::default());
        }
        let raw = std::fs::read_to_string(&path)?;
        let cfg: Config = toml::from_str(&raw)
            .map_err(|e| AppError::InvalidInput(format!("invalid {}: {e}", path.display())))?;
        cfg.validate()?;
        Ok(cfg)
    }

    /// Validates cross-field and section invariants in loaded config.
    pub fn validate(&self) -> Result<(), AppError> {
        for (resource, entry) in &self.shared_resources {
            let slug = resource.strip_prefix("resource:").unwrap_or("");
            if slug.trim().is_empty() || !resource.starts_with("resource:") {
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

    /// Serializes config to TOML.
    pub fn to_toml_pretty(&self) -> Result<String, AppError> {
        toml::to_string_pretty(self)
            .map_err(|e| AppError::Internal(anyhow::anyhow!("failed to serialize config: {e}")))
    }
}
