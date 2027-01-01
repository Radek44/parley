pub mod brief;
pub mod claude_hooks;
pub mod cli;
pub mod config;
pub mod durable;
pub mod error;
pub mod git;
pub mod git_hook;
pub mod hook;
pub mod identity;
pub mod ingest;
pub mod init;
pub mod mcp;
pub mod mcp_text;
pub mod model;
pub mod queue;
pub mod registry;
pub mod security;
pub mod setup;
pub mod shared_pool;
pub mod store;
pub mod telemetry;
pub mod util;
pub mod watch;

use crate::brief::{build_brief_with_meta, BriefRequest, BriefTelemetryMeta};
use crate::config::Config;
use crate::error::AppError;
use crate::git::{detect_git_context, GitContext};
use crate::identity::{
    detect_harness_from_env, identity_scope, normalize_harness, resolve_agent_id, Window,
};
use crate::model::{
    ActionRecord, ActionRecordResult, BoardReport, BriefResponse, Claim, ClaimReleaseRequest,
    Event, Fact, Handoff, Hold, McpServerRecord, Message, Proposal, ProposalVoteOutcome,
    ResourceQueueEntry, Session, SharedResourceSummary, Task, TaskNote, TaskSyncItem,
    TaskSyncReport,
};
use crate::shared_pool::SharedAcquireRequest;
use crate::store::{
    derive_project_id, resolve_store_dir, ActionRecordRequest, BoardQuery, ClaimAcquireRequest,
    ClaimAcquireResult, FactRecordRequest, HandoffCreateRequest, MessageSendRequest,
    ProposalCreateRequest, ProposalVoteRequest, ReleaseReport, Store, TaskUpsertRequest,
    WaitResult,
};
use serde::Serialize;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// Parameters for recording or planning an external action via [`Engine::record_action`].
#[derive(Debug, Clone)]
pub struct RecordActionInput<'a> {
    pub kind: &'a str,
    pub target: &'a str,
    pub sha: Option<&'a str>,
    pub claim_id: Option<&'a str>,
    pub note: Option<&'a str>,
    pub by_request: Option<&'a str>,
    pub planned: bool,
    pub allow_secret_like: bool,
    pub override_hold: bool,
}

/// High-level coordination engine shared by the `parley` CLI and stdio MCP server.
pub struct Engine {
    pub project_id: String,
    pub cwd: PathBuf,
    pub git: Option<GitContext>,
    pub config: Config,
    pub store_dir: PathBuf,
    pub store: Store,
    /// When true (CLI invocations), a missing `--harness`/`--agent` is inferred from the
    /// environment and from the single active agent session in this worktree, so shell
    /// calls like `parley with-lock` act as the agent that ran them instead of spawning
    /// an `other-*` ghost session. MCP keeps this off: the client identifies itself.
    pub infer_identity: bool,
    /// The Claude Code window this call comes from, if known.
    pub window: Option<Window>,
}

pub const SCHEMA_VERSION: u32 = 2;
pub const SWEEP_RULES_VERSION: u32 = 2;

/// Returns the current Parley build identifier (`<pkg_version> (<sha>[-dirty])`),
/// honoring `PARLEY_BUILD_ID` when set.
pub fn build_version() -> String {
    std::env::var("PARLEY_BUILD_ID")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| env!("PARLEY_BUILD_VERSION").to_string())
}

/// Monotonic sortable rank for comparing builds during mixed-version checks.
/// Honors `PARLEY_BUILD_RANK` when set; otherwise encodes schema, semver, and binary mtime.
pub fn build_rank() -> String {
    if let Ok(over) = std::env::var("PARLEY_BUILD_RANK") {
        let trimmed = over.trim();
        if !trimmed.is_empty() {
            return trimmed.to_string();
        }
    }
    let major: u32 = env!("CARGO_PKG_VERSION_MAJOR").parse().unwrap_or(0);
    let minor: u32 = env!("CARGO_PKG_VERSION_MINOR").parse().unwrap_or(0);
    let patch: u32 = env!("CARGO_PKG_VERSION_PATCH").parse().unwrap_or(0);
    let mtime_secs: u64 = std::env::current_exe()
        .ok()
        .and_then(|p| std::fs::metadata(p).ok())
        .and_then(|m| m.modified().ok())
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_secs())
        .unwrap_or(0);
    format!("{SCHEMA_VERSION:04}.{major:04}.{minor:04}.{patch:04}.{mtime_secs:012}")
}

fn session_builds_and_mixed_warning(
    current_build: &str,
    sessions: &[Session],
) -> (BTreeMap<String, Vec<String>>, Option<String>) {
    let mut by_build: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for s in sessions {
        if s.status != "active" && s.status != "stale" {
            continue;
        }
        if let Some(ref b) = s.build_id {
            by_build
                .entry(b.clone())
                .or_default()
                .push(s.agent_id.clone());
        }
    }
    let has_foreign = by_build.keys().any(|b| b != current_build);
    let warning = if by_build.len() > 1 || has_foreign {
        let parts: Vec<String> = by_build
            .iter()
            .map(|(b, agents)| format!("{b}: [{}]", agents.join(", ")))
            .collect();
        Some(format!(
            "mixed parley builds detected (current: {current_build}; live sessions: {})",
            parts.join("; ")
        ))
    } else {
        None
    };
    (by_build, warning)
}

#[derive(Debug, Clone, Serialize)]
pub struct StatusReport {
    pub project_id: String,
    pub build_version: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub schema_version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mixed_builds_warning: Option<String>,
    pub store_dir: String,
    pub journal_mode: String,
    pub repo_root: Option<String>,
    pub branch: Option<String>,
    pub latest_seq: i64,
    pub sessions: Vec<Session>,
    pub claims: Vec<crate::model::Claim>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub resource_queues: Vec<ResourceQueueEntry>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub shared_resources: Vec<SharedResourceSummary>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub holds: Vec<Hold>,
    pub tasks: Vec<Task>,
    pub facts: Vec<Fact>,
    pub proposals: Vec<Proposal>,
    pub handoffs: Vec<Handoff>,
    pub recent_messages: Vec<Message>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub recent_actions: Vec<ActionRecord>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub mcp_servers: Vec<McpServerRecord>,
    pub telemetry: crate::telemetry::TelemetrySummary,
}

#[derive(Debug, Clone, Serialize)]
pub struct WatchSnapshot {
    pub project_id: String,
    pub build_version: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mixed_builds_warning: Option<String>,
    pub store_dir: String,
    pub repo_root: Option<String>,
    pub branch: Option<String>,
    pub latest_seq: i64,
    pub sessions: Vec<Session>,
    pub claims: Vec<crate::model::Claim>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub resource_queues: Vec<ResourceQueueEntry>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub shared_resources: Vec<SharedResourceSummary>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub holds: Vec<Hold>,
    pub tasks: Vec<Task>,
    pub board: BoardReport,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub task_notes: BTreeMap<String, Vec<TaskNote>>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub recent_actions: Vec<ActionRecord>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub mcp_servers: Vec<McpServerRecord>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub missing_claude_hooks: Vec<String>,
    pub facts: Vec<Fact>,
    pub proposals: Vec<Proposal>,
    pub handoffs: Vec<Handoff>,
    pub messages: Vec<Message>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub open_questions: Vec<Message>,
    pub recent_events: Vec<Event>,
    pub cursors: BTreeMap<String, i64>,
    #[serde(default)]
    pub unread_counts: BTreeMap<String, usize>,
    pub dirty_files: Vec<String>,
    pub telemetry: crate::telemetry::TelemetrySummary,
}

#[derive(Debug, Clone, Serialize)]
pub struct DoctorReport {
    pub ok: bool,
    pub project_id: String,
    pub build_version: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub schema_version: Option<String>,
    pub store_sweep_version: u32,
    pub compiled_sweep_version: u32,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub session_builds: BTreeMap<String, Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mixed_builds_warning: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub outdated_mcp_servers: Vec<McpServerRecord>,
    pub store_dir: String,
    pub db_path: String,
    pub journal_mode: String,
    pub git_detected: bool,
    pub repo_root: Option<String>,
    pub common_dir: Option<String>,
    pub branch: Option<String>,
    pub durable_dir_exists: bool,
    pub mcp_json_exists: bool,
    pub agents_md_managed: bool,
    /// Whether parley is switched on here, and by what (`init::Enablement::reason`).
    pub enabled: bool,
    pub enabled_reason: String,
    /// `"advisory"` or `"strict"`
    pub claim_mode: String,
    /// The user's and the repository's hooks together.
    pub claude_hooks_configured: bool,
    /// Hooks in `~/.claude/settings.json` (`claude_hooks::HookStatus::status`).
    pub home_claude_hooks: String,
    /// Hooks in the repository's `.claude/`.
    pub repo_claude_hooks: String,
    /// What Claude Code does with an edit when the edit hook can't start, crashes or takes too
    /// long: `"block"` or `"continue"`
    pub edit_hook_on_failure: String,
    /// The git pre-commit check (`git_hook::status`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub git_check: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub config_warnings: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub missing_claude_hooks: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hooks_warning: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub orphan_pending_handoffs: Vec<Handoff>,
    /// Why the store can't be used, when it can't.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub store_error: Option<String>,
    /// A `.parley/local` store in a git repository, where parley doesn't look.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unused_store_dir: Option<String>,
}

impl DoctorReport {
    /// The report for a project whose store can't be opened because of `err`.
    pub fn for_unusable_store(cwd: &Path, store_dir: &Path, err: &AppError) -> Self {
        let cwd = std::fs::canonicalize(cwd).unwrap_or_else(|_| cwd.to_path_buf());
        let git = detect_git_context(&cwd);
        let root = git.as_ref().map_or(cwd.as_path(), |g| &g.repo_root);
        let config = Config::load(root, git.as_ref()).unwrap_or_default();
        let project_id = derive_project_id(&config, git.as_ref(), root);
        Self {
            store_error: Some(err.to_string()),
            ..Self::without_store(&cwd, git.as_ref(), store_dir, project_id, &config)
        }
    }

    /// Everything that can be said without reading the store.
    fn without_store(
        cwd: &Path,
        git: Option<&GitContext>,
        store_dir: &Path,
        project_id: String,
        config: &Config,
    ) -> Self {
        let root = git.map_or(cwd, |g| &g.repo_root);
        let hooks = ClaudeHooksAudit::of(root);
        // A store picked with `--store` has its own on/off marker.
        let picked = config.shared_store.is_none().then_some(store_dir);
        let enablement = crate::init::resolve_enablement(cwd, git, picked).ok();
        let folder_store = root.join(".parley").join("local");
        let same_dir = |a: &Path, b: &Path| matches!((std::fs::canonicalize(a), std::fs::canonicalize(b)), (Ok(a), Ok(b)) if a == b);
        let has_unused_store = git.is_some()
            && folder_store.join("state.db").is_file()
            && !same_dir(&folder_store, store_dir);
        Self {
            ok: false,
            project_id,
            build_version: build_version(),
            schema_version: None,
            store_sweep_version: 0,
            compiled_sweep_version: SWEEP_RULES_VERSION,
            session_builds: BTreeMap::new(),
            mixed_builds_warning: None,
            outdated_mcp_servers: Vec::new(),
            store_dir: store_dir.to_string_lossy().into_owned(),
            db_path: store_dir.join("state.db").to_string_lossy().into_owned(),
            journal_mode: "-".to_string(),
            git_detected: git.is_some(),
            repo_root: git.map(|g| g.repo_root.to_string_lossy().into_owned()),
            common_dir: git.map(|g| g.common_dir.to_string_lossy().into_owned()),
            branch: git.and_then(|g| g.branch.clone()),
            durable_dir_exists: root.join(".parley").is_dir(),
            mcp_json_exists: root.join(".mcp.json").is_file(),
            agents_md_managed: std::fs::read_to_string(root.join("AGENTS.md"))
                .map(|s| s.contains("<!-- parley:start -->"))
                .unwrap_or(false),
            enabled: enablement.as_ref().is_some_and(|e| e.enabled),
            enabled_reason: enablement.map_or_else(|| "none".to_string(), |e| e.reason),
            claim_mode: if config.claims.is_strict() {
                "strict"
            } else {
                "advisory"
            }
            .to_string(),
            claude_hooks_configured: hooks.together.missing.is_empty(),
            home_claude_hooks: hooks.home.to_string(),
            repo_claude_hooks: hooks.repo.to_string(),
            edit_hook_on_failure: if hooks.blocks_on_failure {
                "block"
            } else {
                "continue"
            }
            .to_string(),
            git_check: git.map(|g| crate::git_hook::status(g).to_string()),
            config_warnings: config.warnings.clone(),
            hooks_warning: hooks.warning(),
            missing_claude_hooks: hooks.missing(),
            orphan_pending_handoffs: Vec::new(),
            store_error: None,
            unused_store_dir: has_unused_store.then(|| folder_store.to_string_lossy().into_owned()),
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct UpgradeSessionStatus {
    pub agent_id: String,
    pub harness: String,
    pub state: String,
    pub status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_seen_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub build_id: Option<String>,
    pub build_display: String,
    pub up_to_date: bool,
    #[serde(default)]
    pub notify_eligible: bool,
}

#[derive(Debug, Clone, Default)]
pub struct UpgradeOptions {
    pub notify: bool,
    pub dry_run: bool,
    pub yes: bool,
    pub limit: Option<usize>,
    pub since: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct UpgradeReport {
    pub ok: bool,
    pub current_build: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub schema_version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub latest_build: Option<String>,
    pub store_sweep_version: u32,
    pub compiled_sweep_version: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub since: Option<String>,
    pub up_to_date_sessions: Vec<UpgradeSessionStatus>,
    pub outdated_sessions: Vec<UpgradeSessionStatus>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub mcp_servers: Vec<McpServerRecord>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub untracked_mcp_servers: Vec<crate::util::UntrackedMcpProcess>,
    #[serde(default)]
    pub dry_run: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub planned_notifications: Vec<String>,
    pub notified: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub notified_agents: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub missing_claude_hooks: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hooks_warning: Option<String>,
}

/// The canonical folder of a call and what git says about it. Asking git starts at least one
/// process, so a caller that needs the answer itself hands it on to the engine.
pub(crate) fn locate(cwd: &Path) -> (PathBuf, Option<GitContext>) {
    let cwd_abs = std::fs::canonicalize(cwd).unwrap_or_else(|_| cwd.to_path_buf());
    let git = detect_git_context(&cwd_abs);
    (cwd_abs, git)
}

impl Engine {
    pub fn open(cwd: &Path, store_override: Option<&Path>) -> Result<Self, AppError> {
        let (cwd_abs, git) = locate(cwd);
        Self::open_located(cwd_abs, git, store_override)
    }

    fn open_located(
        cwd_abs: PathBuf,
        git: Option<GitContext>,
        store_override: Option<&Path>,
    ) -> Result<Self, AppError> {
        let root = git.as_ref().map_or(cwd_abs.as_path(), |g| &g.repo_root);
        let config = Config::load(root, git.as_ref())?;
        let project_id = derive_project_id(&config, git.as_ref(), root);
        let store_dir = resolve_store_dir(store_override, &cwd_abs, git.as_ref(), &config, None)?;
        let store = Store::open(&store_dir, config.clone())?;
        if store.get_meta("project_id").ok().flatten().as_deref() != Some(project_id.as_str()) {
            let _ = store.set_meta("project_id", &project_id);
        }
        Ok(Self {
            project_id,
            cwd: cwd_abs,
            git,
            config,
            store_dir,
            store,
            infer_identity: false,
            window: None,
        })
    }

    pub fn open_for_cli(cwd: &Path, store_override: Option<&Path>) -> Result<Self, AppError> {
        let (cwd_abs, git) = locate(cwd);
        Self::open_for_cli_located(cwd_abs, git, store_override)
    }

    /// [`Engine::open_for_cli`] with the result of [`locate`]. `None` means that git was asked
    /// and there is no repository, so it is not asked again.
    pub(crate) fn open_for_cli_located(
        cwd_abs: PathBuf,
        git: Option<GitContext>,
        store_override: Option<&Path>,
    ) -> Result<Self, AppError> {
        let mut engine = Self::open_located(cwd_abs, git, store_override)?;
        engine.infer_identity = true;
        engine.window = Window::from_env();
        Ok(engine)
    }

    pub fn repo_root(&self) -> Option<&Path> {
        self.git.as_ref().map(|g| g.repo_root.as_path())
    }

    pub fn durable_root(&self) -> &Path {
        self.repo_root().unwrap_or(&self.cwd)
    }

    pub fn worktree_str(&self) -> String {
        self.git
            .as_ref()
            .map(|g| g.worktree_root.to_string_lossy().into_owned())
            .unwrap_or_else(|| self.cwd.to_string_lossy().into_owned())
    }

    pub fn branch(&self) -> Option<String> {
        self.git.as_ref().and_then(|g| g.branch.clone())
    }

    pub fn resolve_agent(
        &self,
        explicit: Option<&str>,
        harness: Option<&str>,
    ) -> Result<String, AppError> {
        Ok(self.identity(explicit, harness)?.0)
    }

    fn worktree_path(&self) -> &Path {
        self.git
            .as_ref()
            .map(|g| g.worktree_root.as_path())
            .unwrap_or(&self.cwd)
    }

    /// Resolves `(agent_id, normalized_harness)` for a call. See [`Engine::infer_identity`].
    pub fn identity(
        &self,
        explicit: Option<&str>,
        harness: Option<&str>,
    ) -> Result<(String, String), AppError> {
        let explicit = explicit.map(str::trim).filter(|s| !s.is_empty());
        let env_agent = std::env::var("PARLEY_AGENT_ID")
            .ok()
            .filter(|s| !s.trim().is_empty());
        if self.infer_identity && explicit.is_none() && env_agent.is_none() && harness.is_none() {
            let detected = detect_harness_from_env();
            if let Some(id) = self.window_agent(detected.as_deref())? {
                return Ok((id, "claude-code".to_string()));
            }
            if let Some(sess) = self.sole_worktree_session(detected.as_deref())? {
                return Ok((sess.agent_id, sess.harness));
            }
            let h = detected.unwrap_or_else(|| normalize_harness(None));
            let id = resolve_agent_id(None, &h, self.worktree_path(), &self.store_dir)?;
            if h == "other" {
                if let Some(sess) = self.store.get_session(&id)? {
                    if sess.harness != "other" {
                        return Ok((id, sess.harness));
                    }
                }
            }
            return Ok((id, h));
        }
        let mut h = match harness {
            Some(raw) => normalize_harness(Some(raw)),
            None => detect_harness_from_env().unwrap_or_else(|| normalize_harness(None)),
        };
        let own_window = if explicit.is_none() && env_agent.is_none() {
            self.window_agent(Some(&h))?
        } else {
            None
        };
        let id = match own_window {
            Some(id) => id,
            None => resolve_agent_id(explicit, &h, self.worktree_path(), &self.store_dir)?,
        };
        if harness.is_none() {
            if let Some(sess) = self.store.get_session(&id)? {
                if sess.harness != "other" {
                    h = sess.harness;
                }
            }
        }
        Ok((id, h))
    }

    /// The agent id of the window this call comes from, when the call is Claude Code's own.
    fn window_agent(&self, harness: Option<&str>) -> Result<Option<String>, AppError> {
        let (Some("claude-code"), Some(window)) = (harness, &self.window) else {
            return Ok(None);
        };
        let scope = identity_scope("claude-code", self.worktree_path());
        let base = || resolve_agent_id(None, "claude-code", self.worktree_path(), &self.store_dir);
        self.store.agent_for_window(&scope, window, base).map(Some)
    }

    /// A window that joins under a name of its own is that agent in later calls too.
    fn assign_window(
        &self,
        explicit: Option<&str>,
        harness: &str,
        parent: Option<&str>,
    ) -> Result<(), AppError> {
        let explicit = explicit.map(str::trim).filter(|s| !s.is_empty());
        let (Some(agent), None, "claude-code", Some(window)) =
            (explicit, parent, harness, &self.window)
        else {
            return Ok(());
        };
        let scope = identity_scope("claude-code", self.worktree_path());
        self.store.assign_window(&scope, window, agent)
    }

    /// The single active agent session registered in this worktree (optionally for one
    /// harness). `other`/`human` sessions are ignored; ambiguity returns `None`.
    fn sole_worktree_session(&self, harness: Option<&str>) -> Result<Option<Session>, AppError> {
        let wt = self.worktree_str();
        let mut candidates: Vec<Session> = self
            .store
            .list_sessions(false)?
            .into_iter()
            .filter(|s| s.status == "active" && s.worktree == wt)
            .filter(|s| s.harness != "other" && s.harness != "human")
            .filter(|s| harness.is_none_or(|h| s.harness == h))
            .collect();
        if candidates.len() == 1 {
            Ok(candidates.pop())
        } else {
            Ok(None)
        }
    }

    /// Whether [`Self::identity`] can only assume who is calling: nothing names the caller, so
    /// it takes the one agent that is active in this folder. A person at the same keyboard
    /// looks just like that agent.
    pub(crate) fn identity_is_assumed(
        &self,
        explicit: Option<&str>,
        harness: Option<&str>,
    ) -> bool {
        self.infer_identity
            && harness.is_none()
            && explicit.is_none_or(|s| s.trim().is_empty())
            && !std::env::var("PARLEY_AGENT_ID").is_ok_and(|s| !s.trim().is_empty())
            && detect_harness_from_env().is_none()
            && matches!(self.sole_worktree_session(None), Ok(Some(_)))
    }

    /// Registers (or quietly renews) the caller's session on any write, so an agent
    /// that only records facts/tasks/messages is still visible to peers.
    fn touch_session(&self, agent_id: &str, harness: &str) -> Result<(), AppError> {
        let wt = self.worktree_str();
        let branch = self.branch();
        if self
            .store
            .renew_session_quiet(agent_id, &wt, branch.as_deref())?
        {
            return Ok(());
        }
        self.store.upsert_session(
            agent_id,
            harness,
            None,
            &wt,
            branch.as_deref(),
            None,
            None,
            None,
            None,
            true,
            None,
        )?;
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    pub fn brief(
        &self,
        agent_override: Option<&str>,
        harness: Option<&str>,
        model: Option<String>,
        task_id: Option<String>,
        summary: Option<String>,
        parent_agent_id: Option<String>,
        scope: Vec<String>,
        mode: String,
        since_seq: Option<i64>,
        max_tokens: Option<usize>,
        ack: bool,
    ) -> Result<BriefResponse, AppError> {
        self.brief_with_meta(
            agent_override,
            harness,
            model,
            task_id,
            summary,
            parent_agent_id,
            scope,
            mode,
            since_seq,
            max_tokens,
            ack,
            None,
            false,
        )
        .map(|(resp, _)| resp)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn brief_with_meta(
        &self,
        agent_override: Option<&str>,
        harness: Option<&str>,
        model: Option<String>,
        task_id: Option<String>,
        summary: Option<String>,
        parent_agent_id: Option<String>,
        scope: Vec<String>,
        mode: String,
        since_seq: Option<i64>,
        max_tokens: Option<usize>,
        ack: bool,
        replaces: Option<String>,
        allow_secret_like: bool,
    ) -> Result<(BriefResponse, BriefTelemetryMeta), AppError> {
        let summary = self.guard("summary", summary, allow_secret_like)?;
        let (agent_id, norm_h) = self.identity(agent_override, harness)?;
        self.assign_window(agent_override, &norm_h, parent_agent_id.as_deref())?;
        let res = build_brief_with_meta(
            &self.store,
            &self.config,
            self.git.as_ref(),
            &self.cwd,
            BriefRequest {
                project_id: self.project_id.clone(),
                agent_id,
                harness: norm_h,
                model,
                worktree: self.worktree_str(),
                branch: self.branch(),
                task_id,
                summary,
                parent_agent_id,
                scope,
                mode,
                since_seq,
                max_tokens,
                ack,
                replaces,
            },
        )?;
        self.touch_registry();
        Ok(res)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn join(
        &self,
        agent_override: Option<&str>,
        harness: Option<&str>,
        model: Option<&str>,
        task_id: Option<&str>,
        summary: Option<&str>,
        parent_agent_id: Option<&str>,
        ttl_seconds: Option<i64>,
        observer: bool,
        allow_secret_like: bool,
    ) -> Result<Session, AppError> {
        let summary = self.guard("summary", summary.map(str::to_string), allow_secret_like)?;
        let (agent_id, norm_h) = self.identity(agent_override, harness)?;
        self.assign_window(agent_override, &norm_h, parent_agent_id)?;
        let sess = self.store.upsert_session(
            &agent_id,
            &norm_h,
            model,
            &self.worktree_str(),
            self.branch().as_deref(),
            task_id,
            summary.as_deref(),
            parent_agent_id,
            ttl_seconds,
            true,
            Some(observer),
        )?;
        self.touch_registry();
        Ok(sess)
    }

    pub fn replace_agent(
        &self,
        agent_override: Option<&str>,
        harness: Option<&str>,
        old_agent_id: &str,
    ) -> Result<crate::model::ReplaceResult, AppError> {
        let (agent_id, norm_h) = self.identity(agent_override, harness)?;
        self.touch_session(&agent_id, &norm_h)?;
        let res = self.store.replace_agent(&agent_id, old_agent_id)?;
        self.touch_registry();
        Ok(res)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn claim_full(
        &self,
        agent_override: Option<&str>,
        harness: Option<&str>,
        globs: Vec<String>,
        mode: String,
        intent: Option<String>,
        ttl_seconds: Option<i64>,
        force: bool,
        reason: Option<String>,
        strict: bool,
        check_only: bool,
        held_by: Option<String>,
    ) -> Result<ClaimAcquireResult, AppError> {
        self.claim_with_options(
            agent_override,
            harness,
            globs,
            mode,
            None,
            intent,
            ttl_seconds,
            force,
            reason,
            strict,
            check_only,
            held_by,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn claim_with_options(
        &self,
        agent_override: Option<&str>,
        harness: Option<&str>,
        globs: Vec<String>,
        mode: String,
        capacity: Option<u32>,
        intent: Option<String>,
        ttl_seconds: Option<i64>,
        force: bool,
        reason: Option<String>,
        strict: bool,
        check_only: bool,
        held_by: Option<String>,
    ) -> Result<ClaimAcquireResult, AppError> {
        self.claim_with_hold_override(
            agent_override,
            harness,
            globs,
            mode,
            capacity,
            intent,
            ttl_seconds,
            force,
            reason,
            strict,
            check_only,
            held_by,
            false,
            false,
            false,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn claim_with_hold_override(
        &self,
        agent_override: Option<&str>,
        harness: Option<&str>,
        globs: Vec<String>,
        mode: String,
        capacity: Option<u32>,
        intent: Option<String>,
        ttl_seconds: Option<i64>,
        force: bool,
        reason: Option<String>,
        strict: bool,
        check_only: bool,
        held_by: Option<String>,
        override_hold: bool,
        ack_expired: bool,
        allow_secret_like: bool,
    ) -> Result<ClaimAcquireResult, AppError> {
        let intent = self.guard("intent", intent, allow_secret_like)?;
        let reason = self.guard("reason", reason, allow_secret_like)?;
        let (agent_id, norm_h) = self.identity(agent_override, harness)?;
        if !self.config.shared_resources.is_empty() {
            let mut norm_targets = Vec::with_capacity(globs.len());
            for g in &globs {
                norm_targets.push(crate::util::normalize_claim_target(g, self.repo_root())?);
            }
            let mut shared_targets = Vec::new();
            let mut local_targets = Vec::new();
            for target in &norm_targets {
                if self.config.shared_resources.contains_key(target) {
                    if !shared_targets.contains(target) {
                        shared_targets.push(target.clone());
                    }
                } else {
                    local_targets.push(target);
                }
            }
            if !shared_targets.is_empty() {
                if !local_targets.is_empty() || shared_targets.len() > 1 {
                    return Err(AppError::InvalidInput(
                        "configured `[shared_resources]` targets must be claimed individually without mixing local paths or multiple shared pools"
                            .to_string(),
                    ));
                }
                let res_name = &shared_targets[0];
                let cfg = &self.config.shared_resources[res_name];
                if !check_only {
                    self.touch_session(&agent_id, &norm_h)?;
                }
                let res = crate::shared_pool::acquire(SharedAcquireRequest {
                    resource: res_name,
                    cfg,
                    base_dir: self.durable_root(),
                    project_id: &self.project_id,
                    agent_id: &agent_id,
                    intent: intent.as_deref(),
                    explicit_capacity: capacity,
                    ttl_seconds: ttl_seconds.unwrap_or(self.config.leases.claim_ttl_seconds),
                    strict,
                    force,
                    check_only,
                })?;
                if !check_only {
                    self.touch_registry();
                }
                return Ok(res);
            }
        }
        if !check_only {
            self.touch_session(&agent_id, &norm_h)?;
        }
        let res = self.store.acquire_claim(
            ClaimAcquireRequest {
                agent_id,
                worktree: self.worktree_str(),
                globs,
                mode,
                capacity,
                intent,
                ttl_seconds,
                force,
                reason,
                strict,
                check_only,
                held_by,
                override_hold,
                ack_expired,
            },
            self.repo_root(),
        )?;
        if !check_only {
            self.touch_registry();
        }
        Ok(res)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn claim_with_held_by(
        &self,
        agent_override: Option<&str>,
        harness: Option<&str>,
        globs: Vec<String>,
        mode: String,
        intent: Option<String>,
        ttl_seconds: Option<i64>,
        force: bool,
        strict: bool,
        check_only: bool,
        held_by: Option<String>,
    ) -> Result<ClaimAcquireResult, AppError> {
        self.claim_full(
            agent_override,
            harness,
            globs,
            mode,
            intent,
            ttl_seconds,
            force,
            None,
            strict,
            check_only,
            held_by,
        )
    }

    pub fn request_claim_release(
        &self,
        agent_override: Option<&str>,
        harness: Option<&str>,
        claim_id: &str,
        globs: Vec<String>,
        reason: &str,
        timeout_seconds: Option<i64>,
    ) -> Result<ClaimReleaseRequest, AppError> {
        let (agent_id, norm_h) = self.identity(agent_override, harness)?;
        self.touch_session(&agent_id, &norm_h)?;
        let req = self.store.request_claim_release(
            &agent_id,
            claim_id,
            globs,
            reason,
            timeout_seconds,
            self.repo_root(),
        )?;
        self.touch_registry();
        Ok(req)
    }

    pub fn release_claim_part(
        &self,
        agent_override: Option<&str>,
        harness: Option<&str>,
        claim_id: &str,
        globs: Vec<String>,
    ) -> Result<Claim, AppError> {
        let (agent_id, norm_h) = self.identity(agent_override, harness)?;
        self.touch_session(&agent_id, &norm_h)?;
        let claim = self
            .store
            .release_claim_part(&agent_id, claim_id, globs, self.repo_root())?;
        self.touch_registry();
        Ok(claim)
    }

    pub fn accept_claim_release(
        &self,
        agent_override: Option<&str>,
        harness: Option<&str>,
        req_id: &str,
    ) -> Result<(ClaimReleaseRequest, Claim), AppError> {
        let (agent_id, norm_h) = self.identity(agent_override, harness)?;
        self.touch_session(&agent_id, &norm_h)?;
        let res = self
            .store
            .accept_claim_release(&agent_id, req_id, self.repo_root())?;
        self.touch_registry();
        Ok(res)
    }

    pub fn decline_claim_release(
        &self,
        agent_override: Option<&str>,
        harness: Option<&str>,
        req_id: &str,
        reason: Option<&str>,
    ) -> Result<ClaimReleaseRequest, AppError> {
        let (agent_id, norm_h) = self.identity(agent_override, harness)?;
        self.touch_session(&agent_id, &norm_h)?;
        let res = self
            .store
            .decline_claim_release(&agent_id, req_id, reason)?;
        self.touch_registry();
        Ok(res)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn claim(
        &self,
        agent_override: Option<&str>,
        harness: Option<&str>,
        globs: Vec<String>,
        mode: String,
        intent: Option<String>,
        ttl_seconds: Option<i64>,
        force: bool,
        strict: bool,
        check_only: bool,
    ) -> Result<ClaimAcquireResult, AppError> {
        self.claim_with_held_by(
            agent_override,
            harness,
            globs,
            mode,
            intent,
            ttl_seconds,
            force,
            strict,
            check_only,
            None,
        )
    }

    /// Gives up targets or claims named by id, in this repository and in shared pools.
    pub fn release(
        &self,
        agent_override: Option<&str>,
        harness: Option<&str>,
        targets: Option<Vec<String>>,
        release_all: bool,
    ) -> Result<ReleaseReport, AppError> {
        let (agent_id, _) = self.identity(agent_override, harness)?;
        let mut report = ReleaseReport::default();
        let mut shared_targets = Vec::new();
        let mut local_targets = Vec::new();
        if release_all {
            shared_targets.extend(self.config.shared_resources.keys().cloned());
        } else {
            for t in targets.unwrap_or_default() {
                if self.is_claim_id(&t)? {
                    report
                        .released_ids
                        .extend(self.release_claim(agent_override, harness, &t)?);
                    continue;
                }
                let norm = crate::util::normalize_claim_target(&t, self.repo_root())?;
                if !self.config.shared_resources.contains_key(&norm) {
                    local_targets.push(t);
                } else if !shared_targets.contains(&norm) {
                    shared_targets.push(norm);
                }
            }
        }
        if release_all || !local_targets.is_empty() {
            let local = self.store.release_claims(
                &agent_id,
                Some(&local_targets),
                release_all,
                self.repo_root(),
            )?;
            report.released_ids.extend(local.released_ids);
            report.partly_released = local.partly_released;
        }
        for res in &shared_targets {
            report
                .released_ids
                .extend(crate::shared_pool::release_by_resource(
                    res,
                    &self.config.shared_resources[res],
                    self.durable_root(),
                    &self.project_id,
                    &agent_id,
                )?);
        }
        Ok(report)
    }

    /// Whether `target` names a claim and not a file: it has the form of a claim id, and no
    /// file of the repository has that name.
    fn is_claim_id(&self, target: &str) -> Result<bool, AppError> {
        if ulid::Ulid::from_string(target).is_err() {
            return Ok(false);
        }
        Ok(self.store.get_claim(target)?.is_some()
            || !self.repo_root().is_some_and(|r| r.join(target).exists()))
    }

    /// Releases one claim of the caller by id, leaving its other claims alone.
    pub fn release_claim(
        &self,
        agent_override: Option<&str>,
        harness: Option<&str>,
        claim_id: &str,
    ) -> Result<Vec<String>, AppError> {
        let (agent_id, _) = self.identity(agent_override, harness)?;
        if self.store.get_claim(claim_id)?.is_some() {
            return self.store.release_claim_by_id(&agent_id, claim_id);
        }
        for (res, cfg) in &self.config.shared_resources {
            let released = crate::shared_pool::release_by_id(
                res,
                cfg,
                self.durable_root(),
                &self.project_id,
                &agent_id,
                claim_id,
            )?;
            if !released.is_empty() {
                return Ok(released);
            }
        }
        // Not known anywhere; the store words the error.
        self.store.release_claim_by_id(&agent_id, claim_id)
    }

    pub fn upsert_task_req(
        &self,
        agent_override: Option<&str>,
        harness: Option<&str>,
        mut req: TaskUpsertRequest,
    ) -> Result<Task, AppError> {
        let (agent_id, norm_h) = self.identity(agent_override, harness)?;
        self.touch_session(&agent_id, &norm_h)?;
        req.updated_by = agent_id;
        // A refused file must not leave the record behind.
        let task = self.store.in_write_tx(|| {
            let mut task = self.store.upsert_task(req, self.repo_root())?;
            if task.durable {
                let root = self.durable_root();
                let written = durable::write_durable_task(&self.store, root, &task, &self.config)?;
                task.durable_path = Some(written.to_string_lossy().into_owned());
            }
            Ok(task)
        })?;
        self.touch_registry();
        Ok(task)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn upsert_task(
        &self,
        agent_override: Option<&str>,
        harness: Option<&str>,
        id: Option<String>,
        kind: Option<String>,
        title: Option<String>,
        status: Option<String>,
        owner: Option<String>,
        scope: Option<Vec<String>>,
        repro_cmd: Option<String>,
        depends_on: Option<Vec<String>>,
        acceptance: Option<String>,
        doc_refs: Option<Vec<String>>,
        durable: Option<bool>,
        allow_secret_like: bool,
    ) -> Result<Task, AppError> {
        self.upsert_task_req(
            agent_override,
            harness,
            TaskUpsertRequest {
                id,
                kind,
                title,
                status,
                owner,
                scope,
                repro_cmd,
                depends_on,
                acceptance,
                doc_refs,
                durable,
                allow_secret_like,
                ..Default::default()
            },
        )
    }

    pub fn sync_tasks_github(
        &self,
        agent_override: Option<&str>,
        harness: Option<&str>,
        task_id: Option<&str>,
        dry_run: bool,
    ) -> Result<TaskSyncReport, AppError> {
        let (agent_id, norm_h) = self.identity(agent_override, harness)?;
        if !dry_run {
            self.touch_session(&agent_id, &norm_h)?;
        }
        let gh_bin = std::env::var("PARLEY_GH_BIN")
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "gh".to_string());

        let candidates: Vec<Task> = if let Some(tid) = task_id {
            let t = self
                .store
                .get_task(tid)?
                .ok_or_else(|| AppError::InvalidInput(format!("unknown task `{tid}`")))?;
            vec![t]
        } else {
            self.store
                .list_tasks(true)?
                .into_iter()
                .filter(|t| {
                    t.url
                        .as_deref()
                        .is_some_and(|u| u.contains("github.com/") && u.contains("/pull/"))
                })
                .collect()
        };

        let mut items = Vec::new();
        let mut synced = 0usize;
        for t in candidates {
            let Some(ref url) = t.url else {
                if task_id.is_some() {
                    return Err(AppError::InvalidInput(format!(
                        "task `{}` has no `--url` to sync from GitHub",
                        t.id
                    )));
                }
                continue;
            };
            let output = std::process::Command::new(&gh_bin)
                .args([
                    "pr",
                    "view",
                    url,
                    "--json",
                    "state,headRefName,baseRefName,reviewDecision,reviewRequests,statusCheckRollup",
                ])
                .current_dir(&self.cwd)
                .output()
                .map_err(|e| {
                    AppError::InvalidInput(format!(
                        "failed to invoke `{gh_bin}` for `{}`: {e}",
                        t.id
                    ))
                })?;
            if !output.status.success() {
                let stderr = String::from_utf8_lossy(&output.stderr);
                return Err(AppError::InvalidInput(format!(
                    "`{gh_bin} pr view {url}` failed: {}",
                    stderr.trim()
                )));
            }
            let pr: serde_json::Value = serde_json::from_slice(&output.stdout).map_err(|e| {
                AppError::InvalidInput(format!("invalid JSON from `{gh_bin} pr view`: {e}"))
            })?;

            let head = pr
                .get("headRefName")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string);
            let base = pr
                .get("baseRefName")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string);
            let review = pr
                .get("reviewDecision")
                .and_then(|v| v.as_str())
                .map(|s| s.trim().to_ascii_lowercase())
                .filter(|s| !s.is_empty());
            let reviewers = extract_pr_reviewers(&pr);
            let ci = summarize_status_rollup(pr.get("statusCheckRollup"));
            let pr_state = pr
                .get("state")
                .and_then(|v| v.as_str())
                .unwrap_or("OPEN")
                .to_ascii_uppercase();
            let next_status = match pr_state.as_str() {
                "MERGED" => "done".to_string(),
                "CLOSED" => "cancelled".to_string(),
                "OPEN" if t.status == "done" || t.status == "cancelled" => "open".to_string(),
                _ => t.status.clone(),
            };
            let observed_at = crate::util::fmt_ts(crate::util::now_utc());

            if !dry_run {
                let updated = self.store.upsert_task(
                    TaskUpsertRequest {
                        id: Some(t.id.clone()),
                        status: Some(next_status.clone()),
                        head: head.clone(),
                        base: base.clone(),
                        ci: ci.clone(),
                        review: review.clone(),
                        reviewers: (!reviewers.is_empty()).then_some(reviewers.clone()),
                        observed_at: Some(observed_at.clone()),
                        updated_by: "system".to_string(),
                        allow_secret_like: true,
                        ..Default::default()
                    },
                    self.repo_root(),
                )?;
                if updated.durable {
                    let root = self.durable_root();
                    let _ = durable::write_durable_task(&self.store, root, &updated, &self.config)?;
                }
                synced += 1;
            }
            items.push(TaskSyncItem {
                id: t.id,
                url: url.clone(),
                status: next_status,
                head,
                base,
                ci,
                review,
                reviewers,
                observed_at,
                updated: !dry_run,
            });
        }

        if !dry_run && synced > 0 {
            self.touch_registry();
        }
        Ok(TaskSyncReport {
            source: "github".to_string(),
            dry_run,
            synced,
            items,
        })
    }

    pub fn batch_upsert_tasks(
        &self,
        agent_override: Option<&str>,
        harness: Option<&str>,
        items: Vec<serde_json::Value>,
    ) -> Result<crate::model::BatchWriteReport, AppError> {
        let (agent_id, norm_h) = self.identity(agent_override, harness)?;
        self.touch_session(&agent_id, &norm_h)?;
        let reqs: Vec<Result<TaskUpsertRequest, AppError>> = items
            .into_iter()
            .map(|v| parse_batch_task_item(&v, &agent_id))
            .collect();
        let root = self.durable_root();
        let (_, report) = self
            .store
            .batch_upsert_tasks(reqs, self.repo_root(), |task| {
                if task.durable {
                    durable::write_durable_task(&self.store, root, task, &self.config)?;
                }
                Ok(())
            })?;
        self.touch_registry();
        Ok(report)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn record_fact(
        &self,
        agent_override: Option<&str>,
        harness: Option<&str>,
        key: String,
        statement: String,
        scope: Vec<String>,
        evidence: Option<crate::model::FactEvidence>,
        doc_refs: Vec<String>,
        pinned: bool,
        durable: bool,
        allow_secret_like: bool,
    ) -> Result<Fact, AppError> {
        let (agent_id, norm_h) = self.identity(agent_override, harness)?;
        self.touch_session(&agent_id, &norm_h)?;
        // A refused file must not leave the record behind.
        self.store.in_write_tx(|| {
            let mut fact = self.store.record_fact(
                FactRecordRequest {
                    id: None,
                    key,
                    statement,
                    scope,
                    evidence,
                    doc_refs,
                    pinned,
                    author: agent_id,
                    durable,
                    created_at: None,
                    allow_secret_like,
                },
                self.repo_root(),
            )?;
            if durable {
                let root = self.durable_root();
                let written = durable::write_durable_fact(&self.store, root, &fact, &self.config)?;
                fact.durable_path = Some(written.to_string_lossy().into_owned());
            }
            Ok(fact)
        })
    }

    pub fn batch_record_facts(
        &self,
        agent_override: Option<&str>,
        harness: Option<&str>,
        items: Vec<serde_json::Value>,
    ) -> Result<crate::model::BatchWriteReport, AppError> {
        let (agent_id, norm_h) = self.identity(agent_override, harness)?;
        self.touch_session(&agent_id, &norm_h)?;
        let reqs: Vec<Result<FactRecordRequest, AppError>> = items
            .into_iter()
            .map(|v| parse_batch_fact_item(&v, &agent_id))
            .collect();
        let root = self.durable_root();
        let (_, report) = self
            .store
            .batch_record_facts(reqs, self.repo_root(), |fact| {
                if fact.durable {
                    durable::write_durable_fact(&self.store, root, fact, &self.config)?;
                }
                Ok(())
            })?;
        self.touch_registry();
        Ok(report)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn send_message(
        &self,
        agent_override: Option<&str>,
        harness: Option<&str>,
        to: Vec<String>,
        kind: String,
        body: String,
        refs: Vec<String>,
        thread_id: Option<String>,
        reply_to: Option<String>,
        allow_secret_like: bool,
    ) -> Result<Message, AppError> {
        self.send_message_with_corrections(
            agent_override,
            harness,
            to,
            kind,
            body,
            refs,
            thread_id,
            reply_to,
            Vec::new(),
            Vec::new(),
            allow_secret_like,
            false,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn send_message_with_corrections(
        &self,
        agent_override: Option<&str>,
        harness: Option<&str>,
        to: Vec<String>,
        kind: String,
        body: String,
        refs: Vec<String>,
        thread_id: Option<String>,
        reply_to: Option<String>,
        corrects: Vec<String>,
        retracts: Vec<String>,
        allow_secret_like: bool,
        allow_unknown_recipient: bool,
    ) -> Result<Message, AppError> {
        let (agent_id, norm_h) = self.identity(agent_override, harness)?;
        self.touch_session(&agent_id, &norm_h)?;
        let to = if to.is_empty() {
            self.recipients_named_in(
                &body,
                &agent_id,
                &corrects,
                &retracts,
                allow_unknown_recipient,
            )?
        } else {
            to
        };
        self.store.send_message(MessageSendRequest {
            from: agent_id,
            to,
            kind,
            body,
            refs,
            thread_id,
            reply_to,
            corrects,
            retracts,
            allow_secret_like,
            allow_unknown_recipient,
        })
    }

    /// Recipients for a message sent without any: the agents its text starts with, plus the
    /// recipients of the messages it corrects or retracts. Empty when the text names nobody.
    fn recipients_named_in(
        &self,
        body: &str,
        from: &str,
        corrects: &[String],
        retracts: &[String],
        allow_unknown: bool,
    ) -> Result<Vec<String>, AppError> {
        let mut to = leading_names(body);
        for name in to.iter().filter(|n| n.starts_with('@')) {
            self.store
                .validate_recipient_agent(name, allow_unknown, crate::util::now_utc())
                .map_err(|e| match e {
                    AppError::InvalidInput(msg) => AppError::InvalidInput(format!(
                        "{msg}. The message starts with `{name}`, which addresses that agent; \
                         to send it to everyone, pass `--to \"#all\"` (MCP: `to: [\"#all\"]`)"
                    )),
                    other => other,
                })?;
        }
        if !to.is_empty() {
            for (targets, verb) in [(corrects, "correct"), (retracts, "retract")] {
                to.extend(self.store.recipients_of_own_messages(targets, from, verb)?);
            }
        }
        Ok(to)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn create_proposal(
        &self,
        agent_override: Option<&str>,
        harness: Option<&str>,
        key: Option<String>,
        title: String,
        body: String,
        scope: Vec<String>,
        doc_refs: Vec<String>,
        max_rounds: Option<u32>,
        durable: bool,
        allow_secret_like: bool,
    ) -> Result<Proposal, AppError> {
        let (agent_id, norm_h) = self.identity(agent_override, harness)?;
        self.touch_session(&agent_id, &norm_h)?;
        // A refused file must not leave the record behind.
        self.store.in_write_tx(|| {
            let mut prop = self.store.create_proposal(
                ProposalCreateRequest {
                    id: None,
                    key,
                    title,
                    body,
                    author: agent_id,
                    thread_id: None,
                    scope,
                    doc_refs,
                    max_rounds,
                    durable,
                    created_at: None,
                    allow_secret_like,
                },
                self.repo_root(),
            )?;
            if durable {
                let root = self.durable_root();
                let written =
                    durable::write_durable_proposal(&self.store, root, &prop, &self.config)?;
                prop.durable_path = Some(written.to_string_lossy().into_owned());
            }
            Ok(prop)
        })
    }

    #[allow(clippy::too_many_arguments)]
    pub fn vote_proposal(
        &self,
        agent_override: Option<&str>,
        harness: Option<&str>,
        proposal_id: String,
        stance: String,
        note: Option<String>,
        escalate: bool,
        ratify: bool,
        allow_secret_like: bool,
    ) -> Result<ProposalVoteOutcome, AppError> {
        let (agent_id, norm_h) = self.identity(agent_override, harness)?;
        self.touch_session(&agent_id, &norm_h)?;
        // A refused file must not leave the record behind.
        self.store.in_write_tx(|| {
            let mut outcome = self.store.vote_proposal(
                ProposalVoteRequest {
                    proposal_id,
                    agent_id,
                    stance,
                    note,
                    escalate,
                    ratify,
                    allow_secret_like,
                },
                self.repo_root(),
            )?;
            if outcome.proposal.durable {
                let root = self.durable_root();
                let prop_path = durable::write_durable_proposal(
                    &self.store,
                    root,
                    &outcome.proposal,
                    &self.config,
                )?;
                outcome.proposal.durable_path = Some(prop_path.to_string_lossy().into_owned());
                if let Some(ref mut f) = outcome.ratified_fact {
                    let fact_path =
                        durable::write_durable_fact(&self.store, root, f, &self.config)?;
                    f.durable_path = Some(fact_path.to_string_lossy().into_owned());
                }
            }
            Ok(outcome)
        })
    }

    #[allow(clippy::too_many_arguments)]
    pub fn wait(
        &self,
        agent_override: Option<&str>,
        harness: Option<&str>,
        thread_id: Option<&str>,
        since_seq: Option<i64>,
        timeout_secs: u64,
        watch_globs: &[String],
        on_handoff: bool,
    ) -> Result<WaitResult, AppError> {
        let (agent_id, _) = self.identity(agent_override, harness)?;
        let seq = match since_seq {
            Some(s) => s,
            None => self.store.latest_seq()?,
        };
        if self.config.shared_resources.is_empty() || watch_globs.is_empty() {
            let res = self.store.wait_for_activity(
                &agent_id,
                thread_id,
                seq,
                timeout_secs,
                watch_globs,
                on_handoff,
                self.repo_root(),
            )?;
            if res.woke_up && !res.messages.is_empty() {
                let delivered_seqs: Vec<i64> = res.messages.iter().map(|m| m.seq).collect();
                let max_returned = *delivered_seqs.iter().max().unwrap_or(&seq);
                self.store
                    .ack_delivered_messages(&agent_id, &delivered_seqs, max_returned)?;
            }
            return Ok(res);
        }

        let mut shared_watch = Vec::new();
        let mut local_watch = Vec::new();
        for g in watch_globs {
            let norm = crate::util::normalize_claim_target(g, self.repo_root())?;
            if let Some(cfg) = self.config.shared_resources.get(&norm) {
                let start_seq =
                    crate::shared_pool::latest_event_seq(&norm, cfg, self.durable_root())?;
                shared_watch.push((norm, cfg, start_seq));
            } else {
                local_watch.push(norm);
            }
        }

        if shared_watch.is_empty() {
            let res = self.store.wait_for_activity(
                &agent_id,
                thread_id,
                seq,
                timeout_secs,
                watch_globs,
                on_handoff,
                self.repo_root(),
            )?;
            if res.woke_up && !res.messages.is_empty() {
                let delivered_seqs: Vec<i64> = res.messages.iter().map(|m| m.seq).collect();
                let max_returned = *delivered_seqs.iter().max().unwrap_or(&seq);
                self.store
                    .ack_delivered_messages(&agent_id, &delivered_seqs, max_returned)?;
            }
            return Ok(res);
        }

        let deadline =
            std::time::Instant::now() + std::time::Duration::from_secs(timeout_secs.max(1));
        let mut renewed_at = None;
        loop {
            self.store
                .renew_waiting_session(&agent_id, &mut renewed_at)?;
            for (res_name, cfg, start_seq) in &shared_watch {
                if crate::shared_pool::poll_wait_wake(
                    res_name,
                    cfg,
                    self.durable_root(),
                    &self.project_id,
                    &agent_id,
                    *start_seq,
                )?
                .is_some()
                {
                    let latest_seq = self.store.latest_seq()?;
                    let proposals = if let Some(tid) = thread_id {
                        self.store
                            .list_proposals(false)?
                            .into_iter()
                            .filter(|p| p.thread_id == tid)
                            .collect()
                    } else {
                        self.store.list_proposals(true)?
                    };
                    let upgrade_notice = self.store.upgrade_notice_for_current_build()?;
                    return Ok(WaitResult {
                        woke_up: true,
                        timed_out: false,
                        since_seq: seq,
                        latest_seq,
                        messages: Vec::new(),
                        proposals,
                        released_claims: vec![res_name.clone()],
                        handoffs: Vec::new(),
                        upgrade_notice,
                    });
                }
            }

            let step = self.store.poll_activity_once(
                &agent_id,
                thread_id,
                seq,
                &local_watch,
                on_handoff,
            )?;
            if let Some(res) = step.ready {
                if res.woke_up && !res.messages.is_empty() {
                    let delivered_seqs: Vec<i64> = res.messages.iter().map(|m| m.seq).collect();
                    let max_returned = *delivered_seqs.iter().max().unwrap_or(&seq);
                    self.store
                        .ack_delivered_messages(&agent_id, &delivered_seqs, max_returned)?;
                }
                return Ok(res);
            }

            if std::time::Instant::now() >= deadline {
                return Ok(WaitResult {
                    woke_up: false,
                    timed_out: true,
                    since_seq: seq,
                    latest_seq: step.latest_seq,
                    messages: Vec::new(),
                    proposals: step.proposals,
                    released_claims: Vec::new(),
                    handoffs: Vec::new(),
                    upgrade_notice: step.upgrade_notice,
                });
            }

            std::thread::sleep(std::time::Duration::from_millis(100));
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn create_handoff(
        &self,
        agent_override: Option<&str>,
        harness: Option<&str>,
        to: Option<String>,
        task_id: Option<String>,
        summary: String,
        changed_files: Vec<String>,
        verified: Vec<crate::model::VerifiedCommand>,
        remaining: Vec<String>,
        risks: Vec<String>,
        durable: bool,
        supersedes: Option<String>,
        allow_secret_like: bool,
        allow_unknown_recipient: bool,
    ) -> Result<Handoff, AppError> {
        let (agent_id, norm_h) = self.identity(agent_override, harness)?;
        self.touch_session(&agent_id, &norm_h)?;
        // A refused file must not leave the record behind.
        self.store.in_write_tx(|| {
            let mut handoff = self.store.create_handoff(
                HandoffCreateRequest {
                    id: None,
                    from: agent_id,
                    to,
                    task_id,
                    branch: self.branch(),
                    summary,
                    changed_files,
                    verified,
                    remaining,
                    risks,
                    durable,
                    supersedes,
                    created_at: None,
                    allow_secret_like,
                    allow_unknown_recipient,
                },
                self.repo_root(),
            )?;
            if durable {
                let root = self.durable_root();
                let written =
                    durable::write_durable_handoff(&self.store, root, &handoff, &self.config)?;
                handoff.durable_path = Some(written.to_string_lossy().into_owned());
            }
            Ok(handoff)
        })
    }

    #[allow(clippy::too_many_arguments)]
    pub fn amend_handoff(
        &self,
        agent_override: Option<&str>,
        harness: Option<&str>,
        handoff_id: &str,
        to: Option<Option<String>>,
        task_id: Option<Option<String>>,
        summary: Option<String>,
        changed_files: Option<Vec<String>>,
        verified: Option<Vec<crate::model::VerifiedCommand>>,
        remaining: Option<Vec<String>>,
        risks: Option<Vec<String>>,
        durable: Option<bool>,
        allow_secret_like: bool,
        allow_unknown_recipient: bool,
    ) -> Result<Handoff, AppError> {
        let (agent_id, norm_h) = self.identity(agent_override, harness)?;
        self.touch_session(&agent_id, &norm_h)?;
        // A refused file must not leave the record behind.
        self.store.in_write_tx(|| {
            let mut h = self.store.amend_handoff(
                store::HandoffAmendRequest {
                    handoff_id: handoff_id.to_string(),
                    agent_id,
                    to,
                    task_id,
                    summary,
                    changed_files,
                    verified,
                    remaining,
                    risks,
                    durable,
                    allow_secret_like,
                    allow_unknown_recipient,
                },
                self.repo_root(),
            )?;
            if h.durable {
                let root = self.durable_root();
                let written = durable::write_durable_handoff(&self.store, root, &h, &self.config)?;
                h.durable_path = Some(written.to_string_lossy().into_owned());
            }
            Ok(h)
        })
    }

    pub fn accept_handoff(
        &self,
        agent_override: Option<&str>,
        harness: Option<&str>,
        handoff_id: &str,
        force: bool,
        reason: Option<&str>,
    ) -> Result<Handoff, AppError> {
        let (agent_id, norm_h) = self.identity(agent_override, harness)?;
        self.touch_session(&agent_id, &norm_h)?;
        // A refused file must not leave the record behind.
        self.store.in_write_tx(|| {
            let mut h = self
                .store
                .accept_handoff(handoff_id, &agent_id, force, reason)?;
            if h.durable {
                let root = self.durable_root();
                let written = durable::write_durable_handoff(&self.store, root, &h, &self.config)?;
                h.durable_path = Some(written.to_string_lossy().into_owned());
            }
            Ok(h)
        })
    }

    pub fn dismiss_handoff(
        &self,
        agent_override: Option<&str>,
        harness: Option<&str>,
        handoff_id: &str,
    ) -> Result<Handoff, AppError> {
        let (agent_id, norm_h) = self.identity(agent_override, harness)?;
        self.touch_session(&agent_id, &norm_h)?;
        // A refused file must not leave the record behind.
        self.store.in_write_tx(|| {
            let mut h = self.store.dismiss_handoff(handoff_id, &agent_id)?;
            if h.durable {
                let root = self.durable_root();
                let written = durable::write_durable_handoff(&self.store, root, &h, &self.config)?;
                h.durable_path = Some(written.to_string_lossy().into_owned());
            }
            Ok(h)
        })
    }

    pub fn inbox_hint(
        &self,
        agent_override: Option<&str>,
        harness: Option<&str>,
    ) -> Result<Option<String>, AppError> {
        let (agent_id, _) = self.identity(agent_override, harness)?;
        self.store.compute_inbox_hint(&agent_id)
    }

    pub fn promote(
        &self,
        agent_override: Option<&str>,
        harness: Option<&str>,
        id: &str,
    ) -> Result<PathBuf, AppError> {
        let (agent_id, norm_h) = self.identity(agent_override, harness)?;
        self.touch_session(&agent_id, &norm_h)?;
        // A refused file must not leave the record behind.
        self.store.in_write_tx(|| {
            let root = self.repo_root().unwrap_or(&self.cwd);
            durable::promote_record(&self.store, root, id, &agent_id, &self.config)
        })
    }

    pub fn ack_messages(
        &self,
        agent_override: Option<&str>,
        harness: Option<&str>,
        seqs: Vec<i64>,
    ) -> Result<(String, Vec<i64>), AppError> {
        let (agent_id, norm_h) = self.identity(agent_override, harness)?;
        self.touch_session(&agent_id, &norm_h)?;
        let acked = self.store.ack_messages(&agent_id, &seqs)?;
        self.touch_registry();
        Ok((agent_id, acked))
    }

    pub fn add_task_note(
        &self,
        agent_override: Option<&str>,
        harness: Option<&str>,
        task_id: &str,
        body: &str,
        allow_secret_like: bool,
    ) -> Result<TaskNote, AppError> {
        let (agent_id, norm_h) = self.identity(agent_override, harness)?;
        self.touch_session(&agent_id, &norm_h)?;
        let note = self
            .store
            .add_task_note(task_id, &agent_id, body, allow_secret_like)?;
        self.touch_registry();
        Ok(note)
    }

    /// Takes in records that came with a commit, so that lists show them in a fresh clone too.
    /// A problem with a record file must not stop the command that wants to show something.
    pub fn read_committed_records(&self) {
        let _ = durable::ingest_durable(&self.store, self.durable_root());
    }

    /// The secret scan for texts that don't have a request type with their own check.
    fn guard(
        &self,
        field: &str,
        text: Option<String>,
        allow_secret_like: bool,
    ) -> Result<Option<String>, AppError> {
        crate::security::guard_opt_text(field, text, &self.config.security, allow_secret_like)
    }

    pub fn board(
        &self,
        owner: Option<&str>,
        include_done: bool,
        since_seq: Option<i64>,
    ) -> Result<BoardReport, AppError> {
        self.board_with_query(owner, include_done, since_seq, false, None)
    }

    pub fn board_with_query(
        &self,
        owner: Option<&str>,
        include_done: bool,
        since_seq: Option<i64>,
        include_unattended_changes: bool,
        limit: Option<usize>,
    ) -> Result<BoardReport, AppError> {
        self.read_committed_records();
        self.store.build_board_with_query(BoardQuery {
            project_id: &self.project_id,
            owner,
            include_done,
            since_seq,
            include_unattended_changes,
            limit,
        })
    }

    pub fn record_action(
        &self,
        agent_override: Option<&str>,
        harness: Option<&str>,
        input: RecordActionInput<'_>,
    ) -> Result<ActionRecordResult, AppError> {
        let (agent_id, norm_h) = self.identity(agent_override, harness)?;
        self.touch_session(&agent_id, &norm_h)?;
        let res = self.store.record_action(ActionRecordRequest {
            kind: input.kind.to_string(),
            target: input.target.to_string(),
            actor: agent_id,
            sha: input.sha.map(ToString::to_string),
            claim_id: input.claim_id.map(ToString::to_string),
            note: input.note.map(ToString::to_string),
            by_request: input.by_request.map(ToString::to_string),
            planned: input.planned,
            allow_secret_like: input.allow_secret_like,
            override_hold: input.override_hold,
        })?;
        self.touch_registry();
        Ok(res)
    }

    pub fn set_hold(
        &self,
        agent_override: Option<&str>,
        harness: Option<&str>,
        target: &str,
        reason: &str,
        until: Option<&str>,
        allow_secret_like: bool,
    ) -> Result<Hold, AppError> {
        let (agent_id, norm_h) = self.identity(agent_override, harness)?;
        self.touch_session(&agent_id, &norm_h)?;
        let hold = self.store.set_hold(
            &agent_id,
            target,
            reason,
            until,
            allow_secret_like,
            self.repo_root(),
        )?;
        self.touch_registry();
        Ok(hold)
    }

    pub fn release_hold(
        &self,
        agent_override: Option<&str>,
        harness: Option<&str>,
        target_or_id: &str,
    ) -> Result<usize, AppError> {
        let (agent_id, norm_h) = self.identity(agent_override, harness)?;
        self.touch_session(&agent_id, &norm_h)?;
        let n = self
            .store
            .release_hold(&agent_id, target_or_id, self.repo_root())?;
        self.touch_registry();
        Ok(n)
    }

    pub fn list_holds(
        &self,
        include_inactive: bool,
        target: Option<&str>,
    ) -> Result<Vec<Hold>, AppError> {
        self.store
            .list_holds(include_inactive, target, self.repo_root())
    }

    pub fn list_actions(
        &self,
        target: Option<&str>,
        limit: usize,
    ) -> Result<Vec<ActionRecord>, AppError> {
        self.store.list_actions(target, limit)
    }

    pub fn leave(
        &self,
        agent_override: Option<&str>,
        harness: Option<&str>,
        summary: Option<&str>,
    ) -> Result<(String, usize), AppError> {
        self.leave_with_options(agent_override, harness, summary, false)
    }

    pub fn leave_with_options(
        &self,
        agent_override: Option<&str>,
        harness: Option<&str>,
        summary: Option<&str>,
        keep_claims: bool,
    ) -> Result<(String, usize), AppError> {
        self.leave_with_task(
            agent_override,
            harness,
            summary,
            keep_claims,
            None,
            None,
            None,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn leave_with_task(
        &self,
        agent_override: Option<&str>,
        harness: Option<&str>,
        summary: Option<&str>,
        keep_claims: bool,
        task_id: Option<&str>,
        task_status: Option<&str>,
        task_note: Option<&str>,
    ) -> Result<(String, usize), AppError> {
        self.leave_detailed(
            agent_override,
            harness,
            summary,
            keep_claims,
            false,
            None,
            task_id,
            task_status,
            task_note,
            false,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn leave_detailed(
        &self,
        agent_override: Option<&str>,
        harness: Option<&str>,
        summary: Option<&str>,
        keep_claims: bool,
        final_stop: bool,
        reason: Option<&str>,
        task_id: Option<&str>,
        task_status: Option<&str>,
        task_note: Option<&str>,
        allow_secret_like: bool,
    ) -> Result<(String, usize), AppError> {
        let summary = self.guard("summary", summary.map(str::to_string), allow_secret_like)?;
        let reason = self.guard("reason", reason.map(str::to_string), allow_secret_like)?;
        let (agent_id, _) = self.identity(agent_override, harness)?;
        if let Some(tid) = task_id.map(str::trim).filter(|s| !s.is_empty()) {
            if let Some(st) = task_status.map(str::trim).filter(|s| !s.is_empty()) {
                let _ = self.store.upsert_task(
                    TaskUpsertRequest {
                        id: Some(tid.to_string()),
                        status: Some(st.to_string()),
                        updated_by: agent_id.clone(),
                        ..Default::default()
                    },
                    self.repo_root(),
                )?;
            }
            if let Some(note_body) = task_note.map(str::trim).filter(|s| !s.is_empty()) {
                let _ = self
                    .store
                    .add_task_note(tid, &agent_id, note_body, allow_secret_like)?;
            }
        } else if task_status.is_some() || task_note.is_some() {
            return Err(AppError::InvalidInput(
                "`--status` or `--note` on `parley leave` requires `--task <ID>`".into(),
            ));
        }
        let mut released = self.store.leave_session_detailed(
            &agent_id,
            summary.as_deref(),
            keep_claims,
            final_stop,
            reason.as_deref(),
        )?;
        if !keep_claims && !self.config.shared_resources.is_empty() {
            for (res, cfg) in &self.config.shared_resources {
                if let Ok(ids) = crate::shared_pool::release_by_resource(
                    res,
                    cfg,
                    self.durable_root(),
                    &self.project_id,
                    &agent_id,
                ) {
                    released += ids.len();
                }
            }
        }
        self.touch_registry();
        Ok((agent_id, released))
    }

    pub fn pause(
        &self,
        agent_override: Option<&str>,
        harness: Option<&str>,
        reason: Option<&str>,
    ) -> Result<Session, AppError> {
        let (agent_id, norm_h) = self.identity(agent_override, harness)?;
        let sess = self.store.set_session_away(
            &agent_id,
            &norm_h,
            &self.worktree_str(),
            self.branch().as_deref(),
            reason,
        )?;
        self.touch_registry();
        Ok(sess)
    }

    pub fn set_blocked(
        &self,
        agent_override: Option<&str>,
        harness: Option<&str>,
        reason: &str,
    ) -> Result<Session, AppError> {
        let (agent_id, norm_h) = self.identity(agent_override, harness)?;
        let sess = self.store.set_session_blocked(
            &agent_id,
            &norm_h,
            &self.worktree_str(),
            self.branch().as_deref(),
            reason,
        )?;
        self.touch_registry();
        Ok(sess)
    }

    pub fn clear_blocked(
        &self,
        agent_override: Option<&str>,
        harness: Option<&str>,
    ) -> Result<(String, bool), AppError> {
        let (agent_id, _) = self.identity(agent_override, harness)?;
        let cleared = self.store.clear_session_blocked(&agent_id)?;
        self.touch_registry();
        Ok((agent_id, cleared))
    }

    pub fn touch_registry(&self) {
        let root = self
            .git
            .as_ref()
            .map(|g| g.repo_root.as_path())
            .unwrap_or(&self.cwd);
        let active_peers = self
            .store
            .list_sessions(false)
            .map(|v| v.len())
            .unwrap_or(0);
        let open_proposals = self
            .store
            .list_proposals(true)
            .map(|v| v.len())
            .unwrap_or(0);
        let open_tasks = self.store.list_tasks(false).map(|v| v.len()).unwrap_or(0);
        let latest_seq = self.store.latest_seq().unwrap_or(0);
        crate::registry::touch_registry_entry(
            None,
            crate::registry::RegistryEntry {
                project_id: self.project_id.clone(),
                repo_root: root.to_string_lossy().into_owned(),
                store_dir: self.store_dir.to_string_lossy().into_owned(),
                branch: self.branch(),
                active_peers,
                open_proposals,
                open_tasks,
                latest_seq,
                updated_at: crate::util::fmt_ts(crate::util::now_utc()),
            },
        );
    }

    pub fn record_telemetry(&self, rec: crate::telemetry::TelemetryRecord) {
        self.store.record_telemetry(&rec);
    }

    pub fn telemetry_summary(&self, since_iso: Option<&str>) -> crate::telemetry::TelemetrySummary {
        let root = self.repo_root().map(|p| p.to_string_lossy().into_owned());
        crate::telemetry::summarize_store_read_only(
            &self.store_dir,
            Some(&self.project_id),
            root.as_deref(),
            since_iso,
            &self.config.telemetry,
        )
    }

    pub fn list_active_claims(&self) -> Result<Vec<Claim>, AppError> {
        let mut claims = self.store.list_claims(false)?;
        for (res, cfg) in &self.config.shared_resources {
            let (_, shared_claims, _) =
                crate::shared_pool::summary(res, cfg, self.durable_root(), &self.project_id)?;
            claims.extend(shared_claims);
        }
        Ok(claims)
    }

    pub fn status(&self) -> Result<StatusReport, AppError> {
        self.status_for_target(None)
    }

    pub fn status_for_target(&self, target: Option<&str>) -> Result<StatusReport, AppError> {
        self.read_committed_records();
        let latest_seq = self.store.latest_seq()?;
        let since = (latest_seq - 20).max(0);
        let sessions = self.store.list_sessions(true)?;
        let current_build = build_version();
        let (_, mixed_builds_warning) = session_builds_and_mixed_warning(&current_build, &sessions);
        let schema_version = self.store.get_meta("schema_version")?;
        let since_24h = crate::telemetry::parse_since_window(Some("24h"))
            .ok()
            .flatten();
        let mut claims = self.store.list_claims(true)?;
        let mut resource_queues = self.store.list_resource_queues(true)?;
        let mut shared_resources = Vec::new();
        if !self.config.shared_resources.is_empty() {
            let norm_filter = match target {
                Some(t) => Some(crate::util::normalize_claim_target(t, self.repo_root())?),
                None => None,
            };
            for (res, cfg) in &self.config.shared_resources {
                if let Some(ref f) = norm_filter {
                    if f != res {
                        continue;
                    }
                }
                let (summary, shared_claims, shared_queue) =
                    crate::shared_pool::summary(res, cfg, self.durable_root(), &self.project_id)?;
                shared_resources.push(summary);
                claims.extend(shared_claims);
                resource_queues.extend(shared_queue);
            }
        }
        Ok(StatusReport {
            project_id: self.project_id.clone(),
            build_version: current_build,
            schema_version,
            mixed_builds_warning,
            store_dir: self.store_dir.to_string_lossy().into_owned(),
            journal_mode: self.store.journal_mode().to_string(),
            repo_root: self.repo_root().map(|p| p.to_string_lossy().into_owned()),
            branch: self.branch(),
            latest_seq,
            sessions,
            claims,
            resource_queues,
            shared_resources,
            holds: self.store.list_holds(false, target, self.repo_root())?,
            tasks: self.store.list_tasks(true)?,
            facts: self.store.list_active_facts()?,
            proposals: self.store.list_proposals(false)?,
            handoffs: self.store.list_handoffs(false)?,
            recent_messages: self.store.list_messages_since(since)?,
            recent_actions: self.store.list_actions(target, 20)?,
            mcp_servers: self.store.list_mcp_servers(since_24h.as_deref())?,
            telemetry: self.telemetry_summary(None),
        })
    }

    pub fn watch_snapshot(
        &self,
        message_limit: usize,
        event_limit: usize,
    ) -> Result<WatchSnapshot, AppError> {
        self.read_committed_records();
        let latest_seq = self.store.latest_seq()?;
        let mut messages = self.store.list_messages_since(0)?;
        if messages.len() > message_limit {
            let keep_from = messages.len() - message_limit;
            messages = messages.split_off(keep_from);
        }
        let sessions = self.store.list_sessions(true)?;
        let current_build = build_version();
        let (_, mixed_builds_warning) = session_builds_and_mixed_warning(&current_build, &sessions);
        let mut unread_counts = BTreeMap::new();
        for s in &sessions {
            unread_counts.insert(
                s.agent_id.clone(),
                self.store.count_unread_messages_for_agent(&s.agent_id)?,
            );
        }
        let since_24h = crate::telemetry::parse_since_window(Some("24h"))
            .ok()
            .flatten();
        let hooks = ClaudeHooksAudit::of(self.durable_root());
        let missing_claude_hooks = if hooks.together.status == "partial" {
            hooks.missing()
        } else {
            Vec::new()
        };
        let mut claims = self.store.list_claims(true)?;
        let mut resource_queues = self.store.list_resource_queues(true)?;
        let mut shared_resources = Vec::new();
        for (res, cfg) in &self.config.shared_resources {
            let (summary, shared_claims, shared_queue) =
                crate::shared_pool::summary(res, cfg, self.durable_root(), &self.project_id)?;
            shared_resources.push(summary);
            claims.extend(shared_claims);
            resource_queues.extend(shared_queue);
        }
        Ok(WatchSnapshot {
            project_id: self.project_id.clone(),
            build_version: current_build,
            mixed_builds_warning,
            store_dir: self.store_dir.to_string_lossy().into_owned(),
            repo_root: self.repo_root().map(|p| p.to_string_lossy().into_owned()),
            branch: self.branch(),
            latest_seq,
            sessions,
            claims,
            resource_queues,
            shared_resources,
            holds: self.store.list_holds(false, None, self.repo_root())?,
            tasks: self.store.list_tasks(true)?,
            board: self.store.build_board(&self.project_id, None, true, None)?,
            task_notes: self.store.all_task_notes_map(20)?,
            recent_actions: self.store.list_actions(None, 50)?,
            mcp_servers: self.store.list_mcp_servers(since_24h.as_deref())?,
            missing_claude_hooks,
            facts: self.store.list_active_facts()?,
            proposals: self.store.list_proposals(false)?,
            handoffs: self.store.list_handoffs(false)?,
            messages,
            open_questions: self.store.list_open_questions(None)?,
            recent_events: self.store.list_recent_events(event_limit)?,
            cursors: self.store.list_cursors()?,
            unread_counts,
            dirty_files: self
                .repo_root()
                .map(crate::git::worktree_dirty_paths)
                .unwrap_or_default(),
            telemetry: self.telemetry_summary(None),
        })
    }

    pub fn doctor(&self) -> DoctorReport {
        let sessions = self.store.list_sessions(false).unwrap_or_default();
        let (session_builds, mixed_builds_warning) =
            session_builds_and_mixed_warning(&build_version(), &sessions);
        DoctorReport {
            ok: self.store.db_path().is_file(),
            schema_version: self.store.get_meta("schema_version").ok().flatten(),
            store_sweep_version: self
                .store
                .stored_sweep_rules_version()
                .unwrap_or(SWEEP_RULES_VERSION),
            session_builds,
            mixed_builds_warning,
            outdated_mcp_servers: self
                .store
                .list_mcp_servers(None)
                .unwrap_or_default()
                .into_iter()
                .filter(|m| !m.up_to_date)
                .collect(),
            journal_mode: self.store.journal_mode().to_string(),
            orphan_pending_handoffs: self
                .store
                .list_orphan_pending_handoffs()
                .unwrap_or_default(),
            ..DoctorReport::without_store(
                &self.cwd,
                self.git.as_ref(),
                &self.store_dir,
                self.project_id.clone(),
                &self.config,
            )
        }
    }

    pub fn upgrade_report(&self, opts: &UpgradeOptions) -> Result<UpgradeReport, AppError> {
        const NOTIFY_CONFIRM_LIMIT: usize = 5;

        let current_build = build_version();
        let schema_version = self.store.get_meta("schema_version")?;
        let latest_build = self.store.get_meta("latest_build")?;
        let store_sweep_version = self.store.stored_sweep_rules_version()?;
        let since_window = opts
            .since
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("24h");
        let since_iso = crate::telemetry::parse_since_window(Some(since_window))?;

        let mcp_servers = self.store.list_mcp_servers(since_iso.as_deref())?;
        let tracked_pids: std::collections::HashSet<u32> =
            mcp_servers.iter().map(|srv| srv.pid).collect();
        let bin_mtime = std::env::current_exe()
            .ok()
            .and_then(|p| std::fs::metadata(p).ok())
            .and_then(|m| m.modified().ok());
        let untracked_mcp_servers = crate::util::find_untracked_parley_mcp_processes(
            bin_mtime,
            &tracked_pids,
            &self.store_dir,
        );

        let outdated_server_by_agent: BTreeMap<String, McpServerRecord> = mcp_servers
            .iter()
            .filter(|srv| !srv.up_to_date)
            .filter_map(|srv| {
                srv.last_agent_id
                    .as_ref()
                    .map(|aid| (aid.clone(), srv.clone()))
            })
            .collect();

        let sessions = self.store.list_sessions(true)?;
        let mut up_to_date_sessions = Vec::new();
        let mut outdated_sessions = Vec::new();
        let mut session_by_agent: BTreeMap<String, UpgradeSessionStatus> = BTreeMap::new();
        for s in sessions {
            let is_live = matches!(s.status.as_str(), "active" | "stale" | "blocked" | "away");
            let within_window = since_iso
                .as_deref()
                .is_none_or(|cut| s.last_seen_at.as_str() >= cut);
            if !is_live && !within_window {
                continue;
            }
            let has_outdated_server = outdated_server_by_agent.contains_key(&s.agent_id);
            let state = if is_live {
                "live".to_string()
            } else if matches!(s.status.as_str(), "left" | "stopped")
                && s.build_id.is_some()
                && !has_outdated_server
            {
                "finished".to_string()
            } else {
                s.status.clone()
            };
            let up_to_date =
                s.build_id.as_deref() == Some(current_build.as_str()) && !has_outdated_server;
            let notify_eligible = !up_to_date && (is_live || has_outdated_server);
            let build_display = outdated_server_by_agent
                .get(&s.agent_id)
                .map(|srv| srv.build_id.clone())
                .or_else(|| s.build_id.clone())
                .unwrap_or_else(|| "pre-0.5.2 (untracked)".to_string());
            let entry = UpgradeSessionStatus {
                agent_id: s.agent_id.clone(),
                harness: s.harness,
                state,
                status: s.status,
                last_seen_at: Some(s.last_seen_at),
                build_id: s.build_id,
                build_display,
                up_to_date,
                notify_eligible,
            };
            session_by_agent.insert(s.agent_id, entry.clone());
            if up_to_date {
                up_to_date_sessions.push(entry);
            } else {
                outdated_sessions.push(entry);
            }
        }

        let mut planned_set: std::collections::BTreeSet<String> = outdated_sessions
            .iter()
            .filter(|s| s.notify_eligible)
            .map(|s| s.agent_id.clone())
            .collect();
        for aid in outdated_server_by_agent.keys() {
            planned_set.insert(aid.clone());
        }
        let mut planned_notifications: Vec<String> = planned_set.into_iter().collect();
        if let Some(lim) = opts.limit {
            planned_notifications.truncate(lim);
        }

        let mut notified = false;
        let mut notified_agents = Vec::new();
        if opts.notify && !opts.dry_run {
            if planned_notifications.len() > NOTIFY_CONFIRM_LIMIT
                && !opts.yes
                && opts.limit.is_none()
            {
                return Err(AppError::InvalidInput(format!(
                    "upgrade --notify would message {} recipients ({}); pass --yes to notify all, --limit N to cap recipients, or --dry-run to preview",
                    planned_notifications.len(),
                    planned_notifications.join(", "),
                )));
            }
            for aid in &planned_notifications {
                let (state_desc, last_seen, build_disp) =
                    if let Some(sess) = session_by_agent.get(aid) {
                        (
                            sess.state.clone(),
                            sess.last_seen_at.as_deref().unwrap_or("-").to_string(),
                            sess.build_display.clone(),
                        )
                    } else if let Some(srv) = outdated_server_by_agent.get(aid) {
                        (
                            format!("mcp pid {}", srv.pid),
                            srv.last_seen_at.clone(),
                            srv.build_id.clone(),
                        )
                    } else {
                        (
                            "outdated".to_string(),
                            "-".to_string(),
                            "unknown".to_string(),
                        )
                    };
                self.store.send_message(store::MessageSendRequest {
                    from: "system".to_string(),
                    to: vec![format!("@{aid}")],
                    kind: "warning".to_string(),
                    body: format!(
                        "Parley was upgraded to `{current_build}`. Session `{aid}` (state `{state_desc}`, last seen {last_seen}) is running build `{build_disp}`. Restart/reconnect your MCP server or client so new builds take effect.",
                    ),
                    refs: Vec::new(),
                    thread_id: None,
                    reply_to: None,
                    allow_secret_like: true,
                    allow_unknown_recipient: true,
                    ..Default::default()
                })?;
                notified_agents.push(aid.clone());
            }

            let summary = if planned_notifications.is_empty() && untracked_mcp_servers.is_empty() {
                format!(
                    "Parley upgraded to `{current_build}`; no live outdated sessions or running servers require restart (window: {since_window})."
                )
            } else {
                let mut parts = Vec::new();
                if !planned_notifications.is_empty() {
                    parts.push(format!("notified: {}", planned_notifications.join(", ")));
                }
                if !untracked_mcp_servers.is_empty() {
                    let pids: Vec<String> = untracked_mcp_servers
                        .iter()
                        .map(|p| format!("pid {} (pre-tracking)", p.pid))
                        .collect();
                    parts.push(format!("untracked MCP servers: {}", pids.join(", ")));
                }
                format!(
                    "Parley upgraded to `{current_build}`. Restart/reconnect recommended ({}).",
                    parts.join("; ")
                )
            };
            self.store.send_message(store::MessageSendRequest {
                from: "system".to_string(),
                to: vec!["#all".to_string()],
                kind: "warning".to_string(),
                body: summary,
                refs: Vec::new(),
                thread_id: None,
                reply_to: None,
                allow_secret_like: true,
                ..Default::default()
            })?;
            notified = true;
        }
        let hooks = ClaudeHooksAudit::of(self.durable_root());
        Ok(UpgradeReport {
            ok: true,
            current_build,
            schema_version,
            latest_build,
            store_sweep_version,
            compiled_sweep_version: SWEEP_RULES_VERSION,
            since: Some(since_window.to_string()),
            up_to_date_sessions,
            outdated_sessions,
            mcp_servers,
            untracked_mcp_servers,
            dry_run: opts.dry_run,
            planned_notifications,
            notified,
            notified_agents,
            missing_claude_hooks: hooks.missing(),
            hooks_warning: hooks.warning(),
        })
    }
}

/// Claude Code reads the user's hooks and the repository's, so they count together.
struct ClaudeHooksAudit {
    home: &'static str,
    repo: &'static str,
    together: crate::claude_hooks::HookStatus,
    blocks_on_failure: bool,
    /// Claude Code is used here, so missing hooks matter.
    in_use: bool,
}

impl ClaudeHooksAudit {
    fn of(root: &Path) -> Self {
        let home = crate::store::resolve_home_dir(None);
        let own = home
            .as_ref()
            .map(|h| h.join(".claude").join("settings.json"))
            .unwrap_or_default();
        let shared = root.join(".claude").join("settings.json");
        let local = root.join(".claude").join("settings.local.json");
        let repo = crate::claude_hooks::inspect(&[&shared, &local]).status;
        Self {
            home: crate::claude_hooks::inspect(&[&own]).status,
            repo,
            together: crate::claude_hooks::inspect(&[&own, &shared, &local]),
            blocks_on_failure: crate::claude_hooks::edit_hook_blocks_on_failure(&[
                &own, &shared, &local,
            ]),
            in_use: repo != "missing"
                || home.is_some_and(|h| {
                    h.join(".claude").is_dir() || h.join(".claude.json").is_file()
                }),
        }
    }

    fn missing(&self) -> Vec<String> {
        if self.in_use {
            self.together.missing.clone()
        } else {
            Vec::new()
        }
    }

    fn warning(&self) -> Option<String> {
        const FIX: &str =
            "Run `parley setup --hooks-only`, or `parley init --hooks` for the hooks of this repository";
        match self.together.status {
            _ if !self.in_use => None,
            "configured" => None,
            "outdated" => Some(format!(
                "Claude Code hooks are from an earlier version and don't check edits to notebooks. {FIX}."
            )),
            status => Some(format!(
                "Claude Code hooks are {status} (missing: {}). {FIX}.",
                self.together.missing.join(", ")
            )),
        }
    }
}

pub fn format_board_age(secs: i64) -> String {
    if secs < 60 {
        format!("{secs}s")
    } else if secs < 3600 {
        format!("{}m", secs / 60)
    } else if secs < 86400 {
        format!("{}h", secs / 3600)
    } else {
        format!("{}d", secs / 86400)
    }
}

pub fn format_board_markdown(b: &BoardReport) -> String {
    let counts_str: Vec<String> = b.counts.iter().map(|(k, v)| format!("{k}: {v}")).collect();
    let header_counts = if counts_str.is_empty() {
        "none".to_string()
    } else {
        counts_str.join(", ")
    };
    let unattended_note = if b.unattended_count > 0 {
        format!(" | {} unattended", b.unattended_count)
    } else {
        String::new()
    };
    let mut out = format!(
        "## parley board (`{}` | {} open{unattended_note} | {header_counts})\n",
        b.project_id, b.total_open
    );
    if b.columns.is_empty() {
        out.push_str("\n(no matching tasks)\n");
        return out;
    }
    for col in &b.columns {
        out.push_str(&format!("\n### {} ({})\n", col.status, col.entries.len()));
        for e in &col.entries {
            let owner = e.task.owner.as_deref().unwrap_or("unassigned");
            let unatt = if e.unattended { " [unattended]" } else { "" };
            let mut meta = Vec::new();
            if let Some(ref url) = e.task.url {
                meta.push(url.clone());
            }
            if let Some(ref ci) = e.task.ci {
                meta.push(format!("ci={ci}"));
            }
            if let Some(ref rev) = e.task.review {
                meta.push(format!("review={rev}"));
            }
            let meta_str = if meta.is_empty() {
                String::new()
            } else {
                format!(" [{}]", meta.join(", "))
            };
            let note_str = e
                .latest_note
                .as_ref()
                .map(|n| format!(" — {}: {}", n.author, n.body))
                .unwrap_or_default();
            let hold_str = if e.active_holds.is_empty() {
                String::new()
            } else {
                let parts: Vec<String> = e
                    .active_holds
                    .iter()
                    .map(|h| format!("HELD by @{} ({}): {}", h.holder, h.age, h.reason))
                    .collect();
                format!(" [{}]", parts.join("; "))
            };
            out.push_str(&format!(
                "- `{}` **{}** (owner: {owner}{unatt}, {}){meta_str}{hold_str}{note_str}\n",
                e.task.id,
                e.task.title,
                format_board_age(e.age_seconds)
            ));
        }
    }
    if b.has_more {
        let next = b.next_cursor.map(|c| c.to_string()).unwrap_or_default();
        out.push_str(&format!(
            "\n_More entries available (total matched: {}); re-run with `--since {next}`._\n",
            b.total_matched.unwrap_or(0)
        ));
    } else if let Some(next) = b.next_cursor {
        out.push_str(&format!("\n_next_cursor: {next}_\n"));
    }
    out
}

fn opt_json_str(v: &serde_json::Value, key: &str) -> Option<String> {
    v.get(key).and_then(|x| x.as_str()).map(str::to_string)
}

fn opt_json_str_list(v: &serde_json::Value, key: &str) -> Option<Vec<String>> {
    match v.get(key) {
        Some(serde_json::Value::Array(arr)) => Some(
            arr.iter()
                .filter_map(|x| x.as_str().map(str::to_string))
                .collect(),
        ),
        Some(serde_json::Value::String(s)) => Some(vec![s.clone()]),
        _ => None,
    }
}

fn extract_pr_reviewers(pr: &serde_json::Value) -> Vec<String> {
    let mut out = Vec::new();
    if let Some(arr) = pr.get("reviewRequests").and_then(|v| v.as_array()) {
        for item in arr {
            if let Some(name) = item
                .get("login")
                .or_else(|| item.get("name"))
                .or_else(|| item.get("slug"))
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                out.push(name.to_string());
            }
        }
    }
    out.sort();
    out.dedup();
    out
}

fn summarize_status_rollup(val: Option<&serde_json::Value>) -> Option<String> {
    let arr = val?.as_array()?;
    if arr.is_empty() {
        return None;
    }
    let mut any_failed = false;
    let mut any_pending = false;
    let mut any_success = false;
    for item in arr {
        let outcome = item
            .get("conclusion")
            .or_else(|| item.get("state"))
            .or_else(|| item.get("status"))
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_ascii_uppercase();
        match outcome.as_str() {
            "FAILURE" | "FAILED" | "ERROR" | "TIMED_OUT" | "CANCELLED" | "ACTION_REQUIRED" => {
                any_failed = true
            }
            "PENDING" | "IN_PROGRESS" | "QUEUED" | "EXPECTED" | "REQUESTED" => any_pending = true,
            "SUCCESS" | "COMPLETED" | "NEUTRAL" | "SKIPPED" => any_success = true,
            _ => {}
        }
    }
    if any_failed {
        Some("failure".to_string())
    } else if any_pending {
        Some("pending".to_string())
    } else if any_success {
        Some("success".to_string())
    } else {
        Some("unknown".to_string())
    }
}

fn parse_batch_task_item(
    v: &serde_json::Value,
    agent_id: &str,
) -> Result<TaskUpsertRequest, AppError> {
    if !v.is_object() {
        return Err(AppError::InvalidInput(
            "each batch task item must be a JSON object".into(),
        ));
    }
    Ok(TaskUpsertRequest {
        id: opt_json_str(v, "id"),
        kind: opt_json_str(v, "kind"),
        title: opt_json_str(v, "title"),
        status: opt_json_str(v, "status"),
        owner: opt_json_str(v, "owner"),
        scope: opt_json_str_list(v, "scope"),
        repro_cmd: opt_json_str(v, "repro_cmd"),
        depends_on: opt_json_str_list(v, "depends_on"),
        acceptance: opt_json_str(v, "acceptance"),
        doc_refs: opt_json_str_list(v, "doc_refs"),
        durable: v.get("durable").and_then(|x| x.as_bool()),
        url: opt_json_str(v, "url"),
        head: opt_json_str(v, "head"),
        base: opt_json_str(v, "base"),
        ci: opt_json_str(v, "ci"),
        review: opt_json_str(v, "review"),
        reviewers: opt_json_str_list(v, "reviewers"),
        writer: opt_json_str(v, "writer"),
        observed_at: opt_json_str(v, "observed_at"),
        owner_only: v.get("owner_only").and_then(|x| x.as_bool()),
        updated_by: agent_id.to_string(),
        allow_secret_like: v
            .get("allow_secret_like")
            .and_then(|x| x.as_bool())
            .unwrap_or(false),
        note: opt_json_str(v, "note"),
    })
}

fn parse_batch_fact_item(
    v: &serde_json::Value,
    agent_id: &str,
) -> Result<FactRecordRequest, AppError> {
    if !v.is_object() {
        return Err(AppError::InvalidInput(
            "each batch fact item must be a JSON object".into(),
        ));
    }
    let key = opt_json_str(v, "key")
        .ok_or_else(|| AppError::InvalidInput("fact item `key` is required".into()))?;
    let statement = opt_json_str(v, "statement")
        .ok_or_else(|| AppError::InvalidInput("fact item `statement` is required".into()))?;
    let evidence = v
        .get("evidence")
        .filter(|x| !x.is_null())
        .map(|x| serde_json::from_value::<crate::model::FactEvidence>(x.clone()))
        .transpose()
        .map_err(|e| AppError::InvalidInput(format!("invalid evidence: {e}")))?;
    Ok(FactRecordRequest {
        id: opt_json_str(v, "id"),
        key,
        statement,
        scope: opt_json_str_list(v, "scope").unwrap_or_default(),
        evidence,
        doc_refs: opt_json_str_list(v, "doc_refs").unwrap_or_default(),
        pinned: v.get("pinned").and_then(|x| x.as_bool()).unwrap_or(false),
        author: agent_id.to_string(),
        durable: v.get("durable").and_then(|x| x.as_bool()).unwrap_or(false),
        created_at: None,
        allow_secret_like: v
            .get("allow_secret_like")
            .and_then(|x| x.as_bool())
            .unwrap_or(false),
    })
}

/// The names a message starts with (`@bob, @carol: ...`), as recipients. A colon ends the
/// list, so `@bob: @carol is away` addresses only `@bob`. `@all` is everyone.
fn leading_names(body: &str) -> Vec<String> {
    let mut names: Vec<String> = Vec::new();
    for word in body.split_whitespace() {
        for part in word.split(',').filter(|p| !p.is_empty()) {
            let name = part.trim_end_matches([':', ';', '.', '!', '?']);
            if !name.starts_with('@') || name.trim_start_matches('@').is_empty() {
                return names;
            }
            names.push(match name {
                "@all" => "#all".to_string(),
                _ => name.to_string(),
            });
        }
        if word.ends_with(':') {
            break;
        }
    }
    names
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_upgrade_report_marks_missing_build_untracked() {
        let dir = tempfile::tempdir().unwrap();
        let engine = Engine::open(dir.path(), None).unwrap();
        engine
            .join(
                Some("legacy-agent"),
                Some("codex"),
                None,
                None,
                None,
                None,
                None,
                false,
                false,
            )
            .unwrap();
        engine.store.clear_session_build_id_for_test("legacy-agent");
        engine
            .join(
                Some("live-legacy"),
                Some("codex"),
                None,
                None,
                None,
                None,
                None,
                false,
                false,
            )
            .unwrap();
        engine.store.clear_session_build_id_for_test("live-legacy");
        engine
            .store
            .set_session_status_for_test("live-legacy", "active");

        let report = engine
            .upgrade_report(&UpgradeOptions {
                notify: true,
                since: Some("24h".to_string()),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(report.outdated_sessions.len(), 2);
        let entry = report
            .outdated_sessions
            .iter()
            .find(|s| s.agent_id == "legacy-agent")
            .unwrap();
        assert_eq!(entry.state, "expired");
        assert_eq!(entry.build_id, None);
        assert_eq!(entry.build_display, "pre-0.5.2 (untracked)");
        assert!(!entry.notify_eligible);
        assert!(!report.notified_agents.contains(&"legacy-agent".to_string()));
        assert!(report.notified_agents.contains(&"live-legacy".to_string()));
    }

    #[test]
    fn leading_names_stop_at_the_text() {
        for (body, expected) in [
            ("@bob please", vec!["@bob"]),
            ("  @bob, @carol: hi", vec!["@bob", "@carol"]),
            ("@bob,@carol hi", vec!["@bob", "@carol"]),
            ("@bob: @carol is away", vec!["@bob"]),
            ("@bob,thanks @carol", vec!["@bob"]),
            ("@bob", vec!["@bob"]),
            ("@bob! look", vec!["@bob"]),
            ("@all hi", vec!["#all"]),
            ("hi @bob", vec![]),
            ("@ 5pm", vec![]),
            ("", vec![]),
        ] {
            assert_eq!(leading_names(body), expected, "{body:?}");
        }
    }
}
