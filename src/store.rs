use crate::config::Config;
use crate::error::AppError;
use crate::git::GitContext;
use crate::model::{
    ActionRecord, ActionRecordResult, BoardColumn, BoardEntry, BoardReport, Claim,
    ClaimReleaseRequest, Conflict, Event, ExternalWriterAdvisory, Fact, FactEvidence, Handoff,
    Hold, Message, OrphanHandoffSummary, OrphanRequestSummary, Proposal, ProposalVote,
    ProposalVoteOutcome, ReplaceResult, ResourceQueueEntry, Session, StoppedPeerSummary, Task,
    TaskNote, VerifiedCommand,
};
use crate::security::{guard_opt_text, guard_text};
use crate::util::{
    atomic_write, canonical_str, fmt_ts, format_relative_age, glob_covers, globs_overlap,
    globs_overlap_with_exclusions, is_url, is_virtual_target, new_ulid, normalize_claim_target,
    normalize_repo_path, normalize_scope_target, now_utc, parse_ts,
};
use chrono::{DateTime, Duration, Utc};
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

fn glob_matches_repo_path(root: &Path, norm_glob: &str) -> bool {
    if !norm_glob.contains(['*', '?', '[', '{']) {
        return root.join(norm_glob).exists();
    }
    let pattern = [norm_glob.to_string()];
    let mut stack = vec![root.to_path_buf()];
    let mut visited = 0usize;
    while let Some(dir) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in rd.flatten() {
            visited += 1;
            if visited > 10_000 {
                // Avoid scanning huge trees into rejecting a valid glob; bail conservatively as matched.
                return true;
            }
            let path = entry.path();
            let name = entry.file_name();
            let name_s = name.to_string_lossy();
            if name_s == ".git" || name_s == ".parley" || name_s == "target" {
                continue;
            }
            if let Ok(rel_p) = path.strip_prefix(root) {
                let rel = rel_p.to_string_lossy().replace('\\', "/");
                if crate::util::path_matches_any_glob(&rel, &pattern) {
                    return true;
                }
            }
            if entry.file_type().is_ok_and(|ft| ft.is_dir()) {
                stack.push(path);
            }
        }
    }
    false
}

fn short_sha256(input: &str, len: usize) -> String {
    let mut hasher = Sha256::new();
    hasher.update(input.as_bytes());
    hex::encode(hasher.finalize()).chars().take(len).collect()
}

fn sanitize_slug(input: &str, max_len: usize) -> String {
    let mut out = String::new();
    let mut prev_dash = false;
    for ch in input.chars() {
        let lower = ch.to_ascii_lowercase();
        if lower.is_ascii_alphanumeric() {
            out.push(lower);
            prev_dash = false;
        } else if !prev_dash && !out.is_empty() {
            out.push('-');
            prev_dash = true;
        }
        if out.len() >= max_len {
            break;
        }
    }
    while out.ends_with('-') {
        out.pop();
    }
    if out.is_empty() {
        "project".to_string()
    } else {
        out
    }
}

/// Derives a canonical `project_id` for the workspace:
/// 1. `PARLEY_PROJECT` env var
/// 2. `config.project_id` in `.parley/config.toml`
/// 3. Normalized Git `origin` remote URL -> `<repo_name>-<8-char-sha256>`
/// 4. Git root commit SHA -> `git-<first-12-chars>`
/// 5. Fallback -> `<dir_slug>-<8-char-sha256-of-canonical-path>`
pub fn derive_project_id(config: &Config, git: Option<&GitContext>, cwd: &Path) -> String {
    if let Ok(env_proj) = std::env::var("PARLEY_PROJECT") {
        let trimmed = env_proj.trim();
        if !trimmed.is_empty() {
            return sanitize_slug(trimmed, 48);
        }
    }
    if let Some(ref cfg_id) = config.project_id {
        let trimmed = cfg_id.trim();
        if !trimmed.is_empty() {
            return sanitize_slug(trimmed, 48);
        }
    }
    if let Some(g) = git {
        if let Some(ref origin) = g.origin_url {
            let repo_part = origin.rsplit('/').next().unwrap_or("repo");
            let slug = sanitize_slug(repo_part, 28);
            let hash = short_sha256(origin, 8);
            return format!("{slug}-{hash}");
        }
        if let Some(ref root) = g.root_commit {
            let short: String = root.chars().take(12).collect();
            return format!("git-{short}");
        }
    }
    let canon = std::fs::canonicalize(cwd).unwrap_or_else(|_| cwd.to_path_buf());
    let dir_name = canon
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("workspace");
    let slug = sanitize_slug(dir_name, 28);
    let hash = short_sha256(&canon.to_string_lossy(), 8);
    format!("{slug}-{hash}")
}

pub fn resolve_home_dir(home_override: Option<&Path>) -> Option<PathBuf> {
    if let Some(h) = home_override {
        return Some(h.to_path_buf());
    }
    std::env::var_os("HOME")
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
}

/// Resolves the live local store directory:
/// 1. Explicit `--store` override
/// 2. `PARLEY_DIR` env var
/// 3. If `config.storage.is_shared()`: `<home>/.local/share/parley/projects/<project_id>` (if writable)
/// 4. `<git.common_dir>/parley` (fallback to `<workspace>/.parley/local` if unwritable)
/// 5. `<cwd>/.parley/local`
pub fn resolve_store_dir(
    override_dir: Option<&Path>,
    cwd: &Path,
    git: Option<&GitContext>,
    config: &Config,
    project_id: &str,
    home_override: Option<&Path>,
) -> PathBuf {
    if let Some(dir) = override_dir {
        return dir.to_path_buf();
    }
    if let Ok(env_dir) = std::env::var("PARLEY_DIR") {
        let trimmed = env_dir.trim();
        if !trimmed.is_empty() {
            return PathBuf::from(trimmed);
        }
    }
    if config.storage.is_shared() {
        if let Some(home) = resolve_home_dir(home_override) {
            let shared_candidate = home
                .join(".local")
                .join("share")
                .join("parley")
                .join("projects")
                .join(project_id);
            if is_dir_writable(&shared_candidate) {
                return shared_candidate;
            }
        }
    }
    if let Some(g) = git {
        let candidate = g.common_dir.join("parley");
        if is_dir_writable(&candidate) {
            return candidate;
        }
        return g.worktree_root.join(".parley").join("local");
    }
    cwd.join(".parley").join("local")
}

/// Read-only store resolution that checks candidate locations for an existing `state.db`
/// without creating directories or probing the filesystem.
pub fn resolve_existing_store_dir(
    override_dir: Option<&Path>,
    cwd: &Path,
    git: Option<&GitContext>,
    config: &Config,
    project_id: &str,
    home_override: Option<&Path>,
) -> Option<PathBuf> {
    if let Some(dir) = override_dir {
        return dir.join("state.db").is_file().then(|| dir.to_path_buf());
    }
    if let Ok(env_dir) = std::env::var("PARLEY_DIR") {
        let trimmed = env_dir.trim();
        if !trimmed.is_empty() {
            let p = PathBuf::from(trimmed);
            return p.join("state.db").is_file().then_some(p);
        }
    }
    if config.storage.is_shared() {
        if let Some(home) = resolve_home_dir(home_override) {
            let shared_candidate = home
                .join(".local")
                .join("share")
                .join("parley")
                .join("projects")
                .join(project_id);
            if shared_candidate.join("state.db").is_file() {
                return Some(shared_candidate);
            }
        }
    }
    if let Some(g) = git {
        let candidate = g.common_dir.join("parley");
        if candidate.join("state.db").is_file() {
            return Some(candidate);
        }
        let local = g.worktree_root.join(".parley").join("local");
        if local.join("state.db").is_file() {
            return Some(local);
        }
        return None;
    }
    let local = cwd.join(".parley").join("local");
    local.join("state.db").is_file().then_some(local)
}

fn is_dir_writable(dir: &Path) -> bool {
    if std::fs::create_dir_all(dir).is_err() {
        return false;
    }
    let probe = dir.join(format!(".probe-{}", new_ulid()));
    match std::fs::write(&probe, b"") {
        Ok(()) => {
            let _ = std::fs::remove_file(&probe);
            true
        }
        Err(_) => false,
    }
}

#[derive(Debug, Clone)]
pub struct ClaimAcquireRequest {
    pub agent_id: String,
    pub worktree: String,
    pub globs: Vec<String>,
    pub mode: String,
    pub capacity: Option<u32>,
    pub intent: Option<String>,
    pub ttl_seconds: Option<i64>,
    pub force: bool,
    pub reason: Option<String>,
    pub strict: bool,
    pub check_only: bool,
    pub held_by: Option<String>,
    pub override_hold: bool,
    pub ack_expired: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ClaimAcquireResult {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub claim: Option<Claim>,
    pub conflicts: Vec<Conflict>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub queued: Option<ResourceQueueEntry>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub queue_position: Option<usize>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub stolen_ids: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub partially_stolen_ids: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub protected_warnings: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub lane_warnings: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub takeover_hints: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub expired_external_advisories: Vec<ExternalWriterAdvisory>,
}

#[derive(Debug, Clone, Default)]
pub struct TaskUpsertRequest {
    pub id: Option<String>,
    pub kind: Option<String>,
    pub title: Option<String>,
    pub status: Option<String>,
    pub owner: Option<String>,
    pub scope: Option<Vec<String>>,
    pub repro_cmd: Option<String>,
    pub depends_on: Option<Vec<String>>,
    pub acceptance: Option<String>,
    pub doc_refs: Option<Vec<String>>,
    pub durable: Option<bool>,
    pub url: Option<String>,
    pub head: Option<String>,
    pub base: Option<String>,
    pub ci: Option<String>,
    pub review: Option<String>,
    pub reviewers: Option<Vec<String>>,
    pub writer: Option<String>,
    pub observed_at: Option<String>,
    pub owner_only: Option<bool>,
    pub updated_by: String,
    pub allow_secret_like: bool,
    pub note: Option<String>,
}

#[derive(Debug, Clone)]
pub struct FactRecordRequest {
    pub id: Option<String>,
    pub key: String,
    pub statement: String,
    pub scope: Vec<String>,
    pub evidence: Option<FactEvidence>,
    pub doc_refs: Vec<String>,
    pub pinned: bool,
    pub author: String,
    pub durable: bool,
    pub created_at: Option<String>,
    pub allow_secret_like: bool,
}

#[derive(Debug, Clone, Default)]
pub struct MessageSendRequest {
    pub from: String,
    pub to: Vec<String>,
    pub kind: String,
    pub body: String,
    pub refs: Vec<String>,
    pub thread_id: Option<String>,
    pub reply_to: Option<String>,
    pub corrects: Vec<String>,
    pub retracts: Vec<String>,
    pub allow_secret_like: bool,
    pub allow_unknown_recipient: bool,
}

#[derive(Debug, Clone)]
pub struct ProposalCreateRequest {
    pub id: Option<String>,
    pub key: Option<String>,
    pub title: String,
    pub body: String,
    pub author: String,
    pub thread_id: Option<String>,
    pub scope: Vec<String>,
    pub doc_refs: Vec<String>,
    pub max_rounds: Option<u32>,
    pub durable: bool,
    pub created_at: Option<String>,
    pub allow_secret_like: bool,
}

#[derive(Debug, Clone)]
pub struct ProposalVoteRequest {
    pub proposal_id: String,
    pub agent_id: String,
    pub stance: String,
    pub note: Option<String>,
    pub escalate: bool,
    pub ratify: bool,
    pub allow_secret_like: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WaitResult {
    pub woke_up: bool,
    pub timed_out: bool,
    pub since_seq: i64,
    pub latest_seq: i64,
    pub messages: Vec<Message>,
    pub proposals: Vec<Proposal>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub released_claims: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub handoffs: Vec<Handoff>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub upgrade_notice: Option<String>,
}

#[derive(Debug, Clone)]
pub struct HandoffCreateRequest {
    pub id: Option<String>,
    pub from: String,
    pub to: Option<String>,
    pub task_id: Option<String>,
    pub branch: Option<String>,
    pub summary: String,
    pub changed_files: Vec<String>,
    pub verified: Vec<VerifiedCommand>,
    pub remaining: Vec<String>,
    pub risks: Vec<String>,
    pub durable: bool,
    pub supersedes: Option<String>,
    pub created_at: Option<String>,
    pub allow_secret_like: bool,
    pub allow_unknown_recipient: bool,
}

#[derive(Debug, Clone)]
pub struct HandoffAmendRequest {
    pub handoff_id: String,
    pub agent_id: String,
    pub to: Option<Option<String>>,
    pub task_id: Option<Option<String>>,
    pub summary: Option<String>,
    pub changed_files: Option<Vec<String>>,
    pub verified: Option<Vec<VerifiedCommand>>,
    pub remaining: Option<Vec<String>>,
    pub risks: Option<Vec<String>>,
    pub durable: Option<bool>,
    pub allow_secret_like: bool,
    pub allow_unknown_recipient: bool,
}

#[derive(Debug, Clone, Default)]
pub struct TaskListFilter {
    pub include_done: bool,
    pub owner: Option<String>,
    pub status: Option<String>,
    pub updated_since: Option<String>,
    pub limit: Option<usize>,
}

#[derive(Debug, Clone)]
pub struct TaskListResult {
    pub tasks: Vec<Task>,
    pub total_matched: usize,
    pub remaining: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct CachedGitStatus {
    ts: String,
    paths: Vec<String>,
}

struct RawHandoffRow {
    payload: String,
    status: String,
    durable: bool,
    accepted_by: Option<String>,
    dismissed_by: Option<String>,
}

/// A session branch switch as `(from, to)`; `None` means detached HEAD.
pub type BranchChange = (Option<String>, Option<String>);

pub struct Store {
    conn: Connection,
    store_dir: PathBuf,
    config: Config,
    journal_mode: String,
}

pub struct WaitPollStep {
    pub ready: Option<WaitResult>,
    pub latest_seq: i64,
    pub proposals: Vec<Proposal>,
    pub upgrade_notice: Option<String>,
}

impl Store {
    pub fn open(store_dir: &Path, config: Config) -> Result<Self, AppError> {
        std::fs::create_dir_all(store_dir)?;
        let db_path = store_dir.join("state.db");
        let conn = Connection::open(&db_path)?;
        conn.busy_timeout(std::time::Duration::from_millis(5000))?;
        conn.execute_batch("PRAGMA foreign_keys = ON;")?;

        let journal_mode = match conn.query_row("PRAGMA journal_mode = WAL;", [], |row| {
            row.get::<_, String>(0)
        }) {
            Ok(mode) if mode.eq_ignore_ascii_case("wal") => {
                let _ = conn.execute_batch("PRAGMA synchronous = NORMAL;");
                "WAL".to_string()
            }
            _ => {
                let _ = conn.execute_batch("PRAGMA journal_mode = DELETE;");
                "DELETE".to_string()
            }
        };

        let has_meta: bool = conn
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'meta')",
                [],
                |row| row.get(0),
            )
            .unwrap_or(false);
        if has_meta {
            let min_req: Option<u32> = conn
                .query_row(
                    "SELECT value FROM meta WHERE key = 'min_compatible_schema'",
                    [],
                    |row| row.get::<_, String>(0),
                )
                .optional()?
                .and_then(|s| s.parse::<u32>().ok());
            if let Some(req) = min_req {
                if req > crate::SCHEMA_VERSION {
                    return Err(AppError::InvalidInput(format!(
                        "store requires schema v{req}, but this parley build ({}) supports up to schema v{}; restart this session on the upgraded binary",
                        crate::build_version(),
                        crate::SCHEMA_VERSION
                    )));
                }
            }
        }

        let store = Self {
            conn,
            store_dir: store_dir.to_path_buf(),
            config,
            journal_mode,
        };
        store.init_schema()?;
        store.record_build_upgrade_check()?;
        Ok(store)
    }

    pub fn journal_mode(&self) -> &str {
        &self.journal_mode
    }

    pub fn store_dir(&self) -> &Path {
        &self.store_dir
    }

    pub fn db_path(&self) -> PathBuf {
        self.store_dir.join("state.db")
    }

    pub fn set_meta(&self, key: &str, value: &str) -> Result<(), AppError> {
        self.conn.execute(
            "INSERT INTO meta (key, value) VALUES (?1, ?2) ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            params![key, value],
        )?;
        Ok(())
    }

    pub fn get_meta(&self, key: &str) -> Result<Option<String>, AppError> {
        self.conn
            .query_row(
                "SELECT value FROM meta WHERE key = ?1",
                params![key],
                |row| row.get(0),
            )
            .optional()
            .map_err(AppError::from)
    }

    fn init_schema(&self) -> Result<(), AppError> {
        self.conn.execute_batch(
            r#"
            CREATE TABLE IF NOT EXISTS meta (
              key   TEXT PRIMARY KEY,
              value TEXT NOT NULL
            );

            CREATE TABLE IF NOT EXISTS events (
              seq        INTEGER PRIMARY KEY AUTOINCREMENT,
              id         TEXT NOT NULL UNIQUE,
              ts         TEXT NOT NULL,
              actor      TEXT NOT NULL,
              type       TEXT NOT NULL,
              entity_id  TEXT,
              payload    TEXT NOT NULL
            );

            CREATE TABLE IF NOT EXISTS sessions (
              agent_id         TEXT PRIMARY KEY,
              harness          TEXT NOT NULL,
              model            TEXT,
              worktree         TEXT NOT NULL,
              branch           TEXT,
              task_id          TEXT,
              parent_agent_id  TEXT,
              build_id         TEXT,
              observer         INTEGER NOT NULL DEFAULT 0,
              status           TEXT NOT NULL,
              is_returning     INTEGER NOT NULL DEFAULT 1,
              stop_reason      TEXT,
              stopped_at       TEXT,
              replaces_agent_id TEXT,
              blocked_reason   TEXT,
              blocked_since    TEXT,
              summary          TEXT,
              joined_at        TEXT NOT NULL,
              last_seen_at     TEXT NOT NULL,
              lease_expires_at TEXT NOT NULL
            );

            CREATE TABLE IF NOT EXISTS claims (
              id                   TEXT PRIMARY KEY,
              agent_id             TEXT NOT NULL,
              worktree             TEXT NOT NULL,
              globs_json           TEXT NOT NULL,
              exclusions_json      TEXT NOT NULL DEFAULT '[]',
              mode                 TEXT NOT NULL CHECK (mode IN ('exclusive', 'shared')),
              capacity             INTEGER,
              intent               TEXT,
              status               TEXT NOT NULL,
              ttl_seconds          INTEGER,
              created_at           TEXT NOT NULL,
              lease_expires_at     TEXT NOT NULL,
              held_by              TEXT,
              ended_at             TEXT,
              ended_by             TEXT,
              loss_reported_at     TEXT,
              takeover_notified_at TEXT
            );
            CREATE INDEX IF NOT EXISTS idx_claims_status ON claims(status, lease_expires_at);
            CREATE INDEX IF NOT EXISTS idx_claims_agent ON claims(agent_id, status);

            CREATE TABLE IF NOT EXISTS resource_queues (
              id         TEXT PRIMARY KEY,
              resource   TEXT NOT NULL,
              agent_id   TEXT NOT NULL,
              capacity   INTEGER NOT NULL,
              intent     TEXT,
              status     TEXT NOT NULL,
              created_at TEXT NOT NULL
            );
            CREATE INDEX IF NOT EXISTS idx_resource_queues ON resource_queues(resource, status, created_at);

            CREATE TABLE IF NOT EXISTS claim_release_requests (
              id              TEXT PRIMARY KEY,
              claim_id        TEXT NOT NULL,
              requester       TEXT NOT NULL,
              owner           TEXT NOT NULL,
              globs_json      TEXT NOT NULL,
              reason          TEXT NOT NULL,
              status          TEXT NOT NULL,
              timeout_seconds INTEGER NOT NULL,
              created_at      TEXT NOT NULL,
              expires_at      TEXT NOT NULL
            );
            CREATE INDEX IF NOT EXISTS idx_claim_release_owner ON claim_release_requests(owner, status);

            CREATE TABLE IF NOT EXISTS tasks (
              id              TEXT PRIMARY KEY,
              kind            TEXT NOT NULL DEFAULT 'task',
              title           TEXT NOT NULL,
              status          TEXT NOT NULL,
              owner           TEXT,
              scope_json      TEXT NOT NULL DEFAULT '[]',
              repro_cmd       TEXT,
              depends_on_json TEXT NOT NULL DEFAULT '[]',
              acceptance      TEXT,
              doc_refs_json   TEXT NOT NULL DEFAULT '[]',
              durable         INTEGER NOT NULL DEFAULT 0,
              url             TEXT,
              head            TEXT,
              base            TEXT,
              ci              TEXT,
              review          TEXT,
              reviewers_json  TEXT NOT NULL DEFAULT '[]',
              writer          TEXT,
              observed_at     TEXT,
              owner_only      INTEGER NOT NULL DEFAULT 0,
              updated_at      TEXT NOT NULL,
              updated_by      TEXT NOT NULL
            );

            CREATE TABLE IF NOT EXISTS task_notes (
              id         TEXT PRIMARY KEY,
              task_id    TEXT NOT NULL,
              author     TEXT NOT NULL,
              body       TEXT NOT NULL,
              seq        INTEGER NOT NULL,
              created_at TEXT NOT NULL
            );
            CREATE INDEX IF NOT EXISTS idx_task_notes_task ON task_notes(task_id, seq DESC);

            CREATE TABLE IF NOT EXISTS actions (
              id           TEXT PRIMARY KEY,
              seq          INTEGER NOT NULL,
              kind         TEXT NOT NULL,
              target       TEXT NOT NULL,
              actor        TEXT NOT NULL,
              sha          TEXT,
              claim_id     TEXT,
              note         TEXT,
              by_request   TEXT,
              status       TEXT NOT NULL,
              planned_at   TEXT,
              completed_at TEXT,
              created_at   TEXT NOT NULL
            );
            CREATE INDEX IF NOT EXISTS idx_actions_target_seq ON actions(target, seq DESC);
            CREATE INDEX IF NOT EXISTS idx_actions_seq ON actions(seq DESC);

            CREATE TABLE IF NOT EXISTS facts (
              id            TEXT PRIMARY KEY,
              key           TEXT NOT NULL,
              statement     TEXT NOT NULL,
              scope_json    TEXT NOT NULL DEFAULT '[]',
              evidence_json TEXT,
              doc_refs_json TEXT NOT NULL DEFAULT '[]',
              pinned        INTEGER NOT NULL DEFAULT 0,
              author        TEXT NOT NULL,
              supersedes_id TEXT,
              superseded_by TEXT,
              durable       INTEGER NOT NULL DEFAULT 0,
              created_at    TEXT NOT NULL
            );
            CREATE INDEX IF NOT EXISTS idx_facts_active_key ON facts(key) WHERE superseded_by IS NULL;

            CREATE TABLE IF NOT EXISTS messages (
              seq           INTEGER NOT NULL UNIQUE,
              id            TEXT PRIMARY KEY,
              sender        TEXT NOT NULL,
              to_json       TEXT NOT NULL,
              kind          TEXT NOT NULL,
              body          TEXT NOT NULL,
              refs_json     TEXT NOT NULL DEFAULT '[]',
              thread_id     TEXT,
              reply_to      TEXT,
              created_at    TEXT NOT NULL,
              corrects_json TEXT NOT NULL DEFAULT '[]',
              retracts_json TEXT NOT NULL DEFAULT '[]',
              corrected_by  INTEGER,
              retracted_by  INTEGER
            );
            CREATE INDEX IF NOT EXISTS idx_messages_seq ON messages(seq);

            CREATE TABLE IF NOT EXISTS proposals (
              id            TEXT PRIMARY KEY,
              key           TEXT,
              title         TEXT NOT NULL,
              body          TEXT NOT NULL,
              author        TEXT NOT NULL,
              thread_id     TEXT NOT NULL,
              scope_json    TEXT NOT NULL DEFAULT '[]',
              doc_refs_json TEXT NOT NULL DEFAULT '[]',
              votes_json    TEXT NOT NULL DEFAULT '[]',
              round         INTEGER NOT NULL DEFAULT 1,
              max_rounds    INTEGER NOT NULL DEFAULT 3,
              status        TEXT NOT NULL,
              durable       INTEGER NOT NULL DEFAULT 0,
              created_at    TEXT NOT NULL,
              updated_at    TEXT NOT NULL
            );
            CREATE INDEX IF NOT EXISTS idx_proposals_status ON proposals(status);

            CREATE TABLE IF NOT EXISTS handoffs (
              id             TEXT PRIMARY KEY,
              sender         TEXT NOT NULL,
              recipient      TEXT,
              task_id        TEXT,
              branch         TEXT,
              summary        TEXT NOT NULL,
              payload_json   TEXT NOT NULL,
              status         TEXT NOT NULL,
              durable        INTEGER NOT NULL DEFAULT 0,
              created_at     TEXT NOT NULL,
              accepted_by    TEXT,
              dismissed_by   TEXT
            );
            CREATE INDEX IF NOT EXISTS idx_handoffs_status ON handoffs(status);

            CREATE TABLE IF NOT EXISTS cursors (
              agent_id    TEXT PRIMARY KEY,
              last_seq    INTEGER NOT NULL DEFAULT 0,
              updated_at  TEXT NOT NULL
            );

            CREATE TABLE IF NOT EXISTS durable_ingest (
              rel_path    TEXT PRIMARY KEY,
              sha256      TEXT NOT NULL,
              ingested_at TEXT NOT NULL
            );

            CREATE TABLE IF NOT EXISTS ingested_files (
              path        TEXT PRIMARY KEY,
              sha256      TEXT NOT NULL,
              message_seq INTEGER NOT NULL,
              ingested_at TEXT NOT NULL
            );

            CREATE TABLE IF NOT EXISTS mcp_servers (
              pid             INTEGER PRIMARY KEY,
              transport       TEXT NOT NULL,
              build_id        TEXT NOT NULL,
              sweep_version   INTEGER,
              proc_started_at TEXT,
              started_at      TEXT NOT NULL,
              last_seen_at    TEXT NOT NULL,
              last_agent_id   TEXT
            );
            CREATE INDEX IF NOT EXISTS idx_mcp_servers_seen ON mcp_servers(last_seen_at DESC);

            CREATE TABLE IF NOT EXISTS telemetry (
              id                 INTEGER PRIMARY KEY AUTOINCREMENT,
              ts                 TEXT NOT NULL,
              agent_id           TEXT,
              harness            TEXT,
              surface            TEXT NOT NULL,
              op                 TEXT NOT NULL,
              request_tokens     INTEGER NOT NULL DEFAULT 0,
              response_tokens    INTEGER NOT NULL DEFAULT 0,
              unbounded_tokens   INTEGER NOT NULL DEFAULT 0,
              saved_tokens_exact INTEGER NOT NULL DEFAULT 0,
              outcome            TEXT NOT NULL DEFAULT 'ok',
              signals_json       TEXT NOT NULL DEFAULT '{}'
            );
            CREATE INDEX IF NOT EXISTS idx_telemetry_ts ON telemetry(ts);
            CREATE INDEX IF NOT EXISTS idx_telemetry_agent ON telemetry(agent_id, ts);

            CREATE TABLE IF NOT EXISTS message_reads (
              agent_id TEXT NOT NULL,
              seq      INTEGER NOT NULL,
              PRIMARY KEY (agent_id, seq)
            );

            CREATE TABLE IF NOT EXISTS message_acks (
              seq      INTEGER NOT NULL,
              agent_id TEXT NOT NULL,
              acked_at TEXT NOT NULL,
              PRIMARY KEY (seq, agent_id)
            );

            -- What a harness hook has already put in front of an agent, per surface.
            -- Separate from `cursors`: showing an alert must not mark anything read.
            CREATE TABLE IF NOT EXISTS hook_marks (
              agent_id    TEXT NOT NULL,
              surface     TEXT NOT NULL,
              shown_seq   INTEGER NOT NULL DEFAULT 0,
              fingerprint TEXT,
              updated_at  TEXT NOT NULL,
              PRIMARY KEY (agent_id, surface)
            );

            CREATE TABLE IF NOT EXISTS holds (
              id          TEXT PRIMARY KEY,
              target      TEXT NOT NULL,
              holder      TEXT NOT NULL,
              reason      TEXT NOT NULL,
              until_at    TEXT,
              status      TEXT NOT NULL,
              created_at  TEXT NOT NULL,
              cleared_at  TEXT,
              cleared_by  TEXT
            );
            CREATE INDEX IF NOT EXISTS idx_holds_status_target ON holds(status, target);
            "#,
        )?;

        // Idempotent column migrations for any older v0.1 DBs.
        self.ensure_column("claims", "ttl_seconds", "INTEGER")?;
        self.ensure_column("claims", "held_by", "TEXT")?;
        self.ensure_column("claims", "exclusions_json", "TEXT NOT NULL DEFAULT '[]'")?;
        self.ensure_column("claims", "capacity", "INTEGER")?;
        self.ensure_column("claims", "ended_at", "TEXT")?;
        self.ensure_column("claims", "ended_by", "TEXT")?;
        self.ensure_column("claims", "loss_reported_at", "TEXT")?;
        self.ensure_column("claims", "takeover_notified_at", "TEXT")?;
        self.ensure_column("claims", "external_advisory_acked_at", "TEXT")?;
        self.ensure_column("claims", "external_advisory_acked_by", "TEXT")?;
        self.ensure_column("tasks", "kind", "TEXT NOT NULL DEFAULT 'task'")?;
        self.ensure_column("tasks", "scope_json", "TEXT NOT NULL DEFAULT '[]'")?;
        self.ensure_column("tasks", "repro_cmd", "TEXT")?;
        self.ensure_column("tasks", "doc_refs_json", "TEXT NOT NULL DEFAULT '[]'")?;
        self.ensure_column("tasks", "url", "TEXT")?;
        self.ensure_column("tasks", "head", "TEXT")?;
        self.ensure_column("tasks", "base", "TEXT")?;
        self.ensure_column("tasks", "ci", "TEXT")?;
        self.ensure_column("tasks", "review", "TEXT")?;
        self.ensure_column("tasks", "reviewers_json", "TEXT NOT NULL DEFAULT '[]'")?;
        self.ensure_column("tasks", "writer", "TEXT")?;
        self.ensure_column("tasks", "observed_at", "TEXT")?;
        self.ensure_column("tasks", "owner_only", "INTEGER NOT NULL DEFAULT 0")?;
        self.ensure_column("facts", "doc_refs_json", "TEXT NOT NULL DEFAULT '[]'")?;
        self.ensure_column("facts", "pinned", "INTEGER NOT NULL DEFAULT 0")?;
        self.ensure_column("sessions", "parent_agent_id", "TEXT")?;
        self.ensure_column("sessions", "build_id", "TEXT")?;
        self.ensure_column("sessions", "observer", "INTEGER NOT NULL DEFAULT 0")?;
        self.ensure_column("sessions", "blocked_reason", "TEXT")?;
        self.ensure_column("sessions", "blocked_since", "TEXT")?;
        self.ensure_column("sessions", "is_returning", "INTEGER NOT NULL DEFAULT 1")?;
        self.ensure_column("sessions", "stop_reason", "TEXT")?;
        self.ensure_column("sessions", "stopped_at", "TEXT")?;
        self.ensure_column("sessions", "replaces_agent_id", "TEXT")?;
        self.ensure_column("mcp_servers", "sweep_version", "INTEGER")?;
        self.ensure_column("mcp_servers", "proc_started_at", "TEXT")?;
        self.ensure_column("messages", "thread_id", "TEXT")?;
        self.ensure_column("messages", "reply_to", "TEXT")?;
        self.ensure_column("messages", "corrects_json", "TEXT NOT NULL DEFAULT '[]'")?;
        self.ensure_column("messages", "retracts_json", "TEXT NOT NULL DEFAULT '[]'")?;
        self.ensure_column("messages", "corrected_by", "INTEGER")?;
        self.ensure_column("messages", "retracted_by", "INTEGER")?;
        self.ensure_column("handoffs", "dismissed_by", "TEXT")?;
        self.conn.execute_batch(
            "CREATE INDEX IF NOT EXISTS idx_messages_thread ON messages(thread_id, seq);",
        )?;
        let existing_schema = self
            .get_meta("schema_version")?
            .and_then(|s| s.parse::<u32>().ok())
            .unwrap_or(0);
        let target_schema = existing_schema.max(crate::SCHEMA_VERSION);
        self.set_meta("schema_version", &target_schema.to_string())?;
        self.conn.execute(
            "INSERT OR IGNORE INTO meta (key, value) VALUES ('min_compatible_schema', '1')",
            [],
        )?;
        Ok(())
    }

    fn record_build_upgrade_check(&self) -> Result<(), AppError> {
        let cur_build = crate::build_version();
        let cur_rank = crate::build_rank();
        let prev_build = self.get_meta("latest_build")?;
        let prev_rank = self.get_meta("latest_build_rank")?;

        match (prev_build, prev_rank) {
            (None, _) => {
                self.set_meta("latest_build", &cur_build)?;
                self.set_meta("latest_build_rank", &cur_rank)?;
            }
            (Some(pb), Some(pr)) if cur_build != pb && cur_rank > pr => {
                self.set_meta("latest_build", &cur_build)?;
                self.set_meta("latest_build_rank", &cur_rank)?;
                self.append_event(
                    "system",
                    "parley.upgraded",
                    None,
                    &serde_json::json!({ "from_build": pb, "to_build": cur_build }),
                )?;
            }
            (Some(pb), None) if cur_build != pb => {
                self.set_meta("latest_build", &cur_build)?;
                self.set_meta("latest_build_rank", &cur_rank)?;
                self.append_event(
                    "system",
                    "parley.upgraded",
                    None,
                    &serde_json::json!({ "from_build": pb, "to_build": cur_build }),
                )?;
            }
            _ => {}
        }
        let existing_sweep = self
            .get_meta("sweep_rules_version")?
            .and_then(|s| s.parse::<u32>().ok())
            .unwrap_or(0);
        if crate::SWEEP_RULES_VERSION > existing_sweep {
            self.set_meta(
                "sweep_rules_version",
                &crate::SWEEP_RULES_VERSION.to_string(),
            )?;
        }
        Ok(())
    }

    pub fn stored_sweep_rules_version(&self) -> Result<u32, AppError> {
        Ok(self
            .get_meta("sweep_rules_version")?
            .and_then(|s| s.parse::<u32>().ok())
            .unwrap_or(crate::SWEEP_RULES_VERSION))
    }

    pub fn is_sweep_outdated(&self) -> Result<bool, AppError> {
        Ok(self.stored_sweep_rules_version()? > crate::SWEEP_RULES_VERSION)
    }

    pub fn upgrade_notice_for_current_build(&self) -> Result<Option<String>, AppError> {
        let cur_build = crate::build_version();
        let cur_rank = crate::build_rank();
        let Some(latest_build) = self.get_meta("latest_build")? else {
            return Ok(None);
        };
        let Some(latest_rank) = self.get_meta("latest_build_rank")? else {
            return Ok(None);
        };
        if latest_build != cur_build && cur_rank < latest_rank {
            Ok(Some(format!(
                "Parley was upgraded to `{latest_build}`, and this session is on `{cur_build}`. Restart or reconnect to pick up the new build."
            )))
        } else {
            Ok(None)
        }
    }

    fn has_upgrade_event_since(&self, since_seq: i64) -> Result<bool, AppError> {
        let count: i64 = self.conn.query_row(
            "SELECT COUNT(*) FROM events WHERE seq > ?1 AND type = 'parley.upgraded'",
            params![since_seq],
            |row| row.get(0),
        )?;
        Ok(count > 0)
    }

    fn ensure_column(&self, table: &str, column: &str, col_def: &str) -> Result<(), AppError> {
        let pragma = format!("PRAGMA table_info({table})");
        let mut stmt = self.conn.prepare(&pragma)?;
        let exists = stmt
            .query_map([], |row| row.get::<_, String>(1))?
            .filter_map(|r| r.ok())
            .any(|name| name == column);
        if !exists {
            let alter = format!("ALTER TABLE {table} ADD COLUMN {column} {col_def}");
            self.conn.execute(&alter, [])?;
        }
        Ok(())
    }

    pub fn append_event(
        &self,
        actor: &str,
        event_type: &str,
        entity_id: Option<&str>,
        payload: &serde_json::Value,
    ) -> Result<i64, AppError> {
        let id = new_ulid();
        let ts = fmt_ts(now_utc());
        let payload_str = serde_json::to_string(payload)
            .map_err(|e| AppError::Internal(anyhow::anyhow!("serialize event: {e}")))?;
        self.conn.execute(
            "INSERT INTO events (id, ts, actor, type, entity_id, payload) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![id, ts, actor, event_type, entity_id, payload_str],
        )?;
        Ok(self.conn.last_insert_rowid())
    }

    /// Best-effort insert of one telemetry sample into `telemetry` (never fails caller ops).
    pub fn record_telemetry(&self, rec: &crate::telemetry::TelemetryRecord) {
        let signals_json = serde_json::to_string(&rec.signals).unwrap_or_else(|_| "{}".to_string());
        let _ = self.conn.execute(
            "INSERT INTO telemetry (
                ts, agent_id, harness, surface, op,
                request_tokens, response_tokens, unbounded_tokens, saved_tokens_exact,
                outcome, signals_json
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
            params![
                rec.ts,
                rec.agent_id,
                rec.harness,
                rec.surface,
                rec.op,
                rec.request_tokens as i64,
                rec.response_tokens as i64,
                rec.unbounded_tokens as i64,
                rec.saved_tokens_exact as i64,
                rec.outcome,
                signals_json,
            ],
        );
    }

    pub fn sweep_leases(&self, now: DateTime<Utc>) -> Result<(), AppError> {
        if self.is_sweep_outdated()? {
            return Ok(());
        }
        let sweeper_build = crate::build_version();
        let grace = Duration::seconds(self.config.leases.stale_grace_seconds);
        let cutoff = fmt_ts(now - grace);

        let mut stmt = self.conn.prepare(
            "SELECT agent_id FROM sessions WHERE status IN ('active', 'stale') AND lease_expires_at < ?1",
        )?;
        let expired_agents: Vec<String> = stmt
            .query_map(params![cutoff], |row| row.get(0))?
            .collect::<Result<Vec<_>, _>>()?;

        for agent_id in expired_agents {
            self.conn.execute(
                "UPDATE sessions SET status = 'expired' WHERE agent_id = ?1",
                params![agent_id],
            )?;
            self.append_event(
                "system",
                "session.expired",
                Some(&agent_id),
                &serde_json::json!({ "agent_id": agent_id, "sweeper_build": sweeper_build }),
            )?;
        }

        let mut claim_stmt = self.conn.prepare(
            "SELECT id, agent_id, globs_json, lease_expires_at FROM claims \
             WHERE status IN ('active', 'stale') AND lease_expires_at < ?1 \
             AND agent_id NOT IN (SELECT agent_id FROM sessions WHERE status IN ('blocked', 'away'))",
        )?;
        let expired_claims: Vec<(String, String, String, String)> = claim_stmt
            .query_map(params![cutoff], |row| {
                Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
            })?
            .collect::<Result<Vec<_>, _>>()?;

        let ended_at_str = fmt_ts(now);
        for (claim_id, owner, globs_json, lease_expires_at) in expired_claims {
            let n = self.conn.execute(
                "UPDATE claims SET status = 'expired', ended_at = ?2, ended_by = 'system' WHERE id = ?1 AND status IN ('active', 'stale')",
                params![claim_id, ended_at_str],
            )?;
            if n > 0 {
                let globs: Vec<String> = serde_json::from_str(&globs_json).unwrap_or_default();
                self.append_event(
                    "system",
                    "claim.expired",
                    Some(&claim_id),
                    &serde_json::json!({
                        "agent_id": owner,
                        "globs": globs,
                        "lease_expires_at": lease_expires_at,
                        "sweeper_build": sweeper_build,
                    }),
                )?;
                let _ = self.notify_next_resource_waiters(&globs);
            }
        }

        self.sweep_handoffs(now)?;
        self.sweep_release_requests(now)?;

        Ok(())
    }

    pub fn sweep_handoffs(&self, now: DateTime<Utc>) -> Result<(), AppError> {
        let ttl = self.config.leases.handoff_ttl_seconds;
        if ttl <= 0 {
            return Ok(());
        }
        let sweeper_build = crate::build_version();
        let cutoff = fmt_ts(now - Duration::seconds(ttl));
        let mut stmt = self.conn.prepare(
            "SELECT payload_json, status, durable, accepted_by, dismissed_by FROM handoffs WHERE status = 'pending' AND created_at <= ?1",
        )?;
        let rows = stmt
            .query_map(params![cutoff], Self::read_handoff_tuple)?
            .collect::<Result<Vec<_>, _>>()?;

        for row in rows {
            let mut h = Self::decode_handoff_row(row)?;
            h.status = "expired".to_string();
            let updated_json =
                serde_json::to_string(&h).map_err(|e| AppError::Internal(anyhow::anyhow!(e)))?;
            self.conn.execute(
                "UPDATE handoffs SET status = 'expired', payload_json = ?2 WHERE id = ?1",
                params![h.id, updated_json],
            )?;
            self.append_event(
                "system",
                "handoff.expired",
                Some(&h.id),
                &serde_json::json!({
                    "from": h.from,
                    "to": h.to,
                    "task_id": h.task_id,
                    "sweeper_build": sweeper_build,
                }),
            )?;
        }
        Ok(())
    }

    /// Renews active/stale claims for `agent_id` using each claim's stored `ttl_seconds`
    /// (falling back to config default), without ever shortening an existing longer lease.
    fn renew_agent_claims(&self, agent_id: &str, now: DateTime<Utc>) -> Result<(), AppError> {
        let mut stmt = self.conn.prepare(
            "SELECT id, lease_expires_at, ttl_seconds FROM claims WHERE agent_id = ?1 AND status IN ('active', 'stale')",
        )?;
        let rows: Vec<(String, String, Option<i64>)> = stmt
            .query_map(params![agent_id], |row| {
                Ok((row.get(0)?, row.get(1)?, row.get(2)?))
            })?
            .collect::<Result<Vec<_>, _>>()?;

        let default_ttl = self.config.leases.claim_ttl_seconds.max(1);
        for (id, cur_exp_str, claim_ttl) in rows {
            let ttl = claim_ttl.unwrap_or(default_ttl).max(1);
            let candidate = now + Duration::seconds(ttl);
            let current = parse_ts(&cur_exp_str).unwrap_or(now);
            let new_exp = current.max(candidate);
            self.conn.execute(
                "UPDATE claims SET lease_expires_at = ?1, status = 'active' WHERE id = ?2",
                params![fmt_ts(new_exp), id],
            )?;
        }
        Ok(())
    }

    fn effective_status(
        &self,
        stored_status: &str,
        lease_expires_at: &str,
        now: DateTime<Utc>,
    ) -> String {
        if stored_status != "active" {
            return stored_status.to_string();
        }
        let Ok(exp) = parse_ts(lease_expires_at) else {
            return stored_status.to_string();
        };
        if now <= exp {
            return "active".to_string();
        }
        let grace = Duration::seconds(self.config.leases.stale_grace_seconds);
        if now <= exp + grace {
            "stale".to_string()
        } else {
            "expired".to_string()
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn upsert_session(
        &self,
        agent_id: &str,
        harness: &str,
        model: Option<&str>,
        worktree: &str,
        branch: Option<&str>,
        task_id: Option<&str>,
        summary: Option<&str>,
        parent_agent_id: Option<&str>,
        ttl_seconds: Option<i64>,
        renew_claims: bool,
        observer: Option<bool>,
    ) -> Result<Session, AppError> {
        let now = now_utc();
        self.sweep_leases(now)?;

        let ttl = ttl_seconds.unwrap_or(self.config.leases.session_ttl_seconds);
        let now_str = fmt_ts(now);
        let exp_str = fmt_ts(now + Duration::seconds(ttl.max(1)));

        struct ExistingSessionRow {
            harness: String,
            status: String,
            joined_at: String,
            model: Option<String>,
            task_id: Option<String>,
            summary: Option<String>,
            parent_agent_id: Option<String>,
            observer: bool,
            worktree: String,
            branch: Option<String>,
            replaces_agent_id: Option<String>,
        }
        let existing: Option<ExistingSessionRow> = self
            .conn
            .query_row(
                "SELECT harness, status, joined_at, model, task_id, summary, parent_agent_id, observer, worktree, branch, replaces_agent_id FROM sessions WHERE agent_id = ?1",
                params![agent_id],
                |row| {
                    Ok(ExistingSessionRow {
                        harness: row.get(0)?,
                        status: row.get(1)?,
                        joined_at: row.get(2)?,
                        model: row.get(3)?,
                        task_id: row.get(4)?,
                        summary: row.get(5)?,
                        parent_agent_id: row.get(6)?,
                        observer: row.get::<_, i64>(7)? != 0,
                        worktree: row.get(8)?,
                        branch: row.get(9)?,
                        replaces_agent_id: row.get(10)?,
                    })
                },
            )
            .optional()?;

        // A live session whose worktree stayed the same but whose branch moved means
        // someone (possibly a peer sharing the checkout) switched the branch under it.
        let branch_change: Option<BranchChange> = existing.as_ref().and_then(|prev| {
            let live = prev.status == "active" || prev.status == "stale";
            (live && prev.worktree == worktree && prev.branch.as_deref() != branch)
                .then(|| (prev.branch.clone(), branch.map(str::to_string)))
        });

        let (
            final_harness,
            joined_at,
            is_new_join,
            final_model,
            final_task,
            final_summary,
            final_parent,
            final_observer,
            final_replaces,
        ) = match existing {
            Some(prev) => {
                let rejoined =
                    prev.status == "left" || prev.status == "expired" || prev.status == "stopped";
                let kept_harness = if harness == "other" && prev.harness != "other" {
                    prev.harness
                } else {
                    harness.to_string()
                };
                // Preserve `task_id` and `parent_agent_id` across leaves/expirations so subagents
                // keep their hierarchy and proposal quorum role; clear exit summary on explicit leave/stop.
                let next_summary = if prev.status == "left" || prev.status == "stopped" {
                    summary.map(str::to_string)
                } else {
                    summary.map(str::to_string).or(prev.summary)
                };
                let next_observer = match observer {
                    Some(v) => v,
                    None if rejoined => false,
                    None => prev.observer,
                };
                (
                    kept_harness,
                    if rejoined {
                        now_str.clone()
                    } else {
                        prev.joined_at
                    },
                    rejoined,
                    model.map(str::to_string).or(prev.model),
                    task_id.map(str::to_string).or(prev.task_id),
                    next_summary,
                    parent_agent_id.map(str::to_string).or(prev.parent_agent_id),
                    next_observer,
                    prev.replaces_agent_id,
                )
            }
            None => (
                harness.to_string(),
                now_str.clone(),
                true,
                model.map(str::to_string),
                task_id.map(str::to_string),
                summary.map(str::to_string),
                parent_agent_id.map(str::to_string),
                observer.unwrap_or(false),
                None,
            ),
        };

        let build_id = crate::build_version();
        let observer_int: i64 = i64::from(final_observer);
        self.conn.execute(
            r#"
            INSERT INTO sessions (agent_id, harness, model, worktree, branch, task_id, parent_agent_id, build_id, observer, status, is_returning, stop_reason, stopped_at, blocked_reason, blocked_since, summary, joined_at, last_seen_at, lease_expires_at)
            VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?12, ?13, 'active', 1, NULL, NULL, NULL, NULL, ?8, ?9, ?10, ?11)
            ON CONFLICT(agent_id) DO UPDATE SET
              harness = excluded.harness,
              model = excluded.model,
              worktree = excluded.worktree,
              branch = excluded.branch,
              task_id = excluded.task_id,
              parent_agent_id = excluded.parent_agent_id,
              build_id = excluded.build_id,
              observer = excluded.observer,
              status = 'active',
              is_returning = 1,
              stop_reason = NULL,
              stopped_at = NULL,
              blocked_reason = NULL,
              blocked_since = NULL,
              summary = excluded.summary,
              joined_at = excluded.joined_at,
              last_seen_at = excluded.last_seen_at,
              lease_expires_at = excluded.lease_expires_at
            "#,
            params![
                agent_id,
                final_harness,
                final_model,
                worktree,
                branch,
                final_task,
                final_parent,
                final_summary,
                joined_at,
                now_str,
                exp_str,
                build_id,
                observer_int
            ],
        )?;

        if renew_claims {
            self.renew_agent_claims(agent_id, now)?;
        }

        if let Some((from, to)) = &branch_change {
            self.append_event(
                agent_id,
                "session.branch_changed",
                Some(agent_id),
                &serde_json::json!({ "worktree": worktree, "from": from, "to": to }),
            )?;
        }

        let ev_type = if is_new_join {
            "session.joined"
        } else {
            "session.renewed"
        };
        self.append_event(
            agent_id,
            ev_type,
            Some(agent_id),
            &serde_json::json!({
                "harness": final_harness,
                "branch": branch,
                "task_id": final_task,
                "parent_agent_id": final_parent,
                "observer": final_observer
            }),
        )?;

        Ok(Session {
            agent_id: agent_id.to_string(),
            harness: final_harness,
            model: final_model,
            worktree: worktree.to_string(),
            branch: branch.map(str::to_string),
            task_id: final_task,
            parent_agent_id: final_parent,
            build_id: Some(build_id),
            observer: final_observer,
            status: "active".to_string(),
            returning: true,
            stop_reason: None,
            stopped_at: None,
            replaces_agent_id: final_replaces,
            blocked_reason: None,
            blocked_since: None,
            summary: final_summary,
            joined_at,
            last_seen_at: now_str,
            lease_expires_at: exp_str,
        })
    }

    pub fn leave_session(&self, agent_id: &str, summary: Option<&str>) -> Result<usize, AppError> {
        self.leave_session_detailed(agent_id, summary, false, false, None)
    }

    pub fn leave_session_with_options(
        &self,
        agent_id: &str,
        summary: Option<&str>,
        keep_claims: bool,
    ) -> Result<usize, AppError> {
        self.leave_session_detailed(agent_id, summary, keep_claims, false, None)
    }

    pub fn leave_session_detailed(
        &self,
        agent_id: &str,
        summary: Option<&str>,
        keep_claims: bool,
        final_stop: bool,
        reason: Option<&str>,
    ) -> Result<usize, AppError> {
        let now_str = fmt_ts(now_utc());
        let stop_reason = if final_stop {
            reason
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .or_else(|| summary.map(str::trim).filter(|s| !s.is_empty()))
                .map(str::to_string)
        } else {
            None
        };
        let next_status = if final_stop { "stopped" } else { "left" };
        let returning_int: i64 = i64::from(!final_stop);
        let stopped_at = final_stop.then(|| now_str.clone());
        self.conn.execute_batch("SAVEPOINT sp_leave;")?;
        let mut released_globs: Vec<String> = Vec::new();
        let res = (|| -> Result<usize, AppError> {
            let released = if keep_claims {
                0
            } else {
                let mut stmt = self.conn.prepare(
                    "SELECT id, globs_json FROM claims WHERE agent_id = ?1 AND status IN ('active', 'stale') AND held_by IS NULL",
                )?;
                let targets: Vec<(String, String)> = stmt
                    .query_map(params![agent_id], |row| Ok((row.get(0)?, row.get(1)?)))?
                    .collect::<Result<Vec<_>, _>>()?;
                let mut count = 0usize;
                for (id, globs_json) in targets {
                    let n = self.conn.execute(
                        "UPDATE claims SET status = 'released', ended_at = ?2, ended_by = ?3 WHERE id = ?1 AND status IN ('active', 'stale')",
                        params![id, now_str, agent_id],
                    )?;
                    if n > 0 {
                        count += n;
                        let globs: Vec<String> =
                            serde_json::from_str(&globs_json).unwrap_or_default();
                        released_globs.extend(globs.iter().cloned());
                        self.append_event(
                            agent_id,
                            "claim.released",
                            Some(&id),
                            &serde_json::json!({ "globs": globs, "reason": "leave" }),
                        )?;
                    }
                }
                count
            };
            self.conn.execute(
                "UPDATE resource_queues SET status = 'cancelled' WHERE agent_id = ?1 AND status = 'waiting'",
                params![agent_id],
            )?;
            self.conn.execute(
                "UPDATE sessions
                 SET status = ?4, is_returning = ?5, stop_reason = ?6, stopped_at = ?7,
                     blocked_reason = NULL, blocked_since = NULL, last_seen_at = ?2,
                     summary = COALESCE(?3, summary)
                 WHERE agent_id = ?1",
                params![
                    agent_id,
                    now_str,
                    summary,
                    next_status,
                    returning_int,
                    stop_reason,
                    stopped_at,
                ],
            )?;
            self.append_event(
                agent_id,
                "session.left",
                Some(agent_id),
                &serde_json::json!({
                    "released_claims": released,
                    "keep_claims": keep_claims,
                    "summary": summary,
                    "final": final_stop,
                    "returning": !final_stop,
                    "stop_reason": stop_reason,
                }),
            )?;
            Ok(released)
        })();
        match res {
            Ok(released) => {
                self.conn.execute_batch("RELEASE SAVEPOINT sp_leave;")?;
                let _ = self.notify_next_resource_waiters(&released_globs);
                Ok(released)
            }
            Err(err) => {
                let _ = self
                    .conn
                    .execute_batch("ROLLBACK TO SAVEPOINT sp_leave; RELEASE SAVEPOINT sp_leave;");
                Err(err)
            }
        }
    }

    pub fn get_session(&self, agent_id: &str) -> Result<Option<Session>, AppError> {
        let now = now_utc();
        let mut s: Option<Session> = self
            .conn
            .query_row(
                "SELECT agent_id, harness, model, worktree, branch, task_id, status, summary, joined_at, last_seen_at, lease_expires_at, parent_agent_id, build_id, observer, blocked_reason, blocked_since, is_returning, stop_reason, stopped_at, replaces_agent_id FROM sessions WHERE agent_id = ?1",
                params![agent_id],
                |row| {
                    Ok(Session {
                        agent_id: row.get(0)?,
                        harness: row.get(1)?,
                        model: row.get(2)?,
                        worktree: row.get(3)?,
                        branch: row.get(4)?,
                        task_id: row.get(5)?,
                        status: row.get(6)?,
                        returning: row.get::<_, i64>(16)? != 0,
                        stop_reason: row.get(17)?,
                        stopped_at: row.get(18)?,
                        replaces_agent_id: row.get(19)?,
                        blocked_reason: row.get(14)?,
                        blocked_since: row.get(15)?,
                        summary: row.get(7)?,
                        joined_at: row.get(8)?,
                        last_seen_at: row.get(9)?,
                        lease_expires_at: row.get(10)?,
                        parent_agent_id: row.get(11)?,
                        build_id: row.get(12)?,
                        observer: row.get::<_, i64>(13)? != 0,
                    })
                },
            )
            .optional()?;
        if let Some(ref mut sess) = s {
            sess.status = self.effective_status(&sess.status, &sess.lease_expires_at, now);
        }
        Ok(s)
    }

    fn set_session_hold_status(
        &self,
        agent_id: &str,
        harness: &str,
        worktree: &str,
        branch: Option<&str>,
        target_status: &str,
        reason: &str,
    ) -> Result<Session, AppError> {
        let now = now_utc();
        let now_str = fmt_ts(now);
        if self.get_session(agent_id)?.is_none() {
            self.upsert_session(
                agent_id, harness, None, worktree, branch, None, None, None, None, false, None,
            )?;
        }
        self.conn.execute(
            "UPDATE sessions SET status = ?2, blocked_reason = ?3, blocked_since = COALESCE(blocked_since, ?4), last_seen_at = ?4 WHERE agent_id = ?1",
            params![agent_id, target_status, reason, now_str],
        )?;
        self.renew_agent_claims(agent_id, now)?;
        let event_type = format!("session.{target_status}");
        self.append_event(
            agent_id,
            &event_type,
            Some(agent_id),
            &serde_json::json!({ "reason": reason }),
        )?;
        self.get_session(agent_id)?.ok_or_else(|| {
            AppError::Internal(anyhow::anyhow!(
                "session `{agent_id}` missing after {target_status} update"
            ))
        })
    }

    pub fn set_session_blocked(
        &self,
        agent_id: &str,
        harness: &str,
        worktree: &str,
        branch: Option<&str>,
        reason: &str,
    ) -> Result<Session, AppError> {
        let reason_trimmed = reason.trim();
        let final_reason = if reason_trimmed.is_empty() {
            "waiting on human input"
        } else {
            reason_trimmed
        };
        self.set_session_hold_status(agent_id, harness, worktree, branch, "blocked", final_reason)
    }

    pub fn set_session_away(
        &self,
        agent_id: &str,
        harness: &str,
        worktree: &str,
        branch: Option<&str>,
        reason: Option<&str>,
    ) -> Result<Session, AppError> {
        let final_reason = reason
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("away between turns");
        self.set_session_hold_status(agent_id, harness, worktree, branch, "away", final_reason)
    }

    pub fn clear_session_blocked(&self, agent_id: &str) -> Result<bool, AppError> {
        let now = now_utc();
        let now_str = fmt_ts(now);
        let exp = fmt_ts(now + Duration::seconds(self.config.leases.session_ttl_seconds.max(1)));
        let n = self.conn.execute(
            "UPDATE sessions SET status = 'active', blocked_reason = NULL, blocked_since = NULL, last_seen_at = ?2, lease_expires_at = ?3 WHERE agent_id = ?1 AND status = 'blocked'",
            params![agent_id, now_str, exp],
        )?;
        if n > 0 {
            self.renew_agent_claims(agent_id, now)?;
            self.append_event(
                agent_id,
                "session.unblocked",
                Some(agent_id),
                &serde_json::json!({}),
            )?;
        }
        Ok(n > 0)
    }

    /// Extends the lease of an already-active session without emitting an event.
    /// Returns `false` (and does nothing) when the session is missing, not active, or
    /// its worktree/branch changed — callers then fall back to [`Store::upsert_session`].
    pub fn renew_session_quiet(
        &self,
        agent_id: &str,
        worktree: &str,
        branch: Option<&str>,
    ) -> Result<bool, AppError> {
        let now = now_utc();
        let exp = fmt_ts(now + Duration::seconds(self.config.leases.session_ttl_seconds.max(1)));
        let build_id = crate::build_version();
        let n = self.conn.execute(
            "UPDATE sessions SET status = 'active', blocked_reason = NULL, blocked_since = NULL, last_seen_at = ?1, lease_expires_at = ?2, build_id = ?3 \
             WHERE agent_id = ?4 AND status IN ('active', 'blocked', 'away') AND worktree = ?5 AND branch IS ?6",
            params![fmt_ts(now), exp, build_id, agent_id, worktree, branch],
        )?;
        if n > 0 {
            self.renew_agent_claims(agent_id, now)?;
        }
        Ok(n > 0)
    }

    pub fn list_sessions(&self, include_inactive: bool) -> Result<Vec<Session>, AppError> {
        let now = now_utc();
        self.sweep_leases(now)?;

        let sql = if include_inactive {
            "SELECT agent_id, harness, model, worktree, branch, task_id, status, summary, joined_at, last_seen_at, lease_expires_at, parent_agent_id, build_id, observer, blocked_reason, blocked_since, is_returning, stop_reason, stopped_at, replaces_agent_id FROM sessions ORDER BY last_seen_at DESC"
        } else {
            "SELECT agent_id, harness, model, worktree, branch, task_id, status, summary, joined_at, last_seen_at, lease_expires_at, parent_agent_id, build_id, observer, blocked_reason, blocked_since, is_returning, stop_reason, stopped_at, replaces_agent_id FROM sessions WHERE status IN ('active', 'stale', 'blocked', 'away') ORDER BY last_seen_at DESC"
        };
        let mut stmt = self.conn.prepare(sql)?;
        let rows = stmt
            .query_map([], |row| {
                Ok(Session {
                    agent_id: row.get(0)?,
                    harness: row.get(1)?,
                    model: row.get(2)?,
                    worktree: row.get(3)?,
                    branch: row.get(4)?,
                    task_id: row.get(5)?,
                    status: row.get(6)?,
                    returning: row.get::<_, i64>(16)? != 0,
                    stop_reason: row.get(17)?,
                    stopped_at: row.get(18)?,
                    replaces_agent_id: row.get(19)?,
                    blocked_reason: row.get(14)?,
                    blocked_since: row.get(15)?,
                    summary: row.get(7)?,
                    joined_at: row.get(8)?,
                    last_seen_at: row.get(9)?,
                    lease_expires_at: row.get(10)?,
                    parent_agent_id: row.get(11)?,
                    build_id: row.get(12)?,
                    observer: row.get::<_, i64>(13)? != 0,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;

        let mut out = Vec::new();
        for mut s in rows {
            s.status = self.effective_status(&s.status, &s.lease_expires_at, now);
            if include_inactive
                || s.status == "active"
                || s.status == "stale"
                || s.status == "blocked"
                || s.status == "away"
            {
                out.push(s);
            }
        }
        Ok(out)
    }

    pub fn list_claims(&self, include_inactive: bool) -> Result<Vec<Claim>, AppError> {
        let now = now_utc();
        self.sweep_leases(now)?;

        let sql = if include_inactive {
            "SELECT id, agent_id, worktree, globs_json, exclusions_json, mode, capacity, intent, status, ttl_seconds, created_at, lease_expires_at, held_by FROM claims ORDER BY created_at DESC"
        } else {
            "SELECT id, agent_id, worktree, globs_json, exclusions_json, mode, capacity, intent, status, ttl_seconds, created_at, lease_expires_at, held_by FROM claims WHERE status IN ('active', 'stale') ORDER BY created_at DESC"
        };
        let mut stmt = self.conn.prepare(sql)?;
        let rows = stmt
            .query_map([], |row| {
                let globs_json: String = row.get(3)?;
                let exclusions_json: String = row.get(4)?;
                let cap_opt: Option<i64> = row.get(6)?;
                let globs: Vec<String> = serde_json::from_str(&globs_json).unwrap_or_default();
                let exclusions: Vec<String> =
                    serde_json::from_str(&exclusions_json).unwrap_or_default();
                Ok(Claim {
                    id: row.get(0)?,
                    agent_id: row.get(1)?,
                    worktree: row.get(2)?,
                    globs,
                    exclusions,
                    mode: row.get(5)?,
                    capacity: cap_opt.and_then(|v| u32::try_from(v).ok()),
                    intent: row.get(7)?,
                    held_by: row.get(12)?,
                    status: row.get(8)?,
                    ttl_seconds: row.get(9)?,
                    created_at: row.get(10)?,
                    lease_expires_at: row.get(11)?,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;

        let mut stmt_blocked = self
            .conn
            .prepare("SELECT agent_id FROM sessions WHERE status IN ('blocked', 'away')")?;
        let blocked_agents: std::collections::HashSet<String> = stmt_blocked
            .query_map([], |row| row.get(0))?
            .collect::<Result<Vec<_>, _>>()?
            .into_iter()
            .collect();

        let mut out = Vec::new();
        for mut c in rows {
            if blocked_agents.contains(&c.agent_id) && (c.status == "active" || c.status == "stale")
            {
                c.status = "active".to_string();
            } else {
                c.status = self.effective_status(&c.status, &c.lease_expires_at, now);
            }
            if include_inactive || c.status == "active" || c.status == "stale" {
                out.push(c);
            }
        }
        Ok(out)
    }

    /// Finds claim overlaps against other agents' active/stale claims.
    pub fn find_conflicts_for_globs(
        &self,
        agent_id: &str,
        incoming_globs: &[String],
        incoming_mode: &str,
    ) -> Result<Vec<Conflict>, AppError> {
        self.find_conflicts_for_globs_excluding(agent_id, incoming_globs, &[], incoming_mode)
    }

    /// Like [`Self::find_conflicts_for_globs`], for a scope that has parts carved out of it
    /// (`incoming_exclusions`): another agent's claim on a carved-out path is not a conflict.
    pub fn find_conflicts_for_globs_excluding(
        &self,
        agent_id: &str,
        incoming_globs: &[String],
        incoming_exclusions: &[String],
        incoming_mode: &str,
    ) -> Result<Vec<Conflict>, AppError> {
        let active_claims = self.list_claims(false)?;
        let sessions = self.list_sessions(false)?;
        let mut conflicts = Vec::new();

        for claim in active_claims {
            if claim.agent_id == agent_id || claim.status == "expired" {
                continue;
            }
            if incoming_mode == "shared" && claim.mode == "shared" {
                continue;
            }
            let overlapping = globs_overlap_with_exclusions(
                &claim.globs,
                &claim.exclusions,
                incoming_globs,
                incoming_exclusions,
            );
            if !overlapping.is_empty() {
                let branch = sessions
                    .iter()
                    .find(|s| s.agent_id == claim.agent_id)
                    .and_then(|s| s.branch.clone());
                conflicts.push(Conflict {
                    claim_id: claim.id,
                    owner: claim.agent_id,
                    owner_status: claim.status,
                    mode: claim.mode,
                    branch,
                    worktree: claim.worktree,
                    intent: claim.intent,
                    overlapping_globs: overlapping,
                });
            }
        }
        Ok(conflicts)
    }

    pub fn acquire_claim(
        &self,
        req: ClaimAcquireRequest,
        repo_root: Option<&Path>,
    ) -> Result<ClaimAcquireResult, AppError> {
        if req.globs.is_empty() {
            return Err(AppError::InvalidInput(
                "at least one path/glob, `lane:<slug>`, or `resource:<slug>` is required".into(),
            ));
        }
        for raw in &req.globs {
            let trimmed = raw.trim();
            if matches!(
                trimmed.to_ascii_lowercase().as_str(),
                "list" | "ls" | "show" | "status" | "mine"
            ) {
                return Err(AppError::InvalidInput(format!(
                    "`{trimmed}` looks like a subcommand, not a path/glob; to list claims, run `parley status` (or `parley claim --list`), or pass `./{trimmed}` if you meant a file"
                )));
            }
        }
        let mut mode = req.mode.to_ascii_lowercase();
        if mode != "exclusive" && mode != "shared" {
            return Err(AppError::InvalidInput(format!(
                "invalid claim mode `{mode}`; expected `exclusive` or `shared`"
            )));
        }
        if let Some(cap) = req.capacity {
            if cap < 1 {
                return Err(AppError::InvalidInput(
                    "resource `--capacity` must be >= 1".into(),
                ));
            }
            mode = "shared".to_string();
        }
        if !req.check_only {
            if let Some(sess) = self.get_session(&req.agent_id)? {
                if sess.observer {
                    return Err(AppError::InvalidInput(format!(
                        "session `{}` is in observer mode and cannot acquire claims; re-run `parley join` without `--observer` to claim files",
                        req.agent_id
                    )));
                }
            }
        }

        // Normalize targets and expand configured `lane:<slug>` globs.
        let mut norm_globs = Vec::with_capacity(req.globs.len());
        for g in &req.globs {
            let norm = normalize_claim_target(g, repo_root)?;
            if let Some(lane_slug) = norm.strip_prefix("lane:") {
                if let Some(lane_globs) = self.config.lanes.get(lane_slug) {
                    for lg in lane_globs {
                        norm_globs.push(normalize_repo_path(lg, repo_root)?);
                    }
                }
            }
            norm_globs.push(norm);
        }
        norm_globs.sort();
        norm_globs.dedup();
        if req.capacity.is_some() && norm_globs.iter().any(|g| !g.starts_with("resource:")) {
            return Err(AppError::InvalidInput(
                "`--capacity` is only supported on `resource:<slug>` targets".into(),
            ));
        }

        // Check protected path hotspots.
        let mut protected_warnings = Vec::new();
        if !self.config.protected.globs.is_empty() {
            let mut norm_prot = Vec::new();
            for pg in &self.config.protected.globs {
                if let Ok(np) = normalize_repo_path(pg, repo_root) {
                    norm_prot.push(np);
                }
            }
            let mut matched = Vec::new();
            for g in &norm_globs {
                if is_virtual_target(g) {
                    continue;
                }
                for p in &norm_prot {
                    if globs_overlap(g, p) {
                        matched.push(g.clone());
                    }
                }
            }
            matched.sort();
            matched.dedup();
            if !matched.is_empty() {
                let note = self
                    .config
                    .protected
                    .note
                    .as_deref()
                    .unwrap_or("shared/protected hotspot — coordinate before editing");
                protected_warnings.push(format!(
                    "protected path(s) [{}]: {}",
                    matched.join(", "),
                    note
                ));
            }
        }

        let now = now_utc();
        self.sweep_leases(now)?;

        let expired_external_advisories = self.collect_expired_external_advisories(
            &req.agent_id,
            &norm_globs,
            req.ack_expired,
            now,
        )?;

        let mut warnings = Vec::new();
        let peer_holds =
            self.holds_matching_targets(&norm_globs, Some(&req.agent_id), repo_root)?;
        if !peer_holds.is_empty() {
            let mut summary_parts = Vec::new();
            let mut notified_holders = BTreeSet::new();
            for h in &peer_holds {
                summary_parts.push(format!(
                    "`{}` on `{}` held by @{} ({}: {})",
                    h.id, h.target, h.holder, h.age, h.reason
                ));
                if !req.check_only && notified_holders.insert(h.holder.clone()) {
                    let action_desc = if req.override_hold {
                        "overrode durable hold"
                    } else {
                        "attempted claim on held target"
                    };
                    let _ = self.send_message(MessageSendRequest {
                        from: req.agent_id.clone(),
                        to: vec![format!("@{}", h.holder)],
                        kind: "warning".to_string(),
                        body: format!(
                            "@{} `{}` {action_desc} `{}` (your hold `{}` on `{}`: {})",
                            h.holder,
                            req.agent_id,
                            norm_globs.join(", "),
                            h.id,
                            h.target,
                            h.reason
                        ),
                        refs: norm_globs.clone(),
                        thread_id: None,
                        reply_to: None,
                        allow_secret_like: true,
                        allow_unknown_recipient: true,
                        ..Default::default()
                    });
                }
            }
            let joined = summary_parts.join("; ");
            if !req.check_only && !req.override_hold {
                return Err(AppError::InvalidInput(format!(
                    "target is under durable hold: {joined}; pass `--override-hold` to proceed (holder will be notified)"
                )));
            }
            warnings.push(format!("durable hold active on target: {joined}"));
        }

        let conflicts = self.find_conflicts_for_globs(&req.agent_id, &norm_globs, &mode)?;
        let lane_warnings = self.compute_lane_warnings(&req.agent_id, &norm_globs, repo_root)?;
        let takeover_hints =
            self.same_worktree_takeover_hints(&req.agent_id, &req.worktree, &conflicts, req.force)?;
        if norm_globs.iter().any(|g| g.starts_with("lane:"))
            && req
                .intent
                .as_deref()
                .map(str::trim)
                .unwrap_or("")
                .is_empty()
        {
            warnings.push(
                "lane claim has no `--intent`; pass `--intent \"...\"` so peers know what this lane is doing"
                    .to_string(),
            );
        }
        if mode == "exclusive" {
            if let Some(root) = repo_root {
                for g in &norm_globs {
                    if !is_virtual_target(g) && !is_url(g) && !glob_matches_repo_path(root, g) {
                        warnings.push(format!(
                            "exclusive glob `{g}` matched no existing path in the worktree"
                        ));
                    }
                }
            }
        }
        let strict = req.strict || self.config.claims.is_strict();
        let has_blocking = conflicts
            .iter()
            .any(|c| c.owner_status == "active" && (c.mode == "exclusive" || mode == "exclusive"));

        if let Some(cap) = req.capacity {
            if !(req.force || has_blocking) {
                let active_claims = self.list_claims(false)?;
                let mut effective_cap = cap;
                let mut full_res: Option<(String, u32, usize)> = None;
                for res in &norm_globs {
                    let holders: Vec<&Claim> = active_claims
                        .iter()
                        .filter(|c| c.agent_id != req.agent_id && c.globs.iter().any(|g| g == res))
                        .collect();
                    let min_existing = holders.iter().filter_map(|c| c.capacity).min();
                    let res_cap = min_existing.map(|e| e.min(cap)).unwrap_or(cap);
                    effective_cap = effective_cap.min(res_cap);
                    let distinct_holders: std::collections::HashSet<&str> =
                        holders.iter().map(|c| c.agent_id.as_str()).collect();
                    if distinct_holders.len() >= res_cap as usize {
                        full_res = Some((res.clone(), res_cap, distinct_holders.len()));
                        break;
                    }
                }
                if let Some((res, res_cap, holders_count)) = full_res {
                    if req.check_only {
                        return Ok(ClaimAcquireResult {
                            claim: None,
                            conflicts,
                            queued: None,
                            queue_position: None,
                            stolen_ids: Vec::new(),
                            partially_stolen_ids: Vec::new(),
                            protected_warnings,
                            lane_warnings,
                            takeover_hints,
                            warnings,
                            expired_external_advisories,
                        });
                    }
                    let (entry, pos) = self.enqueue_resource_waiter(
                        &res,
                        &req.agent_id,
                        res_cap,
                        req.intent.as_deref(),
                    )?;
                    self.append_event(
                        &req.agent_id,
                        "resource.queued",
                        Some(&entry.id),
                        &serde_json::json!({
                            "resource": res,
                            "capacity": res_cap,
                            "holders": holders_count,
                            "position": pos,
                        }),
                    )?;
                    return Ok(ClaimAcquireResult {
                        claim: None,
                        conflicts,
                        queued: Some(entry),
                        queue_position: Some(pos),
                        stolen_ids: Vec::new(),
                        partially_stolen_ids: Vec::new(),
                        protected_warnings,
                        lane_warnings,
                        takeover_hints,
                        warnings,
                        expired_external_advisories,
                    });
                }
                // Check FIFO head if someone else is already waiting? Grant anyway if seats are open,
                // and mark caller's own waiting row as granted.
                let _ = effective_cap;
            }
        }

        if req.check_only {
            if strict && !req.force && has_blocking {
                return Err(AppError::StrictConflict {
                    message: format!(
                        "claim check failed: {} active conflict(s) detected",
                        conflicts.len()
                    ),
                    conflicts,
                });
            }
            return Ok(ClaimAcquireResult {
                claim: None,
                conflicts,
                queued: None,
                queue_position: None,
                stolen_ids: Vec::new(),
                partially_stolen_ids: Vec::new(),
                protected_warnings,
                lane_warnings,
                takeover_hints,
                warnings,
                expired_external_advisories,
            });
        }

        if strict && !req.force && has_blocking {
            return Err(AppError::StrictConflict {
                message: format!(
                    "strict claim rejected: overlaps with {} active claim(s); message the owner, ask with request_release, or force to take over",
                    conflicts.len()
                ),
                conflicts,
            });
        }

        let clean_reason =
            guard_opt_text("reason", req.reason.clone(), &self.config.security, false)?
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty());

        let mut stolen_ids = Vec::new();
        let mut partially_stolen_ids = Vec::new();
        if req.force && !conflicts.is_empty() {
            let has_active_owner = conflicts.iter().any(|c| c.owner_status == "active");
            if has_active_owner && clean_reason.is_none() {
                return Err(AppError::InvalidInput(
                    "force-stealing an active claim requires `--reason \"<why>\"`; for a polite handoff use `parley claim --request-release <claim-id> --reason \"...\"`".into(),
                ));
            }
            for c in &conflicts {
                let (fully_removed, remaining_globs, new_exclusions) = self.carve_claim_globs(
                    &c.claim_id,
                    &norm_globs,
                    &req.agent_id,
                    "stolen",
                    "claim.stolen",
                    "claim.partially_stolen",
                    clean_reason.as_deref().or(req.intent.as_deref()),
                )?;
                stolen_ids.push(c.claim_id.clone());
                if !fully_removed {
                    partially_stolen_ids.push(c.claim_id.clone());
                } else {
                    let _ = self.notify_next_resource_waiters(&c.overlapping_globs);
                }
                let reason_text = clean_reason
                    .as_deref()
                    .or(req.intent.as_deref())
                    .unwrap_or("no reason given");
                let body = if fully_removed {
                    format!(
                        "Claim {} ({}) was force-taken by {} (reason: {}).",
                        c.claim_id,
                        c.overlapping_globs.join(", "),
                        req.agent_id,
                        reason_text
                    )
                } else {
                    format!(
                        "Claim {} had [{}] partially force-taken by {} (reason: {}); remaining globs [{}] now exclude [{}].",
                        c.claim_id,
                        norm_globs.join(", "),
                        req.agent_id,
                        reason_text,
                        remaining_globs.join(", "),
                        new_exclusions.join(", "),
                    )
                };
                let _ = self.send_message(MessageSendRequest {
                    from: req.agent_id.clone(),
                    to: vec![format!("@{}", c.owner)],
                    kind: "warning".to_string(),
                    body,
                    refs: norm_globs.clone(),
                    thread_id: None,
                    reply_to: None,
                    allow_secret_like: true,
                    allow_unknown_recipient: true,
                    ..Default::default()
                });
            }
        }

        let default_ttl = self.config.leases.claim_ttl_seconds.max(1);
        let now_str = fmt_ts(now);
        let globs_json = serde_json::to_string(&norm_globs)
            .map_err(|e| AppError::Internal(anyhow::anyhow!(e)))?;

        struct ExistingClaimRow {
            id: String,
            ttl_seconds: Option<i64>,
            lease_expires_at: String,
            created_at: String,
            held_by: Option<String>,
            exclusions_json: String,
            capacity: Option<i64>,
        }
        let existing_same: Option<ExistingClaimRow> = self
            .conn
            .query_row(
                "SELECT id, ttl_seconds, lease_expires_at, created_at, held_by, exclusions_json, capacity FROM claims WHERE agent_id = ?1 AND globs_json = ?2 AND mode = ?3 AND status IN ('active', 'stale') LIMIT 1",
                params![req.agent_id, globs_json, mode],
                |row| {
                    Ok(ExistingClaimRow {
                        id: row.get(0)?,
                        ttl_seconds: row.get(1)?,
                        lease_expires_at: row.get(2)?,
                        created_at: row.get(3)?,
                        held_by: row.get(4)?,
                        exclusions_json: row.get(5)?,
                        capacity: row.get(6)?,
                    })
                },
            )
            .optional()?;

        if req.capacity.is_some() {
            for res in &norm_globs {
                self.conn.execute(
                    "UPDATE resource_queues SET status = 'granted' WHERE resource = ?1 AND agent_id = ?2 AND status = 'waiting'",
                    params![res, req.agent_id],
                )?;
            }
        }

        let resolved_capacity = req.capacity.or_else(|| {
            existing_same
                .as_ref()
                .and_then(|p| p.capacity)
                .and_then(|v| u32::try_from(v).ok())
        });
        let cap_db: Option<i64> = resolved_capacity.map(i64::from);

        let is_new_claim = existing_same.is_none();
        let claim = if let Some(prev) = existing_same {
            let ttl = req
                .ttl_seconds
                .or(prev.ttl_seconds)
                .unwrap_or(default_ttl)
                .max(1);
            let candidate = now + Duration::seconds(ttl);
            let existing_exp = parse_ts(&prev.lease_expires_at).unwrap_or(now);
            let exp_str = fmt_ts(existing_exp.max(candidate));
            let next_held_by = req.held_by.clone().or(prev.held_by);
            let next_exclusions: Vec<String> = if conflicts.is_empty() || req.force {
                Vec::new()
            } else {
                serde_json::from_str(&prev.exclusions_json).unwrap_or_default()
            };
            let next_excl_json = serde_json::to_string(&next_exclusions)
                .map_err(|e| AppError::Internal(anyhow::anyhow!(e)))?;
            self.conn.execute(
                "UPDATE claims SET status = 'active', intent = COALESCE(?2, intent), lease_expires_at = ?3, worktree = ?4, ttl_seconds = ?5, held_by = ?6, exclusions_json = ?7, capacity = ?8 WHERE id = ?1",
                params![prev.id, req.intent, exp_str, req.worktree, ttl, next_held_by, next_excl_json, cap_db],
            )?;
            Claim {
                id: prev.id,
                agent_id: req.agent_id,
                worktree: req.worktree,
                globs: norm_globs,
                exclusions: next_exclusions,
                mode,
                capacity: resolved_capacity,
                intent: req.intent,
                held_by: next_held_by,
                status: "active".to_string(),
                ttl_seconds: Some(ttl),
                created_at: prev.created_at,
                lease_expires_at: exp_str,
            }
        } else {
            let ttl = req.ttl_seconds.unwrap_or(default_ttl).max(1);
            let exp_str = fmt_ts(now + Duration::seconds(ttl));
            let id = new_ulid();
            self.conn.execute(
                "INSERT INTO claims (id, agent_id, worktree, globs_json, exclusions_json, mode, capacity, intent, held_by, status, ttl_seconds, created_at, lease_expires_at) VALUES (?1, ?2, ?3, ?4, '[]', ?5, ?6, ?7, ?8, 'active', ?9, ?10, ?11)",
                params![id, req.agent_id, req.worktree, globs_json, mode, cap_db, req.intent, req.held_by, ttl, now_str, exp_str],
            )?;
            self.append_event(
                &req.agent_id,
                "claim.acquired",
                Some(&id),
                &serde_json::json!({ "globs": norm_globs, "mode": mode, "capacity": resolved_capacity, "intent": req.intent, "held_by": req.held_by }),
            )?;
            Claim {
                id,
                agent_id: req.agent_id,
                worktree: req.worktree,
                globs: norm_globs,
                exclusions: Vec::new(),
                mode,
                capacity: resolved_capacity,
                intent: req.intent,
                held_by: req.held_by,
                status: "active".to_string(),
                ttl_seconds: Some(ttl),
                created_at: now_str,
                lease_expires_at: exp_str,
            }
        };

        let remaining_conflicts = if req.force { Vec::new() } else { conflicts };
        // A claim granted over a live one leaves two owners. Tell the one who was there
        // first, once, when the overlapping claim is created (not on every renewal).
        let mut contested_owners: Vec<String> = Vec::new();
        for c in &remaining_conflicts {
            if c.owner != claim.agent_id && !contested_owners.contains(&c.owner) {
                contested_owners.push(c.owner.clone());
            }
        }
        if is_new_claim {
            let intent_note = claim
                .intent
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(|i| format!(" (intent: {i})"))
                .unwrap_or_default();
            for owner in &contested_owners {
                let mut overlap: Vec<String> = remaining_conflicts
                    .iter()
                    .filter(|c| &c.owner == owner)
                    .flat_map(|c| c.overlapping_globs.iter().cloned())
                    .collect();
                overlap.sort();
                overlap.dedup();
                // In separate worktrees "we each edit our own part" still ends in a git
                // merge, and adjacent edits conflict there. Say so, with the way out.
                let other_worktree = remaining_conflicts
                    .iter()
                    .any(|c| &c.owner == owner && c.worktree != claim.worktree);
                let merge_note = if other_worktree {
                    " You work in different worktrees, so both edits meet in a git merge: take turns, and whoever edits second merges the first one's branch before editing."
                } else {
                    ""
                };
                let _ = self.send_message(MessageSendRequest {
                    from: claim.agent_id.clone(),
                    to: vec![format!("@{owner}")],
                    kind: "warning".to_string(),
                    body: format!(
                        "`{}` claimed [{}] while you hold an active claim on it{intent_note}. You both own it now: agree who keeps it, then the other releases.{merge_note}",
                        claim.agent_id,
                        overlap.join(", "),
                    ),
                    refs: overlap,
                    thread_id: None,
                    reply_to: None,
                    allow_secret_like: true,
                    allow_unknown_recipient: true,
                    ..Default::default()
                });
            }
        }
        let _ = self.notify_previous_holders_of_ended_claims(
            &claim.agent_id,
            &claim.globs,
            claim.intent.as_deref(),
            &stolen_ids,
            &contested_owners,
            now,
        );
        Ok(ClaimAcquireResult {
            claim: Some(claim),
            conflicts: remaining_conflicts,
            queued: None,
            queue_position: None,
            stolen_ids,
            partially_stolen_ids,
            protected_warnings,
            lane_warnings,
            takeover_hints,
            warnings,
            expired_external_advisories,
        })
    }

    fn collect_expired_external_advisories(
        &self,
        agent_id: &str,
        norm_globs: &[String],
        ack_expired: bool,
        now: DateTime<Utc>,
    ) -> Result<Vec<ExternalWriterAdvisory>, AppError> {
        let hours = self.config.leases.external_expiry_advisory_hours;
        if hours <= 0 {
            return Ok(Vec::new());
        }
        let cutoff = fmt_ts(now - Duration::hours(hours));
        let now_str = fmt_ts(now);
        let mut stmt = self.conn.prepare(
            "SELECT id, agent_id, globs_json, exclusions_json, held_by, COALESCE(ended_at, lease_expires_at)
             FROM claims
             WHERE status = 'expired'
               AND held_by IS NOT NULL
               AND external_advisory_acked_at IS NULL
               AND COALESCE(ended_at, lease_expires_at) >= ?1
             ORDER BY COALESCE(ended_at, lease_expires_at) DESC",
        )?;
        let rows = stmt
            .query_map(params![cutoff], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?,
                    row.get::<_, String>(4)?,
                    row.get::<_, String>(5)?,
                ))
            })?
            .collect::<Result<Vec<_>, _>>()?;

        let mut matched_ids = Vec::new();
        let mut advisories = Vec::new();
        for (claim_id, owner, globs_json, exclusions_json, held_by, expired_at) in rows {
            let globs: Vec<String> = serde_json::from_str(&globs_json).unwrap_or_default();
            let exclusions: Vec<String> =
                serde_json::from_str(&exclusions_json).unwrap_or_default();
            let overlap = globs_overlap_with_exclusions(norm_globs, &[], &globs, &exclusions);
            if overlap.is_empty() {
                continue;
            }
            matched_ids.push(claim_id.clone());
            let scope_desc = overlap.join(", ");
            let message = format!(
                "earlier external writer `{held_by}` (claimed by `@{owner}`) held [{scope_desc}] and expired at {expired_at}; external process state is unknown (pass `--ack-expired` once confirmed finished)"
            );
            advisories.push(ExternalWriterAdvisory {
                claim_id,
                agent_id: owner,
                held_by,
                overlapping_globs: overlap,
                expired_at,
                message,
            });
        }

        if ack_expired && !matched_ids.is_empty() {
            for id in &matched_ids {
                self.conn.execute(
                    "UPDATE claims SET external_advisory_acked_at = ?2, external_advisory_acked_by = ?3 WHERE id = ?1",
                    params![id, now_str, agent_id],
                )?;
            }
            self.append_event(
                agent_id,
                "claim.external_advisory_acked",
                None,
                &serde_json::json!({ "claim_ids": matched_ids }),
            )?;
            return Ok(Vec::new());
        }

        Ok(advisories)
    }

    fn same_worktree_takeover_hints(
        &self,
        caller_agent: &str,
        caller_worktree: &str,
        conflicts: &[Conflict],
        force: bool,
    ) -> Result<Vec<String>, AppError> {
        if force || conflicts.is_empty() {
            return Ok(Vec::new());
        }
        let caller_canon = canonical_str(caller_worktree);
        let mut hints = Vec::new();
        for c in conflicts {
            if let Some(owner_sess) = self.get_session(&c.owner)? {
                let owner_inactive = owner_sess.status != "active" || c.owner_status != "active";
                if owner_inactive && canonical_str(&owner_sess.worktree) == caller_canon {
                    hints.push(format!(
                        "overlapping claim `{}` belongs to inactive identity `{}` (session: {}, claim: {}) in this same worktree; pass `--force` to take over or pin `--agent {}` / `eval \"$(parley whoami --export)\"` to keep one identity",
                        c.claim_id, c.owner, owner_sess.status, c.owner_status, caller_agent
                    ));
                }
            }
        }
        Ok(hints)
    }

    fn compute_lane_warnings(
        &self,
        agent_id: &str,
        norm_globs: &[String],
        repo_root: Option<&Path>,
    ) -> Result<Vec<String>, AppError> {
        let mut implied_lanes = BTreeSet::new();
        for g in norm_globs {
            if g.starts_with("lane:") {
                implied_lanes.insert(g.clone());
            } else if !is_virtual_target(g) {
                for (slug, lane_globs) in &self.config.lanes {
                    if lane_globs.iter().any(|lg| {
                        normalize_repo_path(lg, repo_root)
                            .map(|ng| globs_overlap(g, &ng))
                            .unwrap_or(false)
                    }) {
                        implied_lanes.insert(format!("lane:{slug}"));
                    }
                }
            }
        }

        let sessions = self.list_sessions(true)?;
        let session_status = |owner: &str| -> &str {
            sessions
                .iter()
                .find(|s| s.agent_id == owner)
                .map(|s| s.status.as_str())
                .unwrap_or("unknown")
        };

        let mut warnings = Vec::new();
        for task in self.list_tasks(false)? {
            let Some(ref owner) = task.owner else {
                continue;
            };
            if owner == agent_id || task.scope.is_empty() {
                continue;
            }
            let overlaps = task.scope.iter().any(|ts| {
                implied_lanes.contains(ts) || norm_globs.iter().any(|cg| globs_overlap(ts, cg))
            });
            if overlaps {
                let st = session_status(owner);
                warnings.push(format!(
                    "scope overlaps open task `{}` [{}] owned by `{}` ({}) [{}]",
                    task.id,
                    task.status,
                    owner,
                    st,
                    task.scope.join(", ")
                ));
            }
        }
        Ok(warnings)
    }

    pub fn release_claims(
        &self,
        agent_id: &str,
        globs: Option<&[String]>,
        release_all: bool,
        repo_root: Option<&Path>,
    ) -> Result<Vec<String>, AppError> {
        let active = self.list_claims(false)?;
        let mut norm_targets = Vec::new();
        if let Some(gs) = globs {
            for g in gs {
                norm_targets.push(normalize_claim_target(g, repo_root)?);
            }
        }

        let mut released_ids = Vec::new();
        let mut released_globs = Vec::new();
        let ended_at_str = fmt_ts(now_utc());
        for c in active {
            if c.agent_id != agent_id {
                continue;
            }
            let matches = release_all
                || (!norm_targets.is_empty()
                    && c.globs.iter().any(|cg| {
                        norm_targets
                            .iter()
                            .any(|tg| cg == tg || globs_overlap(cg, tg))
                    }));
            if matches {
                self.conn.execute(
                    "UPDATE claims SET status = 'released', ended_at = ?2, ended_by = ?3 WHERE id = ?1",
                    params![c.id, ended_at_str, agent_id],
                )?;
                self.append_event(
                    agent_id,
                    "claim.released",
                    Some(&c.id),
                    &serde_json::json!({ "globs": c.globs }),
                )?;
                released_globs.extend(c.globs);
                released_ids.push(c.id);
            }
        }
        if release_all {
            self.conn.execute(
                "UPDATE resource_queues SET status = 'cancelled' WHERE agent_id = ?1 AND status = 'waiting'",
                params![agent_id],
            )?;
        } else {
            for target in &norm_targets {
                if target.starts_with("resource:") {
                    self.conn.execute(
                        "UPDATE resource_queues SET status = 'cancelled' WHERE resource = ?1 AND agent_id = ?2 AND status = 'waiting'",
                        params![target, agent_id],
                    )?;
                }
            }
        }
        let _ = self.notify_next_resource_waiters(&released_globs);
        Ok(released_ids)
    }

    /// Releases exactly one active claim of `agent_id`, named by its id. Other claims of
    /// the same agent stay, including ones that overlap it (`src/**` next to `src/a.rs`).
    pub fn release_claim_by_id(
        &self,
        agent_id: &str,
        claim_id: &str,
    ) -> Result<Vec<String>, AppError> {
        let claim = self
            .get_claim(claim_id)?
            .filter(|c| c.agent_id == agent_id && matches!(c.status.as_str(), "active" | "stale"))
            .ok_or_else(|| {
                AppError::InvalidInput(format!(
                    "claim `{claim_id}` is not an active claim of yours"
                ))
            })?;
        self.conn.execute(
            "UPDATE claims SET status = 'released', ended_at = ?2, ended_by = ?3 WHERE id = ?1",
            params![claim.id, fmt_ts(now_utc()), agent_id],
        )?;
        self.append_event(
            agent_id,
            "claim.released",
            Some(&claim.id),
            &serde_json::json!({ "globs": claim.globs }),
        )?;
        let _ = self.notify_next_resource_waiters(&claim.globs);
        Ok(vec![claim.id])
    }

    fn enqueue_resource_waiter(
        &self,
        resource: &str,
        agent_id: &str,
        capacity: u32,
        intent: Option<&str>,
    ) -> Result<(ResourceQueueEntry, usize), AppError> {
        let existing: Option<ResourceQueueEntry> = self
            .conn
            .query_row(
                "SELECT id, resource, agent_id, capacity, intent, status, created_at \
                 FROM resource_queues WHERE resource = ?1 AND agent_id = ?2 AND status = 'waiting' \
                 ORDER BY created_at ASC, id ASC LIMIT 1",
                params![resource, agent_id],
                |row| {
                    let cap_i: i64 = row.get(3)?;
                    Ok(ResourceQueueEntry {
                        id: row.get(0)?,
                        resource: row.get(1)?,
                        agent_id: row.get(2)?,
                        capacity: u32::try_from(cap_i).unwrap_or(1),
                        intent: row.get(4)?,
                        status: row.get(5)?,
                        created_at: row.get(6)?,
                    })
                },
            )
            .optional()?;

        let entry = if let Some(mut prev) = existing {
            if intent.is_some() {
                self.conn.execute(
                    "UPDATE resource_queues SET capacity = ?2, intent = ?3 WHERE id = ?1",
                    params![prev.id, i64::from(capacity), intent],
                )?;
                prev.intent = intent.map(str::to_string);
            } else {
                self.conn.execute(
                    "UPDATE resource_queues SET capacity = ?2 WHERE id = ?1",
                    params![prev.id, i64::from(capacity)],
                )?;
            }
            prev.capacity = capacity;
            prev
        } else {
            let id = new_ulid();
            let created_at = fmt_ts(now_utc());
            self.conn.execute(
                "INSERT INTO resource_queues (id, resource, agent_id, capacity, intent, status, created_at) \
                 VALUES (?1, ?2, ?3, ?4, ?5, 'waiting', ?6)",
                params![id, resource, agent_id, i64::from(capacity), intent, created_at],
            )?;
            ResourceQueueEntry {
                id,
                resource: resource.to_string(),
                agent_id: agent_id.to_string(),
                capacity,
                intent: intent.map(str::to_string),
                status: "waiting".to_string(),
                created_at,
            }
        };

        let mut stmt = self.conn.prepare(
            "SELECT id FROM resource_queues WHERE resource = ?1 AND status = 'waiting' ORDER BY created_at ASC, id ASC",
        )?;
        let ids: Vec<String> = stmt
            .query_map(params![resource], |row| row.get(0))?
            .collect::<Result<Vec<_>, _>>()?;
        let pos = ids
            .iter()
            .position(|id| id == &entry.id)
            .map(|i| i + 1)
            .unwrap_or(1);
        Ok((entry, pos))
    }

    pub fn list_resource_queues(
        &self,
        waiting_only: bool,
    ) -> Result<Vec<ResourceQueueEntry>, AppError> {
        let sql = if waiting_only {
            "SELECT id, resource, agent_id, capacity, intent, status, created_at \
             FROM resource_queues WHERE status = 'waiting' ORDER BY resource ASC, created_at ASC, id ASC"
        } else {
            "SELECT id, resource, agent_id, capacity, intent, status, created_at \
             FROM resource_queues ORDER BY created_at DESC LIMIT 100"
        };
        let mut stmt = self.conn.prepare(sql)?;
        let rows = stmt
            .query_map([], |row| {
                let cap_i: i64 = row.get(3)?;
                Ok(ResourceQueueEntry {
                    id: row.get(0)?,
                    resource: row.get(1)?,
                    agent_id: row.get(2)?,
                    capacity: u32::try_from(cap_i).unwrap_or(1),
                    intent: row.get(4)?,
                    status: row.get(5)?,
                    created_at: row.get(6)?,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    fn notify_next_resource_waiters(&self, globs: &[String]) -> Result<(), AppError> {
        let mut seen = BTreeSet::new();
        for g in globs {
            if !g.starts_with("resource:") || !seen.insert(g.clone()) {
                continue;
            }
            let next: Option<ResourceQueueEntry> = self
                .conn
                .query_row(
                    "SELECT id, resource, agent_id, capacity, intent, status, created_at \
                     FROM resource_queues WHERE resource = ?1 AND status = 'waiting' \
                     ORDER BY created_at ASC, id ASC LIMIT 1",
                    params![g],
                    |row| {
                        let cap_i: i64 = row.get(3)?;
                        Ok(ResourceQueueEntry {
                            id: row.get(0)?,
                            resource: row.get(1)?,
                            agent_id: row.get(2)?,
                            capacity: u32::try_from(cap_i).unwrap_or(1),
                            intent: row.get(4)?,
                            status: row.get(5)?,
                            created_at: row.get(6)?,
                        })
                    },
                )
                .optional()?;
            if let Some(entry) = next {
                self.append_event(
                    "system",
                    "resource.slot_available",
                    Some(&entry.id),
                    &serde_json::json!({
                        "resource": g,
                        "globs": [g],
                        "next_agent": entry.agent_id,
                        "capacity": entry.capacity,
                    }),
                )?;
                let _ = self.send_message(MessageSendRequest {
                    from: "system".to_string(),
                    to: vec![format!("@{}", entry.agent_id)],
                    kind: "info".to_string(),
                    body: format!(
                        "Slot available on `{g}` (you are #1 in queue); acquire with `parley claim {g} --capacity {}`.",
                        entry.capacity
                    ),
                    refs: vec![g.clone()],
                    thread_id: None,
                    reply_to: None,
                    allow_secret_like: true,
                    allow_unknown_recipient: true,
                    ..Default::default()
                });
            }
        }
        Ok(())
    }

    pub fn get_claim(&self, claim_id: &str) -> Result<Option<Claim>, AppError> {
        let now = now_utc();
        let mut c: Option<Claim> = self
            .conn
            .query_row(
                "SELECT id, agent_id, worktree, globs_json, exclusions_json, mode, capacity, intent, held_by, status, ttl_seconds, created_at, lease_expires_at FROM claims WHERE id = ?1",
                params![claim_id],
                |row| {
                    let globs_json: String = row.get(3)?;
                    let exclusions_json: String = row.get(4)?;
                    let cap_opt: Option<i64> = row.get(6)?;
                    let globs: Vec<String> = serde_json::from_str(&globs_json).unwrap_or_default();
                    let exclusions: Vec<String> =
                        serde_json::from_str(&exclusions_json).unwrap_or_default();
                    Ok(Claim {
                        id: row.get(0)?,
                        agent_id: row.get(1)?,
                        worktree: row.get(2)?,
                        globs,
                        exclusions,
                        mode: row.get(5)?,
                        capacity: cap_opt.and_then(|v| u32::try_from(v).ok()),
                        intent: row.get(7)?,
                        held_by: row.get(8)?,
                        status: row.get(9)?,
                        ttl_seconds: row.get(10)?,
                        created_at: row.get(11)?,
                        lease_expires_at: row.get(12)?,
                    })
                },
            )
            .optional()?;
        if let Some(ref mut claim) = c {
            let blocked = self
                .get_session(&claim.agent_id)?
                .is_some_and(|s| s.status == "blocked" || s.status == "away");
            if blocked && (claim.status == "active" || claim.status == "stale") {
                claim.status = "active".to_string();
            } else {
                claim.status = self.effective_status(&claim.status, &claim.lease_expires_at, now);
            }
        }
        Ok(c)
    }

    #[allow(clippy::too_many_arguments)]
    fn carve_claim_globs(
        &self,
        claim_id: &str,
        carve_globs: &[String],
        actor: &str,
        final_status: &str,
        full_event: &str,
        partial_event: &str,
        reason: Option<&str>,
    ) -> Result<(bool, Vec<String>, Vec<String>), AppError> {
        let existing = self
            .get_claim(claim_id)?
            .ok_or_else(|| AppError::InvalidInput(format!("unknown claim `{claim_id}`")))?;

        let remaining: Vec<String> = existing
            .globs
            .iter()
            .filter(|g| !carve_globs.iter().any(|cg| glob_covers(cg, g)))
            .cloned()
            .collect();

        if remaining.is_empty() {
            let ended_at_str = fmt_ts(now_utc());
            self.conn.execute(
                "UPDATE claims SET status = ?2, ended_at = ?3, ended_by = ?4 WHERE id = ?1",
                params![claim_id, final_status, ended_at_str, actor],
            )?;
            self.append_event(
                actor,
                full_event,
                Some(claim_id),
                &serde_json::json!({
                    "displaced_agent": existing.agent_id,
                    "globs": existing.globs,
                    "reason": reason,
                }),
            )?;
            return Ok((true, Vec::new(), existing.exclusions));
        }

        let mut exclusions = existing.exclusions.clone();
        for cg in carve_globs {
            if remaining.iter().any(|rg| globs_overlap(rg, cg)) {
                exclusions.push(cg.clone());
            }
        }
        exclusions.sort();
        exclusions.dedup();

        let rem_json = serde_json::to_string(&remaining)
            .map_err(|e| AppError::Internal(anyhow::anyhow!(e)))?;
        let excl_json = serde_json::to_string(&exclusions)
            .map_err(|e| AppError::Internal(anyhow::anyhow!(e)))?;
        self.conn.execute(
            "UPDATE claims SET globs_json = ?2, exclusions_json = ?3 WHERE id = ?1",
            params![claim_id, rem_json, excl_json],
        )?;
        self.append_event(
            actor,
            partial_event,
            Some(claim_id),
            &serde_json::json!({
                "displaced_agent": existing.agent_id,
                "globs": carve_globs,
                "stolen_globs": carve_globs,
                "remaining_globs": remaining,
                "exclusions": exclusions,
                "reason": reason,
            }),
        )?;
        Ok((false, remaining, exclusions))
    }

    pub fn request_claim_release(
        &self,
        requester: &str,
        claim_id: &str,
        globs: Vec<String>,
        reason: &str,
        timeout_seconds: Option<i64>,
        repo_root: Option<&Path>,
    ) -> Result<ClaimReleaseRequest, AppError> {
        let claim = self
            .get_claim(claim_id)?
            .ok_or_else(|| AppError::InvalidInput(format!("unknown claim `{claim_id}`")))?;
        if claim.status != "active" && claim.status != "stale" {
            return Err(AppError::InvalidInput(format!(
                "claim `{claim_id}` is `{}` and not active",
                claim.status
            )));
        }
        if claim.agent_id == requester {
            return Err(AppError::InvalidInput(format!(
                "claim `{claim_id}` already belongs to `{requester}`; use `--release-part` or `parley release` instead"
            )));
        }
        let clean_reason = guard_text("reason", reason.trim(), &self.config.security, false)?;
        if clean_reason.is_empty() {
            return Err(AppError::InvalidInput(
                "release request requires non-empty `--reason`".into(),
            ));
        }

        let target_globs = if globs.is_empty() {
            claim.globs.clone()
        } else {
            let mut norm = Vec::with_capacity(globs.len());
            for g in &globs {
                norm.push(normalize_claim_target(g, repo_root)?);
            }
            norm.sort();
            norm.dedup();
            norm
        };

        let now = now_utc();
        let timeout_secs = timeout_seconds.unwrap_or(300).max(1);
        let created_at = fmt_ts(now);
        let expires_at = fmt_ts(now + Duration::seconds(timeout_secs));
        let id = new_ulid();
        let globs_json = serde_json::to_string(&target_globs)
            .map_err(|e| AppError::Internal(anyhow::anyhow!(e)))?;

        self.conn.execute(
            "INSERT INTO claim_release_requests (id, claim_id, requester, owner, globs_json, reason, status, timeout_seconds, created_at, expires_at) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, 'pending', ?7, ?8, ?9)",
            params![
                id,
                claim_id,
                requester,
                claim.agent_id,
                globs_json,
                clean_reason,
                timeout_secs,
                created_at,
                expires_at
            ],
        )?;
        self.append_event(
            requester,
            "claim.release_requested",
            Some(&id),
            &serde_json::json!({
                "claim_id": claim_id,
                "owner": claim.agent_id,
                "globs": target_globs,
                "reason": clean_reason,
                "timeout_seconds": timeout_secs,
            }),
        )?;
        let _ = self.send_message(MessageSendRequest {
            from: requester.to_string(),
            to: vec![format!("@{}", claim.agent_id)],
            kind: "request".to_string(),
            body: format!(
                "Release request `{id}` for claim `{claim_id}` [{}]: {clean_reason}. Accept with `parley claim --accept-release {id}` (or `parley claim --release-part {claim_id} {}`), or decline with `parley claim --decline-release {id}`.",
                target_globs.join(", "),
                target_globs.join(" "),
            ),
            refs: target_globs.clone(),
            thread_id: None,
            reply_to: None,
            allow_secret_like: true,
            allow_unknown_recipient: true,
            ..Default::default()
        });

        Ok(ClaimReleaseRequest {
            id,
            claim_id: claim_id.to_string(),
            requester: requester.to_string(),
            owner: claim.agent_id,
            globs: target_globs,
            reason: clean_reason,
            status: "pending".to_string(),
            timeout_seconds: timeout_secs,
            created_at,
            expires_at,
        })
    }

    pub fn release_claim_part(
        &self,
        owner: &str,
        claim_id: &str,
        globs: Vec<String>,
        repo_root: Option<&Path>,
    ) -> Result<Claim, AppError> {
        let claim = self
            .get_claim(claim_id)?
            .ok_or_else(|| AppError::InvalidInput(format!("unknown claim `{claim_id}`")))?;
        if claim.agent_id != owner {
            return Err(AppError::InvalidInput(format!(
                "claim `{claim_id}` is owned by `{}`, not `{owner}`",
                claim.agent_id
            )));
        }
        if claim.status != "active" && claim.status != "stale" {
            return Err(AppError::InvalidInput(format!(
                "claim `{claim_id}` is `{}` and cannot be partially released",
                claim.status
            )));
        }
        if globs.is_empty() {
            return Err(AppError::InvalidInput(
                "pass at least one path/glob to `--release-part` (or use `parley release` for full release)".into(),
            ));
        }
        let mut norm = Vec::with_capacity(globs.len());
        for g in &globs {
            norm.push(normalize_claim_target(g, repo_root)?);
        }
        norm.sort();
        norm.dedup();

        let _ = self.carve_claim_globs(
            claim_id,
            &norm,
            owner,
            "released",
            "claim.released",
            "claim.released",
            Some("voluntary partial release"),
        )?;

        let pending = self.list_pending_release_requests(Some(owner))?;
        for req in pending {
            if req.claim_id == claim_id
                && req
                    .globs
                    .iter()
                    .all(|rg| norm.iter().any(|ng| glob_covers(ng, rg)))
            {
                self.conn.execute(
                    "UPDATE claim_release_requests SET status = 'accepted' WHERE id = ?1",
                    params![req.id],
                )?;
                let _ = self.send_message(MessageSendRequest {
                    from: owner.to_string(),
                    to: vec![format!("@{}", req.requester)],
                    kind: "info".to_string(),
                    body: format!(
                        "Release request `{}` accepted by `{owner}`: carved out [{}] from claim `{claim_id}`.",
                        req.id,
                        norm.join(", ")
                    ),
                    refs: norm.clone(),
                    thread_id: None,
                    reply_to: None,
                    allow_secret_like: true,
                    allow_unknown_recipient: true,
                    ..Default::default()
                });
            }
        }

        self.get_claim(claim_id)?
            .ok_or_else(|| AppError::Internal(anyhow::anyhow!("claim disappeared after carve")))
    }

    fn get_release_request(&self, req_id: &str) -> Result<Option<ClaimReleaseRequest>, AppError> {
        self.conn
            .query_row(
                "SELECT id, claim_id, requester, owner, globs_json, reason, status, timeout_seconds, created_at, expires_at \
                 FROM claim_release_requests WHERE id = ?1",
                params![req_id],
                |row| {
                    let globs_json: String = row.get(4)?;
                    let globs: Vec<String> = serde_json::from_str(&globs_json).unwrap_or_default();
                    Ok(ClaimReleaseRequest {
                        id: row.get(0)?,
                        claim_id: row.get(1)?,
                        requester: row.get(2)?,
                        owner: row.get(3)?,
                        globs,
                        reason: row.get(5)?,
                        status: row.get(6)?,
                        timeout_seconds: row.get(7)?,
                        created_at: row.get(8)?,
                        expires_at: row.get(9)?,
                    })
                },
            )
            .optional()
            .map_err(Into::into)
    }

    pub fn accept_claim_release(
        &self,
        owner: &str,
        req_id: &str,
        repo_root: Option<&Path>,
    ) -> Result<(ClaimReleaseRequest, Claim), AppError> {
        let mut req = self
            .get_release_request(req_id)?
            .ok_or_else(|| AppError::InvalidInput(format!("unknown release request `{req_id}`")))?;
        if req.owner != owner {
            return Err(AppError::InvalidInput(format!(
                "release request `{req_id}` belongs to owner `{}`, not `{owner}`",
                req.owner
            )));
        }
        if req.status != "pending" {
            return Err(AppError::InvalidInput(format!(
                "release request `{req_id}` is already `{}`",
                req.status
            )));
        }
        let updated_claim =
            self.release_claim_part(owner, &req.claim_id, req.globs.clone(), repo_root)?;
        self.conn.execute(
            "UPDATE claim_release_requests SET status = 'accepted' WHERE id = ?1",
            params![req_id],
        )?;
        self.append_event(
            owner,
            "claim.release_accepted",
            Some(req_id),
            &serde_json::json!({ "claim_id": req.claim_id, "globs": req.globs }),
        )?;
        req.status = "accepted".to_string();
        Ok((req, updated_claim))
    }

    pub fn decline_claim_release(
        &self,
        owner: &str,
        req_id: &str,
        reason: Option<&str>,
    ) -> Result<ClaimReleaseRequest, AppError> {
        let mut req = self
            .get_release_request(req_id)?
            .ok_or_else(|| AppError::InvalidInput(format!("unknown release request `{req_id}`")))?;
        if req.owner != owner {
            return Err(AppError::InvalidInput(format!(
                "release request `{req_id}` belongs to owner `{}`, not `{owner}`",
                req.owner
            )));
        }
        if req.status != "pending" {
            return Err(AppError::InvalidInput(format!(
                "release request `{req_id}` is already `{}`",
                req.status
            )));
        }
        let clean_reason = guard_opt_text(
            "reason",
            reason.map(str::to_string),
            &self.config.security,
            false,
        )?
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());

        self.conn.execute(
            "UPDATE claim_release_requests SET status = 'declined' WHERE id = ?1",
            params![req_id],
        )?;
        self.append_event(
            owner,
            "claim.release_declined",
            Some(req_id),
            &serde_json::json!({ "claim_id": req.claim_id, "reason": clean_reason }),
        )?;
        let _ = self.send_message(MessageSendRequest {
            from: owner.to_string(),
            to: vec![format!("@{}", req.requester)],
            kind: "info".to_string(),
            body: format!(
                "Release request `{req_id}` for claim `{}` ([{}]) was declined by `{owner}`{}.",
                req.claim_id,
                req.globs.join(", "),
                clean_reason
                    .as_deref()
                    .map(|r| format!(": {r}"))
                    .unwrap_or_default()
            ),
            refs: req.globs.clone(),
            thread_id: None,
            reply_to: None,
            allow_secret_like: true,
            allow_unknown_recipient: true,
            ..Default::default()
        });
        req.status = "declined".to_string();
        Ok(req)
    }

    pub fn list_pending_release_requests(
        &self,
        owner: Option<&str>,
    ) -> Result<Vec<ClaimReleaseRequest>, AppError> {
        let sql = if owner.is_some() {
            "SELECT id, claim_id, requester, owner, globs_json, reason, status, timeout_seconds, created_at, expires_at \
             FROM claim_release_requests WHERE status = 'pending' AND owner = ?1 ORDER BY created_at ASC"
        } else {
            "SELECT id, claim_id, requester, owner, globs_json, reason, status, timeout_seconds, created_at, expires_at \
             FROM claim_release_requests WHERE status = 'pending' ORDER BY created_at ASC"
        };
        let mut stmt = self.conn.prepare(sql)?;
        let map_row = |row: &rusqlite::Row<'_>| -> rusqlite::Result<ClaimReleaseRequest> {
            let globs_json: String = row.get(4)?;
            let globs: Vec<String> = serde_json::from_str(&globs_json).unwrap_or_default();
            Ok(ClaimReleaseRequest {
                id: row.get(0)?,
                claim_id: row.get(1)?,
                requester: row.get(2)?,
                owner: row.get(3)?,
                globs,
                reason: row.get(5)?,
                status: row.get(6)?,
                timeout_seconds: row.get(7)?,
                created_at: row.get(8)?,
                expires_at: row.get(9)?,
            })
        };
        let rows = if let Some(o) = owner {
            stmt.query_map(params![o], map_row)?
                .collect::<Result<Vec<_>, _>>()?
        } else {
            stmt.query_map([], map_row)?
                .collect::<Result<Vec<_>, _>>()?
        };
        Ok(rows)
    }

    pub fn sweep_release_requests(&self, now: DateTime<Utc>) -> Result<(), AppError> {
        let now_str = fmt_ts(now);
        let expired: Vec<ClaimReleaseRequest> = {
            let mut stmt = self.conn.prepare(
                "SELECT id, claim_id, requester, owner, globs_json, reason, status, timeout_seconds, created_at, expires_at \
                 FROM claim_release_requests WHERE status = 'pending' AND expires_at <= ?1 ORDER BY created_at ASC",
            )?;
            let rows = stmt
                .query_map(params![now_str], |row| {
                    let globs_json: String = row.get(4)?;
                    let globs: Vec<String> = serde_json::from_str(&globs_json).unwrap_or_default();
                    Ok(ClaimReleaseRequest {
                        id: row.get(0)?,
                        claim_id: row.get(1)?,
                        requester: row.get(2)?,
                        owner: row.get(3)?,
                        globs,
                        reason: row.get(5)?,
                        status: row.get(6)?,
                        timeout_seconds: row.get(7)?,
                        created_at: row.get(8)?,
                        expires_at: row.get(9)?,
                    })
                })?
                .collect::<Result<Vec<_>, _>>()?;
            rows
        };

        for req in expired {
            let owner_status = self
                .get_session(&req.owner)?
                .map(|s| s.status)
                .unwrap_or_else(|| "expired".to_string());
            // Never auto-promote away from an active, blocked-on-human, or intentionally paused session.
            if matches!(owner_status.as_str(), "active" | "blocked" | "away") {
                continue;
            }
            if let Some(claim) = self.get_claim(&req.claim_id)? {
                if claim.status == "active" || claim.status == "stale" {
                    let _ = self.carve_claim_globs(
                        &req.claim_id,
                        &req.globs,
                        "system",
                        "stolen",
                        "claim.stolen",
                        "claim.partially_stolen",
                        Some(&format!(
                            "release request {} timed out with owner {}",
                            req.id, owner_status
                        )),
                    )?;
                }
            }
            self.conn.execute(
                "UPDATE claim_release_requests SET status = 'promoted' WHERE id = ?1",
                params![req.id],
            )?;
            self.append_event(
                "system",
                "claim.release_promoted",
                Some(&req.id),
                &serde_json::json!({
                    "claim_id": req.claim_id,
                    "requester": req.requester,
                    "owner": req.owner,
                    "owner_status": owner_status,
                    "globs": req.globs,
                }),
            )?;
            let _ = self.send_message(MessageSendRequest {
                from: "system".to_string(),
                to: vec![format!("@{}", req.requester), format!("@{}", req.owner)],
                kind: "info".to_string(),
                body: format!(
                    "Release request `{}` for claim `{}` ([{}]) auto-promoted after owner `{}` became `{owner_status}`; `{}` may now acquire the scope.",
                    req.id,
                    req.claim_id,
                    req.globs.join(", "),
                    req.owner,
                    req.requester,
                ),
                refs: req.globs,
                thread_id: None,
                reply_to: None,
                allow_secret_like: true,
                allow_unknown_recipient: true,
                ..Default::default()
            });
        }
        Ok(())
    }

    pub fn upsert_task(
        &self,
        req: TaskUpsertRequest,
        repo_root: Option<&Path>,
    ) -> Result<Task, AppError> {
        let id = req
            .id
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(new_ulid);

        let existing = self.get_task(&id)?;
        if let Some(ref prev) = existing {
            if prev.owner_only {
                if let Some(ref prev_owner) = prev.owner {
                    let norm_owner = prev_owner.trim_start_matches('@');
                    let norm_actor = req.updated_by.trim_start_matches('@');
                    if norm_actor != norm_owner && norm_actor != "system" {
                        return Err(AppError::InvalidInput(format!(
                            "task `{id}` is owner-only (owned by `{prev_owner}`); message `@{norm_owner}` or open a proposal instead"
                        )));
                    }
                }
            }
        }

        let kind = req
            .kind
            .or_else(|| existing.as_ref().map(|t| t.kind.clone()))
            .unwrap_or_else(|| "task".to_string())
            .to_ascii_lowercase();
        if kind != "task" && kind != "request" {
            return Err(AppError::InvalidInput(format!(
                "invalid task kind `{kind}`; expected `task` or `request`"
            )));
        }

        let title = match req.title {
            Some(t) => guard_text("title", &t, &self.config.security, req.allow_secret_like)?,
            None => existing.as_ref().map(|t| t.title.clone()).ok_or_else(|| {
                AppError::InvalidInput("task `--title` is required when creating a task".into())
            })?,
        };
        let status = req
            .status
            .or_else(|| existing.as_ref().map(|t| t.status.clone()))
            .unwrap_or_else(|| "open".to_string());
        validate_task_status(&status)?;

        let owner = req
            .owner
            .or_else(|| existing.as_ref().and_then(|t| t.owner.clone()));

        let scope = match req.scope {
            Some(list) => {
                let mut norm = Vec::with_capacity(list.len());
                for s in list {
                    norm.push(normalize_scope_target(&s, repo_root)?);
                }
                norm
            }
            None => existing
                .as_ref()
                .map(|t| t.scope.clone())
                .unwrap_or_default(),
        };

        let repro_cmd = guard_opt_text(
            "repro_cmd",
            req.repro_cmd
                .or_else(|| existing.as_ref().and_then(|t| t.repro_cmd.clone())),
            &self.config.security,
            req.allow_secret_like,
        )?;

        let depends_on = req.depends_on.unwrap_or_else(|| {
            existing
                .as_ref()
                .map(|t| t.depends_on.clone())
                .unwrap_or_default()
        });
        let acceptance = guard_opt_text(
            "acceptance",
            req.acceptance
                .or_else(|| existing.as_ref().and_then(|t| t.acceptance.clone())),
            &self.config.security,
            req.allow_secret_like,
        )?;
        let doc_refs = match req.doc_refs {
            Some(list) => normalize_doc_refs(&list, repo_root)?,
            None => existing
                .as_ref()
                .map(|t| t.doc_refs.clone())
                .unwrap_or_default(),
        };

        let durable = req
            .durable
            .unwrap_or_else(|| existing.as_ref().map(|t| t.durable).unwrap_or(false));
        let url = req
            .url
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .or_else(|| existing.as_ref().and_then(|t| t.url.clone()));
        let head = guard_opt_text(
            "head",
            req.head
                .or_else(|| existing.as_ref().and_then(|t| t.head.clone())),
            &self.config.security,
            req.allow_secret_like,
        )?;
        let base = guard_opt_text(
            "base",
            req.base
                .or_else(|| existing.as_ref().and_then(|t| t.base.clone())),
            &self.config.security,
            req.allow_secret_like,
        )?;
        let ci = guard_opt_text(
            "ci",
            req.ci
                .or_else(|| existing.as_ref().and_then(|t| t.ci.clone())),
            &self.config.security,
            req.allow_secret_like,
        )?;
        let review = guard_opt_text(
            "review",
            req.review
                .or_else(|| existing.as_ref().and_then(|t| t.review.clone())),
            &self.config.security,
            req.allow_secret_like,
        )?;
        let reviewers = req.reviewers.unwrap_or_else(|| {
            existing
                .as_ref()
                .map(|t| t.reviewers.clone())
                .unwrap_or_default()
        });
        let writer = guard_opt_text(
            "writer",
            req.writer
                .or_else(|| existing.as_ref().and_then(|t| t.writer.clone())),
            &self.config.security,
            req.allow_secret_like,
        )?;
        let observed_at = match req.observed_at {
            Some(ts) => {
                let parsed = parse_ts(ts.trim())?;
                Some(fmt_ts(parsed))
            }
            None => existing.as_ref().and_then(|t| t.observed_at.clone()),
        };
        let owner_only = req
            .owner_only
            .unwrap_or_else(|| existing.as_ref().map(|t| t.owner_only).unwrap_or(false));

        let updated_at = fmt_ts(now_utc());
        let scope_json =
            serde_json::to_string(&scope).map_err(|e| AppError::Internal(anyhow::anyhow!(e)))?;
        let depends_json = serde_json::to_string(&depends_on)
            .map_err(|e| AppError::Internal(anyhow::anyhow!(e)))?;
        let doc_refs_json =
            serde_json::to_string(&doc_refs).map_err(|e| AppError::Internal(anyhow::anyhow!(e)))?;
        let reviewers_json = serde_json::to_string(&reviewers)
            .map_err(|e| AppError::Internal(anyhow::anyhow!(e)))?;

        self.conn.execute(
            r#"
            INSERT INTO tasks (id, kind, title, status, owner, scope_json, repro_cmd, depends_on_json, acceptance, doc_refs_json, durable, url, head, base, ci, review, reviewers_json, writer, observed_at, owner_only, updated_at, updated_by)
            VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?19, ?20, ?21, ?22)
            ON CONFLICT(id) DO UPDATE SET
              kind = excluded.kind,
              title = excluded.title,
              status = excluded.status,
              owner = excluded.owner,
              scope_json = excluded.scope_json,
              repro_cmd = excluded.repro_cmd,
              depends_on_json = excluded.depends_on_json,
              acceptance = excluded.acceptance,
              doc_refs_json = excluded.doc_refs_json,
              durable = MAX(tasks.durable, excluded.durable),
              url = excluded.url,
              head = excluded.head,
              base = excluded.base,
              ci = excluded.ci,
              review = excluded.review,
              reviewers_json = excluded.reviewers_json,
              writer = excluded.writer,
              observed_at = excluded.observed_at,
              owner_only = excluded.owner_only,
              updated_at = excluded.updated_at,
              updated_by = excluded.updated_by
            "#,
            params![
                id,
                kind,
                title,
                status,
                owner,
                scope_json,
                repro_cmd,
                depends_json,
                acceptance,
                doc_refs_json,
                if durable { 1 } else { 0 },
                url,
                head,
                base,
                ci,
                review,
                reviewers_json,
                writer,
                observed_at,
                if owner_only { 1 } else { 0 },
                updated_at,
                req.updated_by
            ],
        )?;

        self.append_event(
            &req.updated_by,
            "task.upserted",
            Some(&id),
            &serde_json::json!({ "kind": kind, "status": status, "owner": owner }),
        )?;

        let auto_note = req.note.as_deref().map(str::trim).filter(|s| !s.is_empty());
        if let Some(note_body) = auto_note {
            let _ = self.add_task_note(&id, &req.updated_by, note_body, req.allow_secret_like)?;
            if status == "blocked" {
                let _ = self.set_hold(
                    &req.updated_by,
                    &id,
                    note_body,
                    None,
                    req.allow_secret_like,
                    repo_root,
                )?;
            }
        }

        let mut warnings = Vec::new();
        if matches!(status.as_str(), "review" | "done") {
            let mut hold_targets = vec![id.clone()];
            if let Some(ref u) = url {
                hold_targets.push(u.clone());
            }
            hold_targets.extend(scope.iter().cloned());
            let active_holds =
                self.holds_matching_targets(&hold_targets, Some(&req.updated_by), repo_root)?;
            let mut notified_holders = BTreeSet::new();
            for h in &active_holds {
                warnings.push(format!(
                    "task `{id}` moved to `{status}` while held (`{}` on `{}` by @{}: {})",
                    h.id, h.target, h.holder, h.reason
                ));
                if notified_holders.insert(h.holder.clone()) {
                    let _ = self.send_message(MessageSendRequest {
                        from: req.updated_by.clone(),
                        to: vec![format!("@{}", h.holder)],
                        kind: "warning".to_string(),
                        body: format!(
                            "@{} `{}` moved held task `{id}` to `{status}` (your hold `{}` on `{}`: {})",
                            h.holder, req.updated_by, h.id, h.target, h.reason
                        ),
                        refs: vec![id.clone()],
                        thread_id: None,
                        reply_to: None,
                        allow_secret_like: true,
                        allow_unknown_recipient: true,
                        ..Default::default()
                    });
                }
            }
        }

        let active_holds =
            self.active_holds_for_task_parts(&id, url.as_deref(), &scope, repo_root)?;

        Ok(Task {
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
            durable_path: None,
            url,
            head,
            base,
            ci,
            review,
            reviewers,
            writer,
            observed_at,
            owner_only,
            updated_at,
            updated_by: req.updated_by,
            active_holds,
            warnings,
        })
    }

    pub fn batch_upsert_tasks(
        &self,
        items: Vec<Result<TaskUpsertRequest, AppError>>,
        repo_root: Option<&Path>,
    ) -> Result<(Vec<Task>, crate::model::BatchWriteReport), AppError> {
        self.conn.execute_batch("BEGIN IMMEDIATE;")?;
        let mut written = Vec::new();
        let mut results = Vec::with_capacity(items.len());
        let mut succeeded = 0usize;
        let mut failed = 0usize;

        for (index, item) in items.into_iter().enumerate() {
            let sp = format!("sp_{index}");
            if let Err(e) = self.conn.execute_batch(&format!("SAVEPOINT {sp};")) {
                let _ = self.conn.execute_batch("ROLLBACK;");
                return Err(e.into());
            }
            match item.and_then(|req| self.upsert_task(req, repo_root)) {
                Ok(task) => {
                    if let Err(e) = self.conn.execute_batch(&format!("RELEASE SAVEPOINT {sp};")) {
                        let _ = self.conn.execute_batch("ROLLBACK;");
                        return Err(e.into());
                    }
                    results.push(crate::model::BatchItemResult {
                        index,
                        ok: true,
                        id: Some(task.id.clone()),
                        key: None,
                        error: None,
                    });
                    written.push(task);
                    succeeded += 1;
                }
                Err(err) => {
                    let _ = self.conn.execute_batch(&format!(
                        "ROLLBACK TO SAVEPOINT {sp}; RELEASE SAVEPOINT {sp};"
                    ));
                    results.push(crate::model::BatchItemResult {
                        index,
                        ok: false,
                        id: None,
                        key: None,
                        error: Some(err.to_string()),
                    });
                    failed += 1;
                }
            }
        }

        if let Err(e) = self.conn.execute_batch("COMMIT;") {
            let _ = self.conn.execute_batch("ROLLBACK;");
            return Err(e.into());
        }

        Ok((
            written,
            crate::model::BatchWriteReport {
                results,
                succeeded,
                failed,
            },
        ))
    }

    pub fn get_task(&self, id: &str) -> Result<Option<Task>, AppError> {
        self.conn
            .query_row(
                "SELECT id, kind, title, status, owner, scope_json, repro_cmd, depends_on_json, acceptance, doc_refs_json, durable, updated_at, updated_by, url, head, base, ci, review, reviewers_json, writer, observed_at, owner_only FROM tasks WHERE id = ?1",
                params![id],
                row_to_task,
            )
            .optional()
            .map_err(AppError::from)
    }

    pub fn list_tasks(&self, include_done: bool) -> Result<Vec<Task>, AppError> {
        let sql = if include_done {
            "SELECT id, kind, title, status, owner, scope_json, repro_cmd, depends_on_json, acceptance, doc_refs_json, durable, updated_at, updated_by, url, head, base, ci, review, reviewers_json, writer, observed_at, owner_only FROM tasks ORDER BY updated_at DESC"
        } else {
            "SELECT id, kind, title, status, owner, scope_json, repro_cmd, depends_on_json, acceptance, doc_refs_json, durable, updated_at, updated_by, url, head, base, ci, review, reviewers_json, writer, observed_at, owner_only FROM tasks WHERE status NOT IN ('done', 'cancelled') ORDER BY updated_at DESC"
        };
        let mut stmt = self.conn.prepare(sql)?;
        let rows = stmt
            .query_map([], row_to_task)?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    pub fn add_task_note(
        &self,
        task_id: &str,
        author: &str,
        body: &str,
        allow_secret_like: bool,
    ) -> Result<TaskNote, AppError> {
        let trimmed_id = task_id.trim();
        let task = self.get_task(trimmed_id)?.ok_or_else(|| {
            AppError::InvalidInput(format!(
                "unknown task `{trimmed_id}`; list tasks with `parley task list` or `parley board`"
            ))
        })?;
        if task.owner_only {
            if let Some(ref owner) = task.owner {
                if owner != author {
                    return Err(AppError::InvalidInput(format!(
                        "task `{}` is `owner_only` (owned by `{owner}`) and cannot be noted by `{author}`",
                        task.id
                    )));
                }
            }
        }
        let clean_body = guard_text(
            "note",
            body.trim(),
            &self.config.security,
            allow_secret_like,
        )?;
        if clean_body.is_empty() {
            return Err(AppError::InvalidInput("task note cannot be empty".into()));
        }
        let id = new_ulid();
        let created_at = fmt_ts(now_utc());
        let seq = self.append_event(
            author,
            "task.noted",
            Some(&task.id),
            &serde_json::json!({ "note_id": id, "body": clean_body }),
        )?;
        self.conn.execute(
            "INSERT INTO task_notes (id, task_id, author, body, seq, created_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![id, task.id, author, clean_body, seq, created_at],
        )?;
        self.conn.execute(
            "UPDATE tasks SET updated_at = ?2, updated_by = ?3 WHERE id = ?1",
            params![task.id, created_at, author],
        )?;
        Ok(TaskNote {
            id,
            task_id: task.id,
            author: author.to_string(),
            body: clean_body,
            seq,
            created_at,
        })
    }

    pub fn list_task_notes(&self, task_id: &str, limit: usize) -> Result<Vec<TaskNote>, AppError> {
        let mut stmt = self.conn.prepare(
            "SELECT id, task_id, author, body, seq, created_at FROM task_notes WHERE task_id = ?1 ORDER BY seq DESC LIMIT ?2",
        )?;
        let rows = stmt
            .query_map(params![task_id, limit as i64], |row| {
                Ok(TaskNote {
                    id: row.get(0)?,
                    task_id: row.get(1)?,
                    author: row.get(2)?,
                    body: row.get(3)?,
                    seq: row.get(4)?,
                    created_at: row.get(5)?,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    pub fn all_task_notes_map(
        &self,
        limit_per_task: usize,
    ) -> Result<BTreeMap<String, Vec<TaskNote>>, AppError> {
        let mut stmt = self.conn.prepare(
            "SELECT id, task_id, author, body, seq, created_at FROM task_notes ORDER BY seq DESC",
        )?;
        let rows = stmt
            .query_map([], |row| {
                Ok(TaskNote {
                    id: row.get(0)?,
                    task_id: row.get(1)?,
                    author: row.get(2)?,
                    body: row.get(3)?,
                    seq: row.get(4)?,
                    created_at: row.get(5)?,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
        let mut map: BTreeMap<String, Vec<TaskNote>> = BTreeMap::new();
        for note in rows {
            let entry = map.entry(note.task_id.clone()).or_default();
            if entry.len() < limit_per_task {
                entry.push(note);
            }
        }
        Ok(map)
    }

    pub fn latest_task_notes_map(&self) -> Result<BTreeMap<String, TaskNote>, AppError> {
        let mut stmt = self.conn.prepare(
            "SELECT id, task_id, author, body, seq, created_at FROM task_notes ORDER BY seq DESC",
        )?;
        let rows = stmt
            .query_map([], |row| {
                Ok(TaskNote {
                    id: row.get(0)?,
                    task_id: row.get(1)?,
                    author: row.get(2)?,
                    body: row.get(3)?,
                    seq: row.get(4)?,
                    created_at: row.get(5)?,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
        let mut map = BTreeMap::new();
        for note in rows {
            map.entry(note.task_id.clone()).or_insert(note);
        }
        Ok(map)
    }

    pub fn list_task_ids_changed_since(
        &self,
        since_seq: i64,
    ) -> Result<BTreeSet<String>, AppError> {
        let mut stmt = self.conn.prepare(
            "SELECT entity_id FROM events WHERE seq > ?1 AND type IN ('task.upserted', 'task.noted') AND entity_id IS NOT NULL",
        )?;
        let ids = stmt
            .query_map(params![since_seq], |row| row.get::<_, String>(0))?
            .collect::<Result<BTreeSet<_>, _>>()?;
        Ok(ids)
    }

    pub fn build_board(
        &self,
        project_id: &str,
        owner: Option<&str>,
        include_done: bool,
        since_seq: Option<i64>,
    ) -> Result<BoardReport, AppError> {
        self.build_board_with_query(BoardQuery {
            project_id,
            owner,
            include_done,
            since_seq,
            include_unattended_changes: false,
            limit: None,
        })
    }

    pub fn build_board_with_query(&self, q: BoardQuery<'_>) -> Result<BoardReport, AppError> {
        let now = now_utc();
        let tasks = self.list_tasks(q.include_done)?;
        let sessions = self.list_sessions(true)?;
        let session_status: BTreeMap<String, String> = sessions
            .into_iter()
            .map(|s| (s.agent_id, s.status))
            .collect();
        let latest_notes = self.latest_task_notes_map()?;

        let task_change_seqs: Option<BTreeMap<String, i64>> = match q.since_seq {
            Some(since) => {
                let mut stmt = self.conn.prepare(
                    "SELECT entity_id, MAX(seq)
                     FROM events
                     WHERE seq > ?1
                       AND type IN ('task.upserted', 'task.noted')
                       AND entity_id IS NOT NULL
                     GROUP BY entity_id",
                )?;
                let map = stmt
                    .query_map(params![since], |row| {
                        Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?))
                    })?
                    .collect::<Result<BTreeMap<_, _>, _>>()?;
                Some(map)
            }
            None => None,
        };

        let owner_transition_seqs: Option<BTreeMap<String, i64>> =
            match (q.since_seq, q.include_unattended_changes) {
                (Some(since), true) => {
                    let mut stmt = self.conn.prepare(
                        "SELECT entity_id, MAX(seq)
                         FROM events
                         WHERE seq > ?1
                           AND type IN ('session.left', 'session.expired', 'session.joined')
                           AND entity_id IS NOT NULL
                         GROUP BY entity_id",
                    )?;
                    let map = stmt
                        .query_map(params![since], |row| {
                            Ok((
                                row.get::<_, String>(0)?
                                    .trim()
                                    .trim_start_matches('@')
                                    .to_string(),
                                row.get::<_, i64>(1)?,
                            ))
                        })?
                        .collect::<Result<BTreeMap<_, _>, _>>()?;
                    Some(map)
                }
                _ => None,
            };

        let owner_filter = q
            .owner
            .map(|o| o.trim().trim_start_matches('@').to_string())
            .filter(|o| !o.is_empty());

        let column_order: Vec<&str> = if q.include_done {
            vec![
                "in_progress",
                "review",
                "blocked",
                "open",
                "done",
                "cancelled",
            ]
        } else {
            vec!["in_progress", "review", "blocked", "open"]
        };

        let mut matched: Vec<(BoardEntry, i64)> = Vec::new();
        for t in tasks {
            let norm_owner = t
                .owner
                .as_deref()
                .map(|o| o.trim().trim_start_matches('@'))
                .filter(|o| !o.is_empty());
            if let Some(ref of) = owner_filter {
                if norm_owner != Some(of.as_str()) {
                    continue;
                }
            }
            let is_open = t.status != "done" && t.status != "cancelled";
            let change_seq = if let Some(ref tseqs) = task_change_seqs {
                let t_seq = tseqs.get(&t.id).copied();
                let o_seq = if is_open {
                    norm_owner.and_then(|o| {
                        owner_transition_seqs
                            .as_ref()
                            .and_then(|m| m.get(o).copied())
                    })
                } else {
                    None
                };
                match (t_seq, o_seq) {
                    (Some(a), Some(b)) => a.max(b),
                    (Some(a), None) => a,
                    (None, Some(b)) => b,
                    (None, None) => continue,
                }
            } else {
                0
            };

            let owner_status = norm_owner.and_then(|o| session_status.get(o)).cloned();
            let unattended = is_open
                && norm_owner.is_some()
                && !matches!(
                    owner_status.as_deref(),
                    Some("active" | "stale" | "blocked" | "away")
                );
            let age_seconds = parse_ts(&t.updated_at)
                .map(|ts| (now - ts).num_seconds().max(0))
                .unwrap_or(0);
            let latest_note = latest_notes.get(&t.id).cloned();
            let active_holds =
                self.active_holds_for_task_parts(&t.id, t.url.as_deref(), &t.scope, None)?;
            matched.push((
                BoardEntry {
                    task: t,
                    unattended,
                    owner_status,
                    latest_note,
                    age_seconds,
                    active_holds,
                },
                change_seq,
            ));
        }

        let use_pagination_meta = q.since_seq.is_some() || q.limit.is_some();
        let (kept_entries, next_cursor, has_more, total_matched) = if use_pagination_meta {
            matched.sort_by(|(a, sa), (b, sb)| sa.cmp(sb).then_with(|| a.task.id.cmp(&b.task.id)));
            let total = matched.len();
            if let Some(lim) = q.limit.filter(|&n| n > 0) {
                if total > lim {
                    let cutoff_seq = matched[lim].1;
                    if q.since_seq.is_some() {
                        let any_strictly_before =
                            matched[..lim].iter().any(|(_, s)| *s < cutoff_seq);
                        let split_idx = if any_strictly_before {
                            matched.iter().take_while(|(_, s)| *s < cutoff_seq).count()
                        } else {
                            matched.iter().take_while(|(_, s)| *s <= cutoff_seq).count()
                        };
                        let has_more = split_idx < total;
                        matched.truncate(split_idx);
                        let next_c = matched.last().map(|(_, s)| *s).or(q.since_seq);
                        let entries: Vec<BoardEntry> =
                            matched.into_iter().map(|(e, _)| e).collect();
                        (entries, next_c, has_more, Some(total))
                    } else {
                        matched.truncate(lim);
                        let entries: Vec<BoardEntry> =
                            matched.into_iter().map(|(e, _)| e).collect();
                        (entries, Some(self.latest_seq()?), true, Some(total))
                    }
                } else {
                    let next_c = matched.last().map(|(_, s)| *s).or(q.since_seq);
                    let entries: Vec<BoardEntry> = matched.into_iter().map(|(e, _)| e).collect();
                    (entries, next_c, false, Some(total))
                }
            } else {
                let next_c = matched.last().map(|(_, s)| *s).or(q.since_seq);
                let entries: Vec<BoardEntry> = matched.into_iter().map(|(e, _)| e).collect();
                (entries, next_c, false, Some(total))
            }
        } else {
            let entries: Vec<BoardEntry> = matched.into_iter().map(|(e, _)| e).collect();
            (entries, None, false, None)
        };

        let mut by_col: BTreeMap<String, Vec<BoardEntry>> = BTreeMap::new();
        for col in &column_order {
            by_col.insert((*col).to_string(), Vec::new());
        }
        let mut counts: BTreeMap<String, usize> = BTreeMap::new();
        let mut total_open = 0usize;
        let mut unattended_count = 0usize;
        for entry in kept_entries {
            let is_open = entry.task.status != "done" && entry.task.status != "cancelled";
            if is_open {
                total_open += 1;
                if entry.unattended {
                    unattended_count += 1;
                }
            }
            *counts.entry(entry.task.status.clone()).or_insert(0) += 1;
            by_col
                .entry(entry.task.status.clone())
                .or_default()
                .push(entry);
        }

        let mut columns = Vec::new();
        for status in column_order {
            if let Some(entries) = by_col.remove(status) {
                if !entries.is_empty() {
                    columns.push(BoardColumn {
                        status: status.to_string(),
                        entries,
                    });
                }
            }
        }
        for (status, entries) in by_col {
            if !entries.is_empty() {
                columns.push(BoardColumn { status, entries });
            }
        }

        Ok(BoardReport {
            project_id: q.project_id.to_string(),
            total_open,
            unattended_count,
            counts,
            columns,
            next_cursor,
            has_more,
            total_matched,
        })
    }

    pub fn list_tasks_filtered(&self, filter: &TaskListFilter) -> Result<TaskListResult, AppError> {
        let since_ts = crate::telemetry::parse_since_window(filter.updated_since.as_deref())?;
        let owner_filter = filter
            .owner
            .as_deref()
            .map(|o| o.trim().trim_start_matches('@').to_string())
            .filter(|o| !o.is_empty());
        let status_filter = filter
            .status
            .as_deref()
            .map(|s| s.trim().to_ascii_lowercase())
            .filter(|s| !s.is_empty());
        let include_done =
            filter.include_done || matches!(status_filter.as_deref(), Some("done" | "cancelled"));

        let all = self.list_tasks(include_done)?;
        let mut matched: Vec<Task> = all
            .into_iter()
            .filter(|t| {
                if let Some(owner) = &owner_filter {
                    let task_owner = t.owner.as_deref().map(|o| o.trim_start_matches('@'));
                    if task_owner != Some(owner.as_str()) {
                        return false;
                    }
                }
                if let Some(status) = &status_filter {
                    if !t.status.eq_ignore_ascii_case(status) {
                        return false;
                    }
                }
                if let Some(since) = &since_ts {
                    if t.updated_at.as_str() < since.as_str() {
                        return false;
                    }
                }
                true
            })
            .collect();

        let total_matched = matched.len();
        if let Some(limit) = filter.limit.filter(|&n| n > 0) {
            if matched.len() > limit {
                matched.truncate(limit);
            }
        }
        let remaining = total_matched.saturating_sub(matched.len());
        for t in &mut matched {
            t.active_holds = self
                .active_holds_for_task_parts(&t.id, t.url.as_deref(), &t.scope, None)
                .unwrap_or_default();
        }

        Ok(TaskListResult {
            tasks: matched,
            total_matched,
            remaining,
        })
    }

    pub fn record_fact(
        &self,
        req: FactRecordRequest,
        repo_root: Option<&Path>,
    ) -> Result<Fact, AppError> {
        let key = req.key.trim().to_string();
        if key.is_empty() {
            return Err(AppError::InvalidInput("fact `key` cannot be empty".into()));
        }
        let statement = guard_text(
            "statement",
            req.statement.trim(),
            &self.config.security,
            req.allow_secret_like,
        )?;
        if statement.is_empty() {
            return Err(AppError::InvalidInput(
                "fact `statement` cannot be empty".into(),
            ));
        }

        let mut norm_scope = Vec::with_capacity(req.scope.len());
        for s in &req.scope {
            norm_scope.push(normalize_scope_target(s, repo_root)?);
        }
        let doc_refs = normalize_doc_refs(&req.doc_refs, repo_root)?;

        let id = req.id.unwrap_or_else(new_ulid);
        let existing_same_id: Option<String> = self
            .conn
            .query_row("SELECT id FROM facts WHERE id = ?1", params![id], |row| {
                row.get(0)
            })
            .optional()?;
        if let Some(existing_id) = existing_same_id {
            return self
                .get_fact(&existing_id)?
                .ok_or_else(|| AppError::Internal(anyhow::anyhow!("fact disappeared")));
        }

        let prev_active_id: Option<String> = self
            .conn
            .query_row(
                "SELECT id FROM facts WHERE key = ?1 AND superseded_by IS NULL ORDER BY created_at DESC LIMIT 1",
                params![key],
                |row| row.get(0),
            )
            .optional()?;

        let created_at = req.created_at.unwrap_or_else(|| fmt_ts(now_utc()));
        let scope_json = serde_json::to_string(&norm_scope)
            .map_err(|e| AppError::Internal(anyhow::anyhow!(e)))?;
        let evidence_json = req
            .evidence
            .as_ref()
            .map(serde_json::to_string)
            .transpose()
            .map_err(|e| AppError::Internal(anyhow::anyhow!(e)))?;
        let doc_refs_json =
            serde_json::to_string(&doc_refs).map_err(|e| AppError::Internal(anyhow::anyhow!(e)))?;

        self.conn.execute(
            "INSERT INTO facts (id, key, statement, scope_json, evidence_json, doc_refs_json, pinned, author, supersedes_id, superseded_by, durable, created_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, NULL, ?10, ?11)",
            params![
                id,
                key,
                statement,
                scope_json,
                evidence_json,
                doc_refs_json,
                if req.pinned { 1 } else { 0 },
                req.author,
                prev_active_id,
                if req.durable { 1 } else { 0 },
                created_at
            ],
        )?;

        if let Some(ref prev_id) = prev_active_id {
            self.conn.execute(
                "UPDATE facts SET superseded_by = ?1 WHERE id = ?2",
                params![id, prev_id],
            )?;
            self.append_event(
                &req.author,
                "fact.superseded",
                Some(prev_id),
                &serde_json::json!({ "key": key, "superseded_by": id }),
            )?;
        }

        self.append_event(
            &req.author,
            "fact.recorded",
            Some(&id),
            &serde_json::json!({ "key": key, "pinned": req.pinned, "durable": req.durable }),
        )?;

        Ok(Fact {
            id,
            key,
            statement,
            scope: norm_scope,
            evidence: req.evidence,
            doc_refs,
            pinned: req.pinned,
            author: req.author,
            supersedes_id: prev_active_id,
            superseded_by: None,
            durable: req.durable,
            durable_path: None,
            created_at,
        })
    }

    pub fn batch_record_facts(
        &self,
        items: Vec<Result<FactRecordRequest, AppError>>,
        repo_root: Option<&Path>,
    ) -> Result<(Vec<Fact>, crate::model::BatchWriteReport), AppError> {
        self.conn.execute_batch("BEGIN IMMEDIATE;")?;
        let mut written = Vec::new();
        let mut results = Vec::with_capacity(items.len());
        let mut succeeded = 0usize;
        let mut failed = 0usize;

        for (index, item) in items.into_iter().enumerate() {
            let sp = format!("sp_{index}");
            if let Err(e) = self.conn.execute_batch(&format!("SAVEPOINT {sp};")) {
                let _ = self.conn.execute_batch("ROLLBACK;");
                return Err(e.into());
            }
            match item.and_then(|req| self.record_fact(req, repo_root)) {
                Ok(fact) => {
                    if let Err(e) = self.conn.execute_batch(&format!("RELEASE SAVEPOINT {sp};")) {
                        let _ = self.conn.execute_batch("ROLLBACK;");
                        return Err(e.into());
                    }
                    results.push(crate::model::BatchItemResult {
                        index,
                        ok: true,
                        id: Some(fact.id.clone()),
                        key: Some(fact.key.clone()),
                        error: None,
                    });
                    written.push(fact);
                    succeeded += 1;
                }
                Err(err) => {
                    let _ = self.conn.execute_batch(&format!(
                        "ROLLBACK TO SAVEPOINT {sp}; RELEASE SAVEPOINT {sp};"
                    ));
                    results.push(crate::model::BatchItemResult {
                        index,
                        ok: false,
                        id: None,
                        key: None,
                        error: Some(err.to_string()),
                    });
                    failed += 1;
                }
            }
        }

        if let Err(e) = self.conn.execute_batch("COMMIT;") {
            let _ = self.conn.execute_batch("ROLLBACK;");
            return Err(e.into());
        }

        Ok((
            written,
            crate::model::BatchWriteReport {
                results,
                succeeded,
                failed,
            },
        ))
    }

    pub fn get_fact(&self, id: &str) -> Result<Option<Fact>, AppError> {
        self.conn
            .query_row(
                "SELECT id, key, statement, scope_json, evidence_json, doc_refs_json, pinned, author, supersedes_id, superseded_by, durable, created_at FROM facts WHERE id = ?1",
                params![id],
                row_to_fact,
            )
            .optional()
            .map_err(AppError::from)
    }

    pub fn list_active_facts(&self) -> Result<Vec<Fact>, AppError> {
        let mut stmt = self.conn.prepare(
            "SELECT id, key, statement, scope_json, evidence_json, doc_refs_json, pinned, author, supersedes_id, superseded_by, durable, created_at FROM facts WHERE superseded_by IS NULL ORDER BY pinned DESC, created_at DESC",
        )?;
        let rows = stmt
            .query_map([], row_to_fact)?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    fn resolve_owned_message(
        &self,
        raw_target: &str,
        expected_sender: &str,
        verb: &str,
    ) -> Result<(i64, Vec<String>, Option<String>), AppError> {
        let trimmed = raw_target.trim();
        let parsed_seq: Option<i64> = trimmed.trim_start_matches('#').parse().ok();
        let row: Option<(i64, String, String, Option<String>)> = match parsed_seq {
            Some(seq_num) => self
                .conn
                .query_row(
                    "SELECT seq, sender, to_json, thread_id FROM messages WHERE id = ?1 OR seq = ?2 LIMIT 1",
                    params![trimmed, seq_num],
                    |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
                )
                .optional()?,
            None => self
                .conn
                .query_row(
                    "SELECT seq, sender, to_json, thread_id FROM messages WHERE id = ?1 LIMIT 1",
                    params![trimmed],
                    |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
                )
                .optional()?,
        };
        let Some((seq, sender, to_json, thread_id)) = row else {
            return Err(AppError::InvalidInput(format!(
                "{verb} target `{trimmed}` does not match any existing message id or seq"
            )));
        };
        if sender != expected_sender {
            return Err(AppError::InvalidInput(format!(
                "cannot {verb} message #{seq} sent by `{sender}`; only the original sender may {verb} it"
            )));
        }
        let orig_to: Vec<String> = serde_json::from_str(&to_json).unwrap_or_default();
        Ok((seq, orig_to, thread_id))
    }

    pub fn send_message(&self, req: MessageSendRequest) -> Result<Message, AppError> {
        let kind = req.kind.to_ascii_lowercase();
        if !matches!(
            kind.as_str(),
            "info" | "question" | "warning" | "request" | "blocker" | "intent"
        ) {
            return Err(AppError::InvalidInput(format!(
                "invalid message kind `{kind}`"
            )));
        }

        let mut target_details: Vec<(i64, Vec<String>, Option<String>)> = Vec::new();
        let mut resolved_corrects: Vec<i64> = Vec::new();
        for raw in parse_message_targets(&req.corrects) {
            let (seq, orig_to, orig_thread) =
                self.resolve_owned_message(&raw, &req.from, "correct")?;
            if !resolved_corrects.contains(&seq) {
                resolved_corrects.push(seq);
                target_details.push((seq, orig_to, orig_thread));
            }
        }
        let mut resolved_retracts: Vec<i64> = Vec::new();
        for raw in parse_message_targets(&req.retracts) {
            let (seq, orig_to, orig_thread) =
                self.resolve_owned_message(&raw, &req.from, "retract")?;
            if resolved_corrects.contains(&seq) {
                return Err(AppError::InvalidInput(format!(
                    "message #{seq} cannot appear in both `corrects` and `retracts`"
                )));
            }
            if !resolved_retracts.contains(&seq) {
                resolved_retracts.push(seq);
                target_details.push((seq, orig_to, orig_thread));
            }
        }

        let raw_body = if req.body.trim().is_empty()
            && !resolved_retracts.is_empty()
            && resolved_corrects.is_empty()
        {
            let tags: Vec<String> = resolved_retracts.iter().map(|s| format!("#{s}")).collect();
            format!("Retracted {}", tags.join(", "))
        } else {
            req.body.trim().to_string()
        };
        let body = guard_text(
            "body",
            &raw_body,
            &self.config.security,
            req.allow_secret_like,
        )?;
        if body.is_empty() {
            return Err(AppError::InvalidInput(
                "message `body` cannot be empty".into(),
            ));
        }

        let mut raw_to: Vec<String> = Vec::new();
        for entry in &req.to {
            if entry.trim().is_empty() {
                return Err(AppError::InvalidInput("recipient cannot be empty".into()));
            }
            for part in entry.split(',') {
                let p = part.trim();
                if p.is_empty() {
                    return Err(AppError::InvalidInput("recipient cannot be empty".into()));
                }
                if !raw_to.iter().any(|existing| existing == p) {
                    raw_to.push(p.to_string());
                }
            }
        }
        if raw_to.is_empty() && !target_details.is_empty() {
            for (_, orig_to, _) in &target_details {
                for r in orig_to {
                    if !raw_to.iter().any(|existing| existing == r) {
                        raw_to.push(r.clone());
                    }
                }
            }
        }
        let now = now_utc();
        let allow_unknown = req.allow_unknown_recipient || req.from == "system";
        let mut to: Vec<String> = Vec::new();
        let mut warnings = Vec::new();
        for recipient in raw_to {
            if recipient.starts_with('#') {
                if recipient == "#" || recipient.chars().any(char::is_whitespace) {
                    return Err(AppError::InvalidInput(format!(
                        "invalid topic recipient `{recipient}`"
                    )));
                }
                if !to.iter().any(|existing| existing == &recipient) {
                    to.push(recipient);
                }
                continue;
            }
            let (canonical_id, warns) =
                self.validate_recipient_agent(&recipient, allow_unknown, now)?;
            warnings.extend(warns);
            let normalized = format!("@{canonical_id}");
            if !to.iter().any(|existing| existing == &normalized) {
                to.push(normalized);
            }
        }
        if to.is_empty() {
            to.push("#all".to_string());
        }

        // Ensure every prior reader whose cursor or read state had already passed an updated
        // original is directly included in recipients if not already covered.
        for (orig_seq, orig_to, _) in &target_details {
            let mut reader_stmt = self.conn.prepare(
                "SELECT DISTINCT agent_id FROM cursors WHERE last_seq >= ?1
                 UNION
                 SELECT DISTINCT agent_id FROM message_reads WHERE seq = ?1",
            )?;
            let readers = reader_stmt
                .query_map(params![orig_seq], |row| row.get::<_, String>(0))?
                .collect::<Result<Vec<_>, _>>()?;
            for reader in readers {
                if reader == req.from || !recipient_covers_agent(orig_to, &reader) {
                    continue;
                }
                if !recipient_covers_agent(&to, &reader) {
                    to.push(format!("@{reader}"));
                }
            }
        }

        let reply_to = req
            .reply_to
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        let mut thread_id = req
            .thread_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        let mut replied_parent_seq: Option<i64> = None;
        if let Some(ref target) = reply_to {
            let parsed_seq: Option<i64> = target.trim_start_matches('#').parse().ok();
            let parent_row: Option<(i64, Option<String>)> = match parsed_seq {
                Some(seq_num) => self
                    .conn
                    .query_row(
                        "SELECT seq, thread_id FROM messages WHERE id = ?1 OR seq = ?2 LIMIT 1",
                        params![target, seq_num],
                        |row| Ok((row.get(0)?, row.get(1)?)),
                    )
                    .optional()?,
                None => self
                    .conn
                    .query_row(
                        "SELECT seq, thread_id FROM messages WHERE id = ?1 LIMIT 1",
                        params![target],
                        |row| Ok((row.get(0)?, row.get(1)?)),
                    )
                    .optional()?,
            };
            let (parent_seq, parent_thread) = parent_row.ok_or_else(|| {
                AppError::InvalidInput(format!(
                    "reply_to `{target}` does not match any existing message id or seq"
                ))
            })?;
            replied_parent_seq = Some(parent_seq);
            if thread_id.is_none() {
                thread_id = parent_thread;
            }
        }
        if thread_id.is_none() {
            thread_id = target_details.iter().find_map(|(_, _, tid)| tid.clone());
        }

        let id = new_ulid();
        let created_at = fmt_ts(now_utc());
        let to_json =
            serde_json::to_string(&to).map_err(|e| AppError::Internal(anyhow::anyhow!(e)))?;
        let refs_json =
            serde_json::to_string(&req.refs).map_err(|e| AppError::Internal(anyhow::anyhow!(e)))?;
        let corrects_json = serde_json::to_string(&resolved_corrects)
            .map_err(|e| AppError::Internal(anyhow::anyhow!(e)))?;
        let retracts_json = serde_json::to_string(&resolved_retracts)
            .map_err(|e| AppError::Internal(anyhow::anyhow!(e)))?;

        let seq = self.append_event(
            &req.from,
            "message.sent",
            Some(&id),
            &serde_json::json!({
                "to": to,
                "kind": kind,
                "thread_id": thread_id,
                "corrects": resolved_corrects,
                "retracts": resolved_retracts,
            }),
        )?;

        self.conn.execute(
            "INSERT INTO messages (seq, id, sender, to_json, kind, body, refs_json, thread_id, reply_to, created_at, corrects_json, retracts_json, corrected_by, retracted_by)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, NULL, NULL)",
            params![
                seq,
                id,
                req.from,
                to_json,
                kind,
                body,
                refs_json,
                thread_id,
                reply_to,
                created_at,
                corrects_json,
                retracts_json
            ],
        )?;

        for &orig_seq in &resolved_corrects {
            self.conn.execute(
                "UPDATE messages SET corrected_by = ?1 WHERE seq = ?2",
                params![seq, orig_seq],
            )?;
        }
        for &orig_seq in &resolved_retracts {
            self.conn.execute(
                "UPDATE messages SET retracted_by = ?1 WHERE seq = ?2",
                params![seq, orig_seq],
            )?;
        }

        if let Some(parent_seq) = replied_parent_seq {
            if req.from != "system" {
                let _ = self.record_message_reads(&req.from, &[parent_seq]);
                let cursor: i64 = self
                    .conn
                    .query_row(
                        "SELECT COALESCE((SELECT last_seq FROM cursors WHERE agent_id = ?1), 0)",
                        params![req.from],
                        |row| row.get(0),
                    )
                    .unwrap_or(0);
                if cursor < parent_seq {
                    warnings.push(format!(
                        "your read cursor is at seq {cursor}, behind replied message #{parent_seq}; run `parley brief --ack` to advance it"
                    ));
                }
            }
        }

        Ok(Message {
            seq,
            id,
            from: req.from,
            to,
            kind,
            body,
            refs: req.refs,
            thread_id,
            reply_to,
            corrects: resolved_corrects,
            retracts: resolved_retracts,
            corrected_by: None,
            retracted_by: None,
            created_at,
            warnings,
        })
    }

    pub fn list_messages_since(&self, since_seq: i64) -> Result<Vec<Message>, AppError> {
        let mut stmt = self.conn.prepare(
            "SELECT seq, id, sender, to_json, kind, body, refs_json, thread_id, reply_to, created_at, corrects_json, retracts_json, corrected_by, retracted_by FROM messages WHERE seq > ?1 ORDER BY seq ASC",
        )?;
        let rows = stmt
            .query_map(params![since_seq], row_to_message)?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    pub fn list_messages_in_thread(
        &self,
        thread_id: &str,
        since_seq: i64,
    ) -> Result<Vec<Message>, AppError> {
        let mut stmt = self.conn.prepare(
            "SELECT seq, id, sender, to_json, kind, body, refs_json, thread_id, reply_to, created_at, corrects_json, retracts_json, corrected_by, retracted_by FROM messages WHERE thread_id = ?1 AND seq > ?2 ORDER BY seq ASC",
        )?;
        let rows = stmt
            .query_map(params![thread_id, since_seq], row_to_message)?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    /// Creates a new structured consensus `Proposal` and opens a thread for discussion.
    pub fn create_proposal(
        &self,
        req: ProposalCreateRequest,
        repo_root: Option<&Path>,
    ) -> Result<Proposal, AppError> {
        let title = guard_text(
            "title",
            req.title.trim(),
            &self.config.security,
            req.allow_secret_like,
        )?;
        if title.is_empty() {
            return Err(AppError::InvalidInput(
                "proposal `title` cannot be empty".into(),
            ));
        }
        let body = guard_text(
            "body",
            req.body.trim(),
            &self.config.security,
            req.allow_secret_like,
        )?;
        if body.is_empty() {
            return Err(AppError::InvalidInput(
                "proposal `body` cannot be empty".into(),
            ));
        }

        let id = req.id.unwrap_or_else(new_ulid);
        if let Some(existing) = self.get_proposal(&id)? {
            return Ok(existing);
        }

        let mut norm_scope = Vec::with_capacity(req.scope.len());
        for s in &req.scope {
            norm_scope.push(normalize_scope_target(s, repo_root)?);
        }
        let doc_refs = normalize_doc_refs(&req.doc_refs, repo_root)?;
        let thread_id = req.thread_id.unwrap_or_else(|| {
            let short: String = id.chars().take(10).collect();
            format!("prop-{}", short.to_ascii_lowercase())
        });
        let max_rounds = req
            .max_rounds
            .unwrap_or(self.config.proposals.default_max_rounds)
            .max(1);
        let created_at = req.created_at.unwrap_or_else(|| fmt_ts(now_utc()));

        let votes = vec![ProposalVote {
            agent_id: req.author.clone(),
            stance: "agree".to_string(),
            note: Some("author".to_string()),
            ts: created_at.clone(),
        }];

        let scope_json = serde_json::to_string(&norm_scope)
            .map_err(|e| AppError::Internal(anyhow::anyhow!(e)))?;
        let doc_refs_json =
            serde_json::to_string(&doc_refs).map_err(|e| AppError::Internal(anyhow::anyhow!(e)))?;
        let votes_json =
            serde_json::to_string(&votes).map_err(|e| AppError::Internal(anyhow::anyhow!(e)))?;

        self.conn.execute(
            r#"
            INSERT INTO proposals (id, key, title, body, author, thread_id, scope_json, doc_refs_json, votes_json, round, max_rounds, status, durable, created_at, updated_at)
            VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, 1, ?10, 'open', ?11, ?12, ?12)
            "#,
            params![
                id,
                req.key,
                title,
                body,
                req.author,
                thread_id,
                scope_json,
                doc_refs_json,
                votes_json,
                max_rounds,
                if req.durable { 1 } else { 0 },
                created_at
            ],
        )?;

        self.append_event(
            &req.author,
            "proposal.created",
            Some(&id),
            &serde_json::json!({ "title": title, "key": req.key, "thread_id": thread_id }),
        )?;

        // Open the discussion thread with a targeted request message.
        let _ = self.send_message(MessageSendRequest {
            from: req.author.clone(),
            to: vec!["#all".to_string()],
            kind: "request".to_string(),
            body: format!("Proposal `{id}`: {title} — {body}"),
            refs: norm_scope.clone(),
            thread_id: Some(thread_id.clone()),
            reply_to: None,
            allow_secret_like: true,
            allow_unknown_recipient: true,
            ..Default::default()
        });

        Ok(Proposal {
            id,
            key: req.key,
            title,
            body,
            author: req.author,
            thread_id,
            scope: norm_scope,
            doc_refs,
            votes,
            round: 1,
            max_rounds,
            status: "open".to_string(),
            durable: req.durable,
            durable_path: None,
            created_at: created_at.clone(),
            updated_at: created_at,
        })
    }

    pub fn vote_proposal(
        &self,
        req: ProposalVoteRequest,
        repo_root: Option<&Path>,
    ) -> Result<ProposalVoteOutcome, AppError> {
        // Agents reach for everyday words; map them onto the three stances.
        let stance = match req.stance.trim().to_ascii_lowercase().as_str() {
            "yes" | "approve" | "accept" | "support" | "ok" | "+1" => "agree".to_string(),
            "disagree" | "reject" | "no" | "oppose" | "against" | "-1" => "object".to_string(),
            "amend" | "alternative" | "counterproposal" => "counter".to_string(),
            other => other.to_string(),
        };
        if !matches!(stance.as_str(), "agree" | "counter" | "object") {
            return Err(AppError::InvalidInput(format!(
                "invalid stance `{stance}`; expected `agree`, `counter`, or `object`"
            )));
        }

        let mut p = self.get_proposal(&req.proposal_id)?.ok_or_else(|| {
            AppError::InvalidInput(format!("proposal `{}` not found", req.proposal_id))
        })?;
        if p.status == "ratified" || p.status == "withdrawn" {
            return Err(AppError::InvalidInput(format!(
                "proposal `{}` is already `{}`",
                p.id, p.status
            )));
        }

        let note = guard_opt_text(
            "note",
            req.note,
            &self.config.security,
            req.allow_secret_like,
        )?;
        let now_str = fmt_ts(now_utc());

        if let Some(existing_vote) = p.votes.iter_mut().find(|v| v.agent_id == req.agent_id) {
            existing_vote.stance = stance.clone();
            existing_vote.note = note.clone();
            existing_vote.ts = now_str.clone();
        } else {
            p.votes.push(ProposalVote {
                agent_id: req.agent_id.clone(),
                stance: stance.clone(),
                note: note.clone(),
                ts: now_str.clone(),
            });
        }

        if stance == "counter" || stance == "object" {
            // The last round ends in escalation, not in a round past the limit.
            p.round = (p.round + 1).min(p.max_rounds.max(1));
        }

        let has_disagreement = p
            .votes
            .iter()
            .any(|v| v.stance == "counter" || v.stance == "object");

        let mut ratified_fact = None;
        if req.escalate || (has_disagreement && p.round >= p.max_rounds && !req.ratify) {
            p.status = "needs_human".to_string();
        } else if req.ratify && stance == "agree" && !req.escalate {
            p.status = "ratified".to_string();
            if let Some(ref key) = p.key {
                // Preserve the ratified proposal specification rather than overwriting it with a voter note.
                let statement = format!("{}: {}", p.title, p.body);
                let fact = self.record_fact(
                    FactRecordRequest {
                        id: None,
                        key: key.clone(),
                        statement,
                        scope: p.scope.clone(),
                        evidence: Some(FactEvidence {
                            kind: "decision".to_string(),
                            command: None,
                            commit: None,
                            passed: Some(true),
                        }),
                        doc_refs: p.doc_refs.clone(),
                        pinned: false,
                        author: req.agent_id.clone(),
                        durable: p.durable,
                        created_at: None,
                        allow_secret_like: true,
                    },
                    repo_root,
                )?;
                ratified_fact = Some(fact);
            }
        }

        p.updated_at = now_str.clone();
        let votes_json =
            serde_json::to_string(&p.votes).map_err(|e| AppError::Internal(anyhow::anyhow!(e)))?;
        self.conn.execute(
            "UPDATE proposals SET votes_json = ?2, round = ?3, status = ?4, updated_at = ?5 WHERE id = ?1",
            params![p.id, votes_json, p.round, p.status, p.updated_at],
        )?;

        let msg_kind = match stance.as_str() {
            "agree" => "info",
            "counter" => "question",
            _ => "warning",
        };
        let _ = self.send_message(MessageSendRequest {
            from: req.agent_id.clone(),
            to: vec!["#all".to_string()],
            kind: msg_kind.to_string(),
            body: format!(
                "[Proposal {} | {} | round {}/{} -> {}] {}",
                p.id,
                stance,
                p.round,
                p.max_rounds,
                p.status,
                note.as_deref().unwrap_or(&p.title)
            ),
            refs: vec![p.id.clone()],
            thread_id: Some(p.thread_id.clone()),
            reply_to: None,
            allow_secret_like: true,
            allow_unknown_recipient: true,
            ..Default::default()
        });

        let ev_type = if p.status == "needs_human" {
            "proposal.escalated"
        } else if p.status == "ratified" {
            "proposal.ratified"
        } else {
            "proposal.voted"
        };
        self.append_event(
            &req.agent_id,
            ev_type,
            Some(&p.id),
            &serde_json::json!({ "stance": stance, "round": p.round, "status": p.status }),
        )?;

        let active_leads: Vec<String> = self
            .list_sessions(false)?
            .into_iter()
            .filter(|s| s.status == "active" && s.parent_agent_id.is_none())
            .map(|s| s.agent_id)
            .collect();
        let known_workers: BTreeSet<String> = self
            .list_sessions(true)?
            .into_iter()
            .filter(|s| s.parent_agent_id.is_some())
            .map(|s| s.agent_id)
            .collect();
        let all_active_agreed = active_leads.iter().all(|id| {
            p.votes
                .iter()
                .any(|v| v.agent_id == *id && v.stance == "agree")
        });
        let agree_count = p
            .votes
            .iter()
            .filter(|v| v.stance == "agree" && !known_workers.contains(&v.agent_id))
            .count();
        let quorum_reached = p.status == "open"
            && !has_disagreement
            && all_active_agreed
            && (if active_leads.is_empty() {
                agree_count >= 2
            } else {
                agree_count >= active_leads.len() && (active_leads.len() >= 2 || agree_count >= 2)
            });
        let hint = if quorum_reached {
            Some(format!(
                "All active peers ({agree_count} agree) support `{}` — re-run with `ratify=true` / `--ratify` to finalize it.",
                p.id
            ))
        } else {
            None
        };

        Ok(ProposalVoteOutcome {
            proposal: p,
            ratified_fact,
            quorum_reached,
            hint,
        })
    }

    pub fn upsert_ingested_proposal(&self, p: &Proposal) -> Result<(), AppError> {
        let scope_json =
            serde_json::to_string(&p.scope).map_err(|e| AppError::Internal(anyhow::anyhow!(e)))?;
        let doc_refs_json = serde_json::to_string(&p.doc_refs)
            .map_err(|e| AppError::Internal(anyhow::anyhow!(e)))?;
        let votes_json =
            serde_json::to_string(&p.votes).map_err(|e| AppError::Internal(anyhow::anyhow!(e)))?;

        self.conn.execute(
            r#"
            INSERT INTO proposals (id, key, title, body, author, thread_id, scope_json, doc_refs_json, votes_json, round, max_rounds, status, durable, created_at, updated_at)
            VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, 1, ?13, ?14)
            ON CONFLICT(id) DO UPDATE SET
              title = excluded.title,
              body = excluded.body,
              votes_json = excluded.votes_json,
              round = excluded.round,
              status = excluded.status,
              durable = 1,
              updated_at = excluded.updated_at
            "#,
            params![
                p.id,
                p.key,
                p.title,
                p.body,
                p.author,
                p.thread_id,
                scope_json,
                doc_refs_json,
                votes_json,
                p.round,
                p.max_rounds,
                p.status,
                p.created_at,
                p.updated_at
            ],
        )?;
        Ok(())
    }

    pub fn get_proposal(&self, id: &str) -> Result<Option<Proposal>, AppError> {
        self.conn
            .query_row(
                "SELECT id, key, title, body, author, thread_id, scope_json, doc_refs_json, votes_json, round, max_rounds, status, durable, created_at, updated_at FROM proposals WHERE id = ?1",
                params![id],
                row_to_proposal,
            )
            .optional()
            .map_err(AppError::from)
    }

    pub fn list_proposals(&self, open_only: bool) -> Result<Vec<Proposal>, AppError> {
        let sql = if open_only {
            "SELECT id, key, title, body, author, thread_id, scope_json, doc_refs_json, votes_json, round, max_rounds, status, durable, created_at, updated_at FROM proposals WHERE status IN ('open', 'needs_human') ORDER BY updated_at DESC"
        } else {
            "SELECT id, key, title, body, author, thread_id, scope_json, doc_refs_json, votes_json, round, max_rounds, status, durable, created_at, updated_at FROM proposals ORDER BY updated_at DESC"
        };
        let mut stmt = self.conn.prepare(sql)?;
        let rows = stmt
            .query_map([], row_to_proposal)?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    /// Blocks up to `timeout_secs` polling for new messages (in `thread_id` or addressed to `@agent_id`),
    /// proposal changes, matching claim releases (`watch_globs`), or incoming handoffs (`on_handoff`) past `since_seq`.
    #[allow(clippy::too_many_arguments)]
    pub fn poll_activity_once(
        &self,
        agent_id: &str,
        thread_id: Option<&str>,
        since_seq: i64,
        norm_watch: &[String],
        on_handoff: bool,
    ) -> Result<WaitPollStep, AppError> {
        if !norm_watch.is_empty() {
            let _ = self.sweep_leases(now_utc());
        }
        let messages = if let Some(tid) = thread_id {
            self.list_messages_in_thread(tid, since_seq)?
                .into_iter()
                .filter(|m| m.from != agent_id)
                .collect::<Vec<_>>()
        } else {
            self.list_messages_since(since_seq)?
                .into_iter()
                .filter(|m| {
                    m.from != agent_id
                        && m.to.iter().any(|t| {
                            t == "#all"
                                || t.starts_with('#')
                                || t == &format!("@{agent_id}")
                                || t == agent_id
                        })
                })
                .collect::<Vec<_>>()
        };

        let proposals = if let Some(tid) = thread_id {
            self.list_proposals(false)?
                .into_iter()
                .filter(|p| p.thread_id == tid)
                .collect()
        } else {
            self.list_proposals(true)?
        };

        let latest_seq = self.latest_seq()?;
        let proposal_changed =
            latest_seq > since_seq && self.has_proposal_event_since(since_seq)?;
        let released_claims = if !norm_watch.is_empty() && latest_seq > since_seq {
            self.matching_claim_releases_since(since_seq, norm_watch)?
        } else {
            Vec::new()
        };
        let handoffs = if on_handoff && latest_seq > since_seq {
            self.matching_handoffs_since(since_seq, agent_id)?
        } else {
            Vec::new()
        };
        let upgrade_notice = self.upgrade_notice_for_current_build()?;
        let upgraded_since = latest_seq > since_seq
            && upgrade_notice.is_some()
            && self.has_upgrade_event_since(since_seq)?;

        if !messages.is_empty()
            || proposal_changed
            || !released_claims.is_empty()
            || !handoffs.is_empty()
            || upgraded_since
        {
            return Ok(WaitPollStep {
                ready: Some(WaitResult {
                    woke_up: true,
                    timed_out: false,
                    since_seq,
                    latest_seq,
                    messages,
                    proposals: proposals.clone(),
                    released_claims,
                    handoffs,
                    upgrade_notice: upgrade_notice.clone(),
                }),
                latest_seq,
                proposals,
                upgrade_notice,
            });
        }

        Ok(WaitPollStep {
            ready: None,
            latest_seq,
            proposals,
            upgrade_notice,
        })
    }

    #[allow(clippy::too_many_arguments)]
    pub fn wait_for_activity(
        &self,
        agent_id: &str,
        thread_id: Option<&str>,
        since_seq: i64,
        timeout_secs: u64,
        watch_globs: &[String],
        on_handoff: bool,
        repo_root: Option<&Path>,
    ) -> Result<WaitResult, AppError> {
        let mut norm_watch = Vec::with_capacity(watch_globs.len());
        for g in watch_globs {
            norm_watch.push(normalize_claim_target(g, repo_root)?);
        }

        let deadline =
            std::time::Instant::now() + std::time::Duration::from_secs(timeout_secs.max(1));
        loop {
            let step =
                self.poll_activity_once(agent_id, thread_id, since_seq, &norm_watch, on_handoff)?;
            if let Some(res) = step.ready {
                return Ok(res);
            }

            if std::time::Instant::now() >= deadline {
                return Ok(WaitResult {
                    woke_up: false,
                    timed_out: true,
                    since_seq,
                    latest_seq: step.latest_seq,
                    messages: Vec::new(),
                    proposals: step.proposals,
                    released_claims: Vec::new(),
                    handoffs: Vec::new(),
                    upgrade_notice: step.upgrade_notice,
                });
            }

            std::thread::sleep(std::time::Duration::from_millis(150));
        }
    }

    /// Branch switches recorded for `agent_id`'s session after `since_seq`, oldest first,
    /// as `(from, to)` pairs.
    pub fn branch_changes_since(
        &self,
        agent_id: &str,
        since_seq: i64,
    ) -> Result<Vec<BranchChange>, AppError> {
        let mut stmt = self.conn.prepare(
            "SELECT payload FROM events WHERE seq > ?1 AND actor = ?2 AND type = 'session.branch_changed' ORDER BY seq ASC",
        )?;
        let payloads: Vec<String> = stmt
            .query_map(params![since_seq, agent_id], |row| row.get(0))?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(payloads
            .iter()
            .filter_map(|p| serde_json::from_str::<serde_json::Value>(p).ok())
            .map(|v| {
                let field = |k: &str| v.get(k).and_then(|x| x.as_str()).map(str::to_string);
                (field("from"), field("to"))
            })
            .collect())
    }

    fn matching_claim_releases_since(
        &self,
        since_seq: i64,
        watch_globs: &[String],
    ) -> Result<Vec<String>, AppError> {
        let mut stmt = self.conn.prepare(
            "SELECT payload FROM events WHERE seq > ?1 AND type IN ('claim.released', 'claim.expired', 'claim.stolen', 'claim.partially_stolen', 'resource.slot_available') ORDER BY seq ASC",
        )?;
        let payloads: Vec<String> = stmt
            .query_map(params![since_seq], |row| row.get(0))?
            .collect::<Result<Vec<_>, _>>()?;
        let mut out = BTreeSet::new();
        for p in payloads {
            if let Ok(val) = serde_json::from_str::<serde_json::Value>(&p) {
                if let Some(arr) = val.get("globs").and_then(|v| v.as_array()) {
                    for g in arr.iter().filter_map(|x| x.as_str()) {
                        if watch_globs.iter().any(|w| globs_overlap(g, w)) {
                            out.insert(g.to_string());
                        }
                    }
                }
            }
        }
        Ok(out.into_iter().collect())
    }

    /// Returns `(agent_id, globs, lease_expires_at)` for `claim.expired` events recorded after `since_seq`.
    pub fn expired_claims_since(
        &self,
        since_seq: i64,
    ) -> Result<Vec<(String, Vec<String>, String)>, AppError> {
        let mut stmt = self.conn.prepare(
            "SELECT payload FROM events WHERE seq > ?1 AND type = 'claim.expired' ORDER BY seq ASC",
        )?;
        let payloads: Vec<String> = stmt
            .query_map(params![since_seq], |row| row.get(0))?
            .collect::<Result<Vec<_>, _>>()?;
        let mut out = Vec::new();
        for p in payloads {
            if let Ok(val) = serde_json::from_str::<serde_json::Value>(&p) {
                let Some(agent_id) = val.get("agent_id").and_then(|v| v.as_str()) else {
                    continue;
                };
                let globs: Vec<String> = val
                    .get("globs")
                    .and_then(|v| v.as_array())
                    .map(|arr| {
                        arr.iter()
                            .filter_map(|x| x.as_str().map(str::to_string))
                            .collect()
                    })
                    .unwrap_or_default();
                let exp = val
                    .get("lease_expires_at")
                    .and_then(|v| v.as_str())
                    .unwrap_or("-")
                    .to_string();
                out.push((agent_id.to_string(), globs, exp));
            }
        }
        Ok(out)
    }

    /// Returns lost claims for `agent_id` (`expired`, `stolen`, or externally `released`)
    /// that have not yet been surfaced in an acknowledged brief (`loss_reported_at IS NULL`),
    /// along with a display timestamp for when the claim ended.
    pub fn list_unreported_lost_claims_for_agent(
        &self,
        agent_id: &str,
    ) -> Result<Vec<(Claim, String)>, AppError> {
        let now = now_utc();
        let cutoff_24h = fmt_ts(now - Duration::seconds(86400));
        let mut stmt = self.conn.prepare(
            "SELECT id, agent_id, worktree, globs_json, exclusions_json, mode, capacity, intent, \
             status, ttl_seconds, created_at, lease_expires_at, held_by, ended_at \
             FROM claims \
             WHERE agent_id = ?1 \
               AND loss_reported_at IS NULL \
               AND (status IN ('expired', 'stolen') OR (status = 'released' AND COALESCE(ended_by, '') != ?1)) \
               AND COALESCE(ended_at, CASE WHEN created_at >= ?2 THEN created_at ELSE lease_expires_at END) >= ?2 \
             ORDER BY created_at DESC",
        )?;
        let rows = stmt
            .query_map(params![agent_id, cutoff_24h], |row| {
                let globs_json: String = row.get(3)?;
                let exclusions_json: String = row.get(4)?;
                let cap_opt: Option<i64> = row.get(6)?;
                let created_at: String = row.get(10)?;
                let lease_expires_at: String = row.get(11)?;
                let ended_at: Option<String> = row.get(13)?;
                let display_ended = ended_at.unwrap_or_else(|| lease_expires_at.clone());
                let globs: Vec<String> = serde_json::from_str(&globs_json).unwrap_or_default();
                let exclusions: Vec<String> =
                    serde_json::from_str(&exclusions_json).unwrap_or_default();
                Ok((
                    Claim {
                        id: row.get(0)?,
                        agent_id: row.get(1)?,
                        worktree: row.get(2)?,
                        globs,
                        exclusions,
                        mode: row.get(5)?,
                        capacity: cap_opt.and_then(|v| u32::try_from(v).ok()),
                        intent: row.get(7)?,
                        held_by: row.get(12)?,
                        status: row.get(8)?,
                        ttl_seconds: row.get(9)?,
                        created_at,
                        lease_expires_at,
                    },
                    display_ended,
                ))
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    pub fn mark_claim_losses_reported(&self, claim_ids: &[String]) -> Result<(), AppError> {
        if claim_ids.is_empty() {
            return Ok(());
        }
        let now_str = fmt_ts(now_utc());
        for cid in claim_ids {
            self.conn.execute(
                "UPDATE claims SET loss_reported_at = ?2 WHERE id = ?1 AND loss_reported_at IS NULL",
                params![cid, now_str],
            )?;
        }
        Ok(())
    }

    fn notify_previous_holders_of_ended_claims(
        &self,
        new_holder: &str,
        new_globs: &[String],
        new_intent: Option<&str>,
        stolen_ids: &[String],
        live_owners: &[String],
        now: DateTime<Utc>,
    ) -> Result<(), AppError> {
        let default_ttl = self.config.leases.claim_ttl_seconds.max(1);
        let cutoff_recent = fmt_ts(now - Duration::seconds(86400));
        let mut stmt = self.conn.prepare(
            "SELECT id, agent_id, globs_json, exclusions_json, ttl_seconds, created_at, lease_expires_at, ended_at \
             FROM claims \
             WHERE agent_id != ?1 \
               AND (status IN ('expired', 'stolen') \
                    OR (status = 'released' AND COALESCE(ended_by, '') != agent_id)) \
               AND takeover_notified_at IS NULL \
               AND COALESCE(ended_at, CASE WHEN created_at >= ?2 THEN created_at ELSE lease_expires_at END) >= ?2",
        )?;
        let rows = stmt
            .query_map(params![new_holder, cutoff_recent], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?,
                    row.get::<_, Option<i64>>(4)?,
                    row.get::<_, String>(5)?,
                    row.get::<_, String>(6)?,
                    row.get::<_, Option<String>>(7)?,
                ))
            })?
            .collect::<Result<Vec<_>, _>>()?;

        let stolen_set: std::collections::HashSet<&str> =
            stolen_ids.iter().map(String::as_str).collect();
        let mut by_owner: std::collections::BTreeMap<String, Vec<String>> =
            std::collections::BTreeMap::new();
        let mut notified_ids: Vec<String> = Vec::new();

        for (cid, owner, globs_json, excl_json, ttl_opt, created_at, lease_exp, ended_opt) in rows {
            if stolen_set.contains(cid.as_str()) {
                continue;
            }
            // An owner who holds the paths again has already been told about the overlap;
            // "your ended claim was claimed" would read as if they had lost them.
            if live_owners.contains(&owner) {
                continue;
            }
            let window_secs = ttl_opt.unwrap_or(default_ttl).max(1800);
            let within_ttl = if let Some(ref ended_s) = ended_opt {
                parse_ts(ended_s)
                    .map(|ts| now <= ts + Duration::seconds(window_secs))
                    .unwrap_or(true)
            } else {
                parse_ts(&lease_exp)
                    .map(|ts| now <= ts + Duration::seconds(window_secs))
                    .unwrap_or_else(|_| false)
                    || parse_ts(&created_at)
                        .map(|ts| now <= ts + Duration::seconds(window_secs))
                        .unwrap_or(false)
            };
            if !within_ttl {
                continue;
            }
            let globs: Vec<String> = serde_json::from_str(&globs_json).unwrap_or_default();
            let excl: Vec<String> = serde_json::from_str(&excl_json).unwrap_or_default();
            let overlaps = globs_overlap_with_exclusions(&globs, &excl, new_globs, &[]);
            if overlaps.is_empty() {
                continue;
            }
            notified_ids.push(cid);
            by_owner.entry(owner).or_default().extend(overlaps);
        }

        if notified_ids.is_empty() {
            return Ok(());
        }
        let now_str = fmt_ts(now);
        for cid in &notified_ids {
            self.conn.execute(
                "UPDATE claims SET takeover_notified_at = ?2 WHERE id = ?1",
                params![cid, now_str],
            )?;
        }
        let intent_note = new_intent
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|i| format!(" (intent: {i})"))
            .unwrap_or_default();
        for (prev_owner, mut globs) in by_owner {
            globs.sort();
            globs.dedup();
            let _ = self.send_message(MessageSendRequest {
                from: new_holder.to_string(),
                to: vec![format!("@{prev_owner}")],
                kind: "warning".to_string(),
                body: format!(
                    "Your ended claim on [{}] was claimed by `{new_holder}`{intent_note}.",
                    globs.join(", "),
                ),
                refs: globs,
                thread_id: None,
                reply_to: None,
                allow_secret_like: true,
                allow_unknown_recipient: true,
                ..Default::default()
            });
        }
        Ok(())
    }

    fn matching_handoffs_since(
        &self,
        since_seq: i64,
        agent_id: &str,
    ) -> Result<Vec<Handoff>, AppError> {
        let mut stmt = self.conn.prepare(
            "SELECT entity_id FROM events WHERE seq > ?1 AND type = 'handoff.created' AND actor != ?2 ORDER BY seq ASC",
        )?;
        let ids: Vec<String> = stmt
            .query_map(params![since_seq, agent_id], |row| row.get(0))?
            .collect::<Result<Vec<_>, _>>()?;
        let mut out = Vec::new();
        for hid in ids {
            if let Some(h) = self.get_handoff(&hid)? {
                let directed = h
                    .to
                    .as_deref()
                    .is_none_or(|t| t == "#all" || t == agent_id || t == format!("@{agent_id}"));
                if directed && h.status == "pending" {
                    out.push(h);
                }
            }
        }
        Ok(out)
    }

    fn has_proposal_event_since(&self, since_seq: i64) -> Result<bool, AppError> {
        let count: i64 = self.conn.query_row(
            "SELECT COUNT(*) FROM events WHERE seq > ?1 AND type LIKE 'proposal.%'",
            params![since_seq],
            |row| row.get(0),
        )?;
        Ok(count > 0)
    }

    fn read_handoff_tuple(row: &rusqlite::Row<'_>) -> rusqlite::Result<RawHandoffRow> {
        Ok(RawHandoffRow {
            payload: row.get(0)?,
            status: row.get(1)?,
            durable: row.get::<_, i64>(2)? != 0,
            accepted_by: row.get(3)?,
            dismissed_by: row.get(4)?,
        })
    }

    fn decode_handoff_row(row: RawHandoffRow) -> Result<Handoff, AppError> {
        let mut h: Handoff = serde_json::from_str(&row.payload)
            .map_err(|e| AppError::Internal(anyhow::anyhow!(e)))?;
        h.status = row.status;
        h.durable = row.durable;
        h.accepted_by = row.accepted_by;
        if row.dismissed_by.is_some() {
            h.dismissed_by = row.dismissed_by;
        }
        Ok(h)
    }

    fn sanitize_recipient_id(raw: &str) -> Result<String, AppError> {
        let trimmed = raw.trim();
        let stripped = trimmed.trim_start_matches('@').trim();
        if stripped.is_empty() {
            return Err(AppError::InvalidInput(
                "recipient cannot be empty or `@` alone".into(),
            ));
        }
        if trimmed.starts_with('/')
            || stripped.contains('/')
            || stripped.contains('\\')
            || stripped.chars().any(char::is_whitespace)
        {
            return Err(AppError::InvalidInput(format!(
                "invalid recipient `{trimmed}`: placeholder or path-like ids are not allowed; pass a known agent id (see `parley status`)"
            )));
        }
        Ok(stripped.to_string())
    }

    fn closest_agent_ids(&self, target: &str, limit: usize) -> Result<Vec<String>, AppError> {
        let mut stmt = self
            .conn
            .prepare("SELECT agent_id FROM sessions ORDER BY last_seen_at DESC")?;
        let mut all = stmt
            .query_map([], |row| row.get::<_, String>(0))?
            .collect::<Result<Vec<_>, _>>()?;
        let needle = target.to_ascii_lowercase();
        all.sort_by_key(|aid| {
            let low = aid.to_ascii_lowercase();
            let contains = low.contains(&needle) || needle.contains(&low);
            let dist = Self::str_edit_distance(&needle, &low);
            (!contains, dist, low)
        });
        all.truncate(limit);
        Ok(all)
    }

    pub fn find_likely_successor(
        &self,
        old_agent_id: &str,
        now: DateTime<Utc>,
    ) -> Result<Option<(String, String)>, AppError> {
        let sessions = self.list_sessions(false)?;
        let live_ids: BTreeSet<String> = sessions
            .iter()
            .filter(|s| {
                s.agent_id != old_agent_id
                    && matches!(s.status.as_str(), "active" | "stale" | "blocked")
            })
            .map(|s| s.agent_id.clone())
            .collect();
        if live_ids.is_empty() {
            return Ok(None);
        }

        // 1. Explicit `--replaces <old_agent_id>` declaration wins first.
        if let Some(s) = sessions.iter().find(|s| {
            live_ids.contains(&s.agent_id) && s.replaces_agent_id.as_deref() == Some(old_agent_id)
        }) {
            return Ok(Some((
                s.agent_id.clone(),
                "declared replacement via `--replaces`".to_string(),
            )));
        }

        // 2. Live agent now holding a `lane:` or path claim overlapping `old_agent_id`'s latest claims.
        let mut old_claim_stmt = self.conn.prepare(
            "SELECT globs_json, exclusions_json FROM claims WHERE agent_id = ?1 ORDER BY created_at DESC LIMIT 10",
        )?;
        let old_claims: Vec<(Vec<String>, Vec<String>)> = old_claim_stmt
            .query_map(params![old_agent_id], |row| {
                let g: String = row.get(0)?;
                let e: String = row.get(1)?;
                Ok((
                    serde_json::from_str::<Vec<String>>(&g).unwrap_or_default(),
                    serde_json::from_str::<Vec<String>>(&e).unwrap_or_default(),
                ))
            })?
            .collect::<Result<Vec<_>, _>>()?;

        let mut old_lanes: Vec<String> = Vec::new();
        let mut old_all_globs: Vec<(Vec<String>, Vec<String>)> = Vec::new();
        for (globs, excls) in old_claims {
            for g in &globs {
                if g.starts_with("lane:") && !old_lanes.contains(g) {
                    old_lanes.push(g.clone());
                }
            }
            old_all_globs.push((globs, excls));
        }

        let live_claims = self.list_claims(false)?;
        // Check `lane:` claim overlap before arbitrary path overlap.
        if !old_lanes.is_empty() {
            for c in &live_claims {
                if !live_ids.contains(&c.agent_id) {
                    continue;
                }
                let matched_lanes: Vec<String> = c
                    .globs
                    .iter()
                    .filter(|g| {
                        g.starts_with("lane:") && old_lanes.iter().any(|og| globs_overlap(og, g))
                    })
                    .cloned()
                    .collect();
                if !matched_lanes.is_empty() {
                    return Ok(Some((
                        c.agent_id.clone(),
                        format!("now holds its lane claim(s) `{}`", matched_lanes.join(", ")),
                    )));
                }
            }
        }
        for c in &live_claims {
            if !live_ids.contains(&c.agent_id) {
                continue;
            }
            for (og, oe) in &old_all_globs {
                let overlap = globs_overlap_with_exclusions(og, oe, &c.globs, &c.exclusions);
                if !overlap.is_empty() {
                    return Ok(Some((
                        c.agent_id.clone(),
                        format!("now holds overlapping claim `{}`", overlap.join(", ")),
                    )));
                }
            }
        }

        // 3. Live agent owning open tasks in `old_agent_id`'s task/claim scope.
        let tasks = self.list_tasks(true)?;
        let mut old_scopes: Vec<String> = old_lanes;
        for (og, _) in &old_all_globs {
            for g in og {
                if !old_scopes.contains(g) {
                    old_scopes.push(g.clone());
                }
            }
        }
        for t in &tasks {
            let owned_by_old = t
                .owner
                .as_deref()
                .map(|o| o.trim().trim_start_matches('@') == old_agent_id)
                .unwrap_or(false);
            if owned_by_old {
                for s in &t.scope {
                    if !old_scopes.contains(s) {
                        old_scopes.push(s.clone());
                    }
                }
            }
        }
        if !old_scopes.is_empty() {
            for t in &tasks {
                if matches!(t.status.as_str(), "done" | "cancelled") {
                    continue;
                }
                let Some(owner) = t.owner.as_deref().map(|o| o.trim().trim_start_matches('@'))
                else {
                    continue;
                };
                if !live_ids.contains(owner) {
                    continue;
                }
                if t.scope
                    .iter()
                    .any(|s| old_scopes.iter().any(|os| globs_overlap(os, s)))
                {
                    return Ok(Some((
                        owner.to_string(),
                        format!("now owns open task `{}` in its scope", t.id),
                    )));
                }
            }
        }
        let _ = now;
        Ok(None)
    }

    pub fn replace_agent(
        &self,
        new_agent_id: &str,
        old_agent_id: &str,
    ) -> Result<ReplaceResult, AppError> {
        let old = Self::sanitize_recipient_id(old_agent_id)?;
        if old == new_agent_id {
            return Err(AppError::InvalidInput(format!(
                "`--replaces` agent `{old}` cannot be the same as caller `{new_agent_id}`"
            )));
        }
        let now_str = fmt_ts(now_utc());
        self.conn.execute(
            "UPDATE sessions SET replaces_agent_id = ?2 WHERE agent_id = ?1",
            params![new_agent_id, old],
        )?;

        let mut task_stmt = self.conn.prepare(
            "SELECT id, owner FROM tasks WHERE status NOT IN ('done', 'cancelled') AND owner IS NOT NULL",
        )?;
        let task_ids: Vec<String> = task_stmt
            .query_map([], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })?
            .collect::<Result<Vec<_>, _>>()?
            .into_iter()
            .filter(|(_, owner)| owner.trim().trim_start_matches('@') == old)
            .map(|(id, _)| id)
            .collect();
        let mut reassigned_tasks = 0usize;
        for tid in &task_ids {
            reassigned_tasks += self.conn.execute(
                "UPDATE tasks SET owner = ?2, updated_at = ?3 WHERE id = ?1",
                params![tid, new_agent_id, now_str],
            )?;
        }

        let mut h_stmt = self.conn.prepare(
            "SELECT payload_json, status, durable, accepted_by, dismissed_by
             FROM handoffs
             WHERE status = 'pending' AND recipient IS NOT NULL",
        )?;
        let h_rows = h_stmt
            .query_map([], Self::read_handoff_tuple)?
            .collect::<Result<Vec<_>, _>>()?;
        let mut reassigned_handoffs = 0usize;
        for raw in h_rows {
            let mut h = Self::decode_handoff_row(raw)?;
            if h.to.as_deref().map(|t| t.trim().trim_start_matches('@')) == Some(old.as_str()) {
                h.to = Some(new_agent_id.to_string());
                let payload_json = serde_json::to_string(&h)
                    .map_err(|e| AppError::Internal(anyhow::anyhow!(e)))?;
                reassigned_handoffs += self.conn.execute(
                    "UPDATE handoffs SET recipient = ?2, payload_json = ?3 WHERE id = ?1",
                    params![h.id, new_agent_id, payload_json],
                )?;
            }
        }

        self.append_event(
            new_agent_id,
            "session.replaces",
            Some(&old),
            &serde_json::json!({
                "old_agent_id": old,
                "new_agent_id": new_agent_id,
                "reassigned_tasks": reassigned_tasks,
                "reassigned_handoffs": reassigned_handoffs,
            }),
        )?;

        Ok(ReplaceResult {
            old_agent_id: old,
            new_agent_id: new_agent_id.to_string(),
            reassigned_tasks,
            reassigned_handoffs,
        })
    }

    fn validate_recipient_agent(
        &self,
        raw: &str,
        allow_unknown: bool,
        now: DateTime<Utc>,
    ) -> Result<(String, Vec<String>), AppError> {
        let agent_id = Self::sanitize_recipient_id(raw)?;
        #[allow(clippy::type_complexity)]
        let known: Option<(String, String, Option<String>, Option<String>, Option<String>, String)> = self
            .conn
            .query_row(
                "SELECT status, lease_expires_at, blocked_reason, stop_reason, stopped_at, last_seen_at FROM sessions WHERE agent_id = ?1 LIMIT 1",
                params![agent_id],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?, row.get(5)?)),
            )
            .optional()?;
        let mut warnings = Vec::new();
        match known {
            None => {
                if !allow_unknown {
                    let suggestions = self.closest_agent_ids(&agent_id, 3)?;
                    let hint = if suggestions.is_empty() {
                        "no sessions have joined this store yet".to_string()
                    } else {
                        format!(
                            "closest known agent(s): {}",
                            suggestions
                                .iter()
                                .map(|s| format!("`{s}`"))
                                .collect::<Vec<_>>()
                                .join(", ")
                        )
                    };
                    return Err(AppError::InvalidInput(format!(
                        "unknown recipient `{agent_id}`; {hint}. Pass `--allow-unknown-recipient` if the agent is planned"
                    )));
                }
                warnings.push(format!(
                    "recipient `@{agent_id}` matches no known session in this store"
                ));
            }
            Some((
                raw_status,
                lease_exp,
                blocked_reason,
                stop_reason,
                stopped_at,
                last_seen_at,
            )) => {
                let eff = self.effective_status(&raw_status, &lease_exp, now);
                let successor_note =
                    if matches!(eff.as_str(), "stopped" | "left" | "expired" | "stale") {
                        self.find_likely_successor(&agent_id, now)?
                            .map(|(succ, why)| format!("; likely successor: @{succ} ({why})"))
                            .unwrap_or_default()
                    } else {
                        String::new()
                    };
                if raw_status == "active" && matches!(eff.as_str(), "stale" | "expired") {
                    let age = format_relative_age(&lease_exp, now);
                    warnings.push(format!(
                        "recipient `@{agent_id}` lease has expired ({age}, effective status `{eff}`, un-swept){successor_note}"
                    ));
                } else if eff == "stopped" {
                    let anchor = stopped_at.as_deref().unwrap_or(&last_seen_at);
                    let age = format_relative_age(anchor, now);
                    let reason_note = stop_reason
                        .as_deref()
                        .or(blocked_reason.as_deref())
                        .map(|r| format!(" ({r})"))
                        .unwrap_or_default();
                    warnings.push(format!(
                        "recipient `@{agent_id}` stopped {age}{reason_note}{successor_note}"
                    ));
                } else if matches!(eff.as_str(), "away" | "blocked") {
                    let reason_note = blocked_reason
                        .as_deref()
                        .map(|r| format!(" ({r})"))
                        .unwrap_or_default();
                    warnings.push(format!(
                        "recipient `@{agent_id}` is currently `{eff}`{reason_note}"
                    ));
                } else if matches!(eff.as_str(), "expired" | "left") {
                    let anchor = if eff == "expired" {
                        &lease_exp
                    } else {
                        &last_seen_at
                    };
                    let age = format_relative_age(anchor, now);
                    let reason_note = blocked_reason
                        .as_deref()
                        .map(|r| format!(" ({r})"))
                        .unwrap_or_default();
                    warnings.push(format!(
                        "recipient `@{agent_id}` is `{eff}` ({age}){reason_note}{successor_note}"
                    ));
                }
            }
        }
        Ok((agent_id, warnings))
    }

    pub fn list_stopped_peer_summaries(
        &self,
        now: DateTime<Utc>,
    ) -> Result<Vec<StoppedPeerSummary>, AppError> {
        let mut stmt = self.conn.prepare(
            "SELECT agent_id, COALESCE(stopped_at, last_seen_at), COALESCE(stop_reason, summary)
             FROM sessions
             WHERE status = 'stopped'
             ORDER BY COALESCE(stopped_at, last_seen_at) DESC",
        )?;
        let rows = stmt
            .query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, Option<String>>(2)?,
                ))
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows
            .into_iter()
            .map(|(agent_id, stopped_at, reason)| {
                let age = format_relative_age(&stopped_at, now);
                StoppedPeerSummary {
                    agent_id,
                    stopped_at,
                    reason,
                    age,
                }
            })
            .collect())
    }

    pub fn list_orphaned_handoffs(
        &self,
        now: DateTime<Utc>,
    ) -> Result<Vec<OrphanHandoffSummary>, AppError> {
        let sessions = self.list_sessions(true)?;
        let mut status_by_agent: BTreeMap<String, String> = BTreeMap::new();
        for mut s in sessions {
            s.status = self.effective_status(&s.status, &s.lease_expires_at, now);
            status_by_agent.insert(s.agent_id, s.status);
        }
        let mut out = Vec::new();
        for h in self.list_handoffs(false)? {
            let Some(raw_to) = h.to.as_deref() else {
                continue;
            };
            let to = raw_to.trim().trim_start_matches('@');
            if to.is_empty() || to == "#all" {
                continue;
            }
            let st = status_by_agent
                .get(to)
                .map(String::as_str)
                .unwrap_or("unknown");
            if matches!(st, "stopped" | "expired" | "unknown") {
                out.push(OrphanHandoffSummary {
                    id: h.id,
                    from: h.from,
                    to: to.to_string(),
                    recipient_status: st.to_string(),
                    summary: h.summary,
                    task_id: h.task_id,
                });
            }
        }
        Ok(out)
    }

    pub fn list_orphaned_requests(
        &self,
        now: DateTime<Utc>,
    ) -> Result<Vec<OrphanRequestSummary>, AppError> {
        let sessions = self.list_sessions(true)?;
        let mut status_by_agent: BTreeMap<String, String> = BTreeMap::new();
        for mut s in sessions {
            s.status = self.effective_status(&s.status, &s.lease_expires_at, now);
            status_by_agent.insert(s.agent_id, s.status);
        }
        let mut out = Vec::new();
        for m in self.list_open_questions(None)? {
            if m.from == "system" {
                continue;
            }
            let direct_targets: Vec<String> =
                m.to.iter()
                    .filter(|t| !t.starts_with('#'))
                    .map(|t| t.trim().trim_start_matches('@').to_string())
                    .filter(|t| !t.is_empty())
                    .collect();
            if direct_targets.is_empty() {
                continue;
            }
            let has_live_target = direct_targets.iter().any(|t| {
                status_by_agent.get(t).is_some_and(|st| {
                    matches!(st.as_str(), "active" | "stale" | "away" | "blocked")
                })
            });
            if has_live_target {
                continue;
            }
            let worst_status = direct_targets
                .iter()
                .filter_map(|t| {
                    status_by_agent
                        .get(t)
                        .map(String::as_str)
                        .or(Some("unknown"))
                })
                .find(|st| matches!(*st, "stopped" | "expired" | "unknown"))
                .unwrap_or("unknown");
            let single_line = m.body.replace('\n', " ");
            let preview: String = single_line.chars().take(120).collect();
            let body_preview = if single_line.chars().count() > 120 {
                format!("{preview}...")
            } else {
                preview
            };
            out.push(OrphanRequestSummary {
                seq: m.seq,
                from: m.from,
                to: m.to,
                recipient_status: worst_status.to_string(),
                body_preview,
                thread_id: m.thread_id,
            });
        }
        Ok(out)
    }

    pub fn stale_cursor_detail(
        &self,
        agent_id: &str,
        cursor: i64,
    ) -> Result<Option<String>, AppError> {
        let max_read: Option<i64> = self
            .conn
            .query_row(
                "SELECT MAX(seq) FROM message_reads WHERE agent_id = ?1",
                params![agent_id],
                |row| row.get(0),
            )
            .optional()?
            .flatten();
        if let Some(mr) = max_read.filter(|&s| s > cursor) {
            return Ok(Some(format!(
                "read cursor is at seq {cursor}, behind already-read/replied message #{mr}; run `parley brief --ack` to advance it"
            )));
        }
        let max_write: Option<i64> = self
            .conn
            .query_row(
                "SELECT MAX(seq) FROM events WHERE actor = ?1",
                params![agent_id],
                |row| row.get(0),
            )
            .optional()?
            .flatten();
        if let Some(mw) = max_write.filter(|&s| s > cursor) {
            let unread_before_write: i64 = self.conn.query_row(
                "SELECT COUNT(*) FROM messages WHERE seq > ?1 AND seq <= ?2 AND sender != ?3 AND corrected_by IS NULL AND retracted_by IS NULL",
                params![cursor, mw, agent_id],
                |row| row.get(0),
            )?;
            if unread_before_write >= 3 {
                return Ok(Some(format!(
                    "read cursor has been stuck at seq {cursor} while you posted up to seq {mw} ({unread_before_write} earlier message(s) remain un-acked); pass `--ack` on `parley brief`"
                )));
            }
        }
        Ok(None)
    }

    pub fn list_orphan_pending_handoffs(&self) -> Result<Vec<Handoff>, AppError> {
        let mut stmt = self.conn.prepare(
            "SELECT h.payload_json, h.status, h.durable, h.accepted_by, h.dismissed_by
             FROM handoffs h
             WHERE h.status = 'pending'
               AND h.recipient IS NOT NULL
               AND TRIM(h.recipient) != ''
               AND TRIM(h.recipient) != '#all'
               AND LTRIM(TRIM(h.recipient), '@') NOT IN (SELECT agent_id FROM sessions)
             ORDER BY h.created_at ASC",
        )?;
        let rows = stmt
            .query_map([], Self::read_handoff_tuple)?
            .collect::<Result<Vec<_>, _>>()?;
        rows.into_iter().map(Self::decode_handoff_row).collect()
    }

    fn normalize_recipient_key(to: Option<&str>) -> Option<String> {
        to.map(|t| t.trim().trim_start_matches('@').to_string())
            .filter(|t| !t.is_empty())
    }

    fn str_edit_distance(a: &str, b: &str) -> usize {
        let a_chars: Vec<char> = a.chars().collect();
        let b_chars: Vec<char> = b.chars().collect();
        let mut prev: Vec<usize> = (0..=b_chars.len()).collect();
        let mut curr = vec![0; b_chars.len() + 1];
        for (i, ac) in a_chars.iter().enumerate() {
            curr[0] = i + 1;
            for (j, bc) in b_chars.iter().enumerate() {
                let cost = usize::from(ac != bc);
                curr[j + 1] = (prev[j + 1] + 1).min(curr[j] + 1).min(prev[j] + cost);
            }
            std::mem::swap(&mut prev, &mut curr);
        }
        prev[b_chars.len()]
    }

    fn validate_handoff_task_id(&self, task_id: &str) -> Result<String, AppError> {
        let trimmed = task_id.trim();
        if trimmed.is_empty() {
            return Err(AppError::InvalidInput(
                "`--task` cannot be empty; omit `--task` or pass an existing task id".into(),
            ));
        }
        if self.get_task(trimmed)?.is_some() {
            return Ok(trimmed.to_string());
        }
        let tasks = self.list_tasks(true)?;
        if tasks.is_empty() {
            return Err(AppError::InvalidInput(format!(
                "unknown task `{trimmed}`; no tasks exist yet (create one with `parley task add --id ... --title ...`)"
            )));
        }
        let needle = trimmed.to_ascii_lowercase();
        let needle_tokens: Vec<&str> = needle
            .split(|c: char| !c.is_ascii_alphanumeric())
            .filter(|s| !s.is_empty())
            .collect();
        let best = tasks.iter().min_by_key(|t| {
            let id_low = t.id.to_ascii_lowercase();
            let title_low = t.title.to_ascii_lowercase();
            let exact_ci = id_low == needle;
            let contains =
                id_low.contains(&needle) || title_low.contains(&needle) || needle.contains(&id_low);
            let token_hits = needle_tokens
                .iter()
                .filter(|tok| title_low.contains(*tok) || id_low.contains(*tok))
                .count();
            let dist = Self::str_edit_distance(&needle, &id_low)
                .min(Self::str_edit_distance(&needle, &title_low));
            (!exact_ci, !contains, std::cmp::Reverse(token_hits), dist)
        });
        let suggestion = best
            .map(|t| format!("; closest match: `{}` ({})", t.id, t.title))
            .unwrap_or_default();
        Err(AppError::InvalidInput(format!(
            "unknown task `{trimmed}`{suggestion}. Pass a valid task id from `parley task list`"
        )))
    }

    pub fn create_handoff(
        &self,
        req: HandoffCreateRequest,
        repo_root: Option<&Path>,
    ) -> Result<Handoff, AppError> {
        let summary = guard_text(
            "summary",
            req.summary.trim(),
            &self.config.security,
            req.allow_secret_like,
        )?;
        if summary.is_empty() {
            return Err(AppError::InvalidInput(
                "handoff `summary` cannot be empty".into(),
            ));
        }
        let mut norm_changed = Vec::with_capacity(req.changed_files.len());
        for f in &req.changed_files {
            norm_changed.push(normalize_repo_path(f, repo_root)?);
        }

        let mut remaining = Vec::with_capacity(req.remaining.len());
        for r in &req.remaining {
            remaining.push(guard_text(
                "remaining",
                r,
                &self.config.security,
                req.allow_secret_like,
            )?);
        }
        let mut risks = Vec::with_capacity(req.risks.len());
        for r in &req.risks {
            risks.push(guard_text(
                "risks",
                r,
                &self.config.security,
                req.allow_secret_like,
            )?);
        }

        let is_fresh = req.id.is_none();
        let task_id = match req.task_id {
            Some(tid) if is_fresh => Some(self.validate_handoff_task_id(&tid)?),
            other => other,
        };
        let mut warnings = Vec::new();
        let normalized_to = match req.to {
            Some(raw_to) => {
                if raw_to.trim() == "#all" {
                    Some("#all".to_string())
                } else if is_fresh {
                    let (canonical, warns) = self.validate_recipient_agent(
                        &raw_to,
                        req.allow_unknown_recipient,
                        now_utc(),
                    )?;
                    warnings.extend(warns);
                    Some(canonical)
                } else {
                    Self::sanitize_recipient_id(&raw_to).ok()
                }
            }
            None => None,
        };

        let id = req.id.unwrap_or_else(new_ulid);
        let created_at = req.created_at.unwrap_or_else(|| fmt_ts(now_utc()));

        if is_fresh {
            self.supersede_pending_handoffs(
                &req.from,
                task_id.as_deref(),
                normalized_to.as_deref(),
                req.durable,
                &id,
                req.supersedes.as_deref(),
            )?;
        }

        if is_fresh && normalized_to.is_none() {
            if let Some(ref tid) = task_id {
                warnings.push(format!(
                    "handoff created without `--to` for task `{tid}`; consider `parley task note {tid} \"...\"` for progress notes"
                ));
            } else {
                warnings.push(
                    "handoff created without `--to` (broadcast to all peers); pass `--to @agent` or use `parley brief --summary \"...\"` / `parley msg` for a status note".to_string(),
                );
            }
        }

        let mut handoff = Handoff {
            id: id.clone(),
            from: req.from.clone(),
            to: normalized_to,
            task_id,
            branch: req.branch.clone(),
            summary: summary.clone(),
            changed_files: norm_changed,
            verified: req.verified,
            remaining,
            risks,
            status: "pending".to_string(),
            durable: req.durable,
            durable_path: None,
            created_at: created_at.clone(),
            accepted_by: None,
            dismissed_by: None,
            warnings: Vec::new(),
        };

        let payload_json =
            serde_json::to_string(&handoff).map_err(|e| AppError::Internal(anyhow::anyhow!(e)))?;

        self.conn.execute(
            r#"
            INSERT INTO handoffs (id, sender, recipient, task_id, branch, summary, payload_json, status, durable, created_at, accepted_by, dismissed_by)
            VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, 'pending', ?8, ?9, NULL, NULL)
            ON CONFLICT(id) DO UPDATE SET
              summary = excluded.summary,
              payload_json = excluded.payload_json,
              durable = MAX(handoffs.durable, excluded.durable)
            "#,
            params![
                id,
                handoff.from,
                handoff.to,
                handoff.task_id,
                handoff.branch,
                handoff.summary,
                payload_json,
                if handoff.durable { 1 } else { 0 },
                created_at
            ],
        )?;

        self.append_event(
            &handoff.from,
            "handoff.created",
            Some(&id),
            &serde_json::json!({ "to": handoff.to, "task_id": handoff.task_id, "durable": handoff.durable }),
        )?;

        handoff.warnings = warnings;
        Ok(handoff)
    }

    pub fn amend_handoff(
        &self,
        req: HandoffAmendRequest,
        repo_root: Option<&Path>,
    ) -> Result<Handoff, AppError> {
        self.sweep_handoffs(now_utc())?;
        let mut h = self.get_handoff(&req.handoff_id)?.ok_or_else(|| {
            AppError::InvalidInput(format!("handoff `{}` not found", req.handoff_id))
        })?;
        if h.status != "pending" {
            return Err(AppError::InvalidInput(format!(
                "handoff `{}` is `{}` and cannot be amended (must be `pending`)",
                req.handoff_id, h.status
            )));
        }
        if h.from != req.agent_id {
            return Err(AppError::InvalidInput(format!(
                "only the sender `{}` may amend handoff `{}` (caller is `{}`)",
                h.from, req.handoff_id, req.agent_id
            )));
        }

        let mut extra_warnings = Vec::new();
        if let Some(new_to) = req.to {
            h.to = match new_to {
                Some(raw_to) => {
                    if raw_to.trim() == "#all" {
                        Some("#all".to_string())
                    } else {
                        let (canonical, warns) = self.validate_recipient_agent(
                            &raw_to,
                            req.allow_unknown_recipient,
                            now_utc(),
                        )?;
                        extra_warnings.extend(warns);
                        Some(canonical)
                    }
                }
                None => None,
            };
        }
        if let Some(new_task) = req.task_id {
            h.task_id = match new_task {
                Some(tid) => Some(self.validate_handoff_task_id(&tid)?),
                None => None,
            };
        }
        if let Some(new_summary) = req.summary {
            let trimmed = guard_text(
                "summary",
                new_summary.trim(),
                &self.config.security,
                req.allow_secret_like,
            )?;
            if trimmed.is_empty() {
                return Err(AppError::InvalidInput(
                    "handoff `summary` cannot be empty".into(),
                ));
            }
            h.summary = trimmed;
        }
        if let Some(files) = req.changed_files {
            let mut norm = Vec::with_capacity(files.len());
            for f in &files {
                norm.push(normalize_repo_path(f, repo_root)?);
            }
            h.changed_files = norm;
        }
        if let Some(verified) = req.verified {
            h.verified = verified;
        }
        if let Some(rem) = req.remaining {
            let mut guarded = Vec::with_capacity(rem.len());
            for r in &rem {
                guarded.push(guard_text(
                    "remaining",
                    r,
                    &self.config.security,
                    req.allow_secret_like,
                )?);
            }
            h.remaining = guarded;
        }
        if let Some(risks) = req.risks {
            let mut guarded = Vec::with_capacity(risks.len());
            for r in &risks {
                guarded.push(guard_text(
                    "risks",
                    r,
                    &self.config.security,
                    req.allow_secret_like,
                )?);
            }
            h.risks = guarded;
        }
        if let Some(durable) = req.durable {
            h.durable = h.durable || durable;
        }

        let payload_json =
            serde_json::to_string(&h).map_err(|e| AppError::Internal(anyhow::anyhow!(e)))?;
        self.conn.execute(
            "UPDATE handoffs SET recipient = ?2, task_id = ?3, summary = ?4, payload_json = ?5, durable = ?6 WHERE id = ?1",
            params![
                h.id,
                h.to,
                h.task_id,
                h.summary,
                payload_json,
                if h.durable { 1 } else { 0 }
            ],
        )?;
        self.append_event(
            &req.agent_id,
            "handoff.amended",
            Some(&h.id),
            &serde_json::json!({ "to": h.to, "task_id": h.task_id }),
        )?;
        h.warnings = extra_warnings;
        Ok(h)
    }

    pub fn accept_handoff(&self, handoff_id: &str, agent_id: &str) -> Result<Handoff, AppError> {
        self.sweep_handoffs(now_utc())?;
        let mut h = self
            .get_handoff(handoff_id)?
            .ok_or_else(|| AppError::InvalidInput(format!("handoff `{handoff_id}` not found")))?;
        if h.status != "pending" {
            return Err(AppError::InvalidInput(format!(
                "handoff `{handoff_id}` is `{}` and cannot be accepted (must be `pending`)",
                h.status
            )));
        }
        h.status = "accepted".to_string();
        h.accepted_by = Some(agent_id.to_string());
        let payload_json =
            serde_json::to_string(&h).map_err(|e| AppError::Internal(anyhow::anyhow!(e)))?;
        self.conn.execute(
            "UPDATE handoffs SET status = 'accepted', accepted_by = ?2, payload_json = ?3 WHERE id = ?1",
            params![handoff_id, agent_id, payload_json],
        )?;
        self.append_event(
            agent_id,
            "handoff.accepted",
            Some(handoff_id),
            &serde_json::json!({ "accepted_by": agent_id }),
        )?;
        Ok(h)
    }

    pub fn dismiss_handoff(&self, handoff_id: &str, agent_id: &str) -> Result<Handoff, AppError> {
        self.sweep_handoffs(now_utc())?;
        let mut h = self
            .get_handoff(handoff_id)?
            .ok_or_else(|| AppError::InvalidInput(format!("handoff `{handoff_id}` not found")))?;
        if h.status != "pending" {
            return Err(AppError::InvalidInput(format!(
                "handoff `{handoff_id}` is `{}` and cannot be dismissed (must be `pending`)",
                h.status
            )));
        }
        let recipient_match = Self::normalize_recipient_key(h.to.as_deref()).map(|r| r == agent_id);
        let authorized =
            agent_id == "human" || h.from == agent_id || recipient_match.unwrap_or(true);
        if !authorized {
            return Err(AppError::InvalidInput(format!(
                "agent `{agent_id}` is not authorized to dismiss handoff `{handoff_id}` (sender: `{}`, recipient: `{}`)",
                h.from,
                h.to.as_deref().unwrap_or("none")
            )));
        }
        h.status = "superseded".to_string();
        h.dismissed_by = Some(agent_id.to_string());
        let payload_json =
            serde_json::to_string(&h).map_err(|e| AppError::Internal(anyhow::anyhow!(e)))?;
        self.conn.execute(
            "UPDATE handoffs SET status = 'superseded', dismissed_by = ?3, payload_json = ?2 WHERE id = ?1",
            params![handoff_id, payload_json, agent_id],
        )?;
        self.append_event(
            agent_id,
            "handoff.dismissed",
            Some(handoff_id),
            &serde_json::json!({ "dismissed_by": agent_id }),
        )?;
        Ok(h)
    }

    fn supersede_pending_handoffs(
        &self,
        sender: &str,
        task_id: Option<&str>,
        recipient: Option<&str>,
        incoming_durable: bool,
        new_handoff_id: &str,
        explicit_supersedes: Option<&str>,
    ) -> Result<(), AppError> {
        if let Some(target_id) = explicit_supersedes.map(str::trim).filter(|s| !s.is_empty()) {
            let mut h = self.get_handoff(target_id)?.ok_or_else(|| {
                AppError::InvalidInput(format!("handoff `{target_id}` not found for --supersedes"))
            })?;
            if h.status != "pending" {
                return Err(AppError::InvalidInput(format!(
                    "handoff `{target_id}` is `{}` and cannot be superseded (must be `pending`)",
                    h.status
                )));
            }
            if h.from != sender {
                return Err(AppError::InvalidInput(format!(
                    "only the sender `{}` may supersede handoff `{target_id}` (caller is `{sender}`)",
                    h.from
                )));
            }
            h.status = "superseded".to_string();
            let payload_json =
                serde_json::to_string(&h).map_err(|e| AppError::Internal(anyhow::anyhow!(e)))?;
            self.conn.execute(
                "UPDATE handoffs SET status = 'superseded', payload_json = ?2 WHERE id = ?1",
                params![h.id, payload_json],
            )?;
            self.append_event(
                sender,
                "handoff.superseded",
                Some(&h.id),
                &serde_json::json!({
                    "from": h.from,
                    "to": h.to,
                    "task_id": h.task_id,
                    "replaced_by": new_handoff_id,
                }),
            )?;
            return Ok(());
        }

        let want_recipient = Self::normalize_recipient_key(recipient);
        let mut stmt = self.conn.prepare(
            "SELECT payload_json, status, durable, accepted_by, dismissed_by FROM handoffs WHERE sender = ?1 AND status = 'pending'",
        )?;
        let rows = stmt
            .query_map(params![sender], Self::read_handoff_tuple)?
            .collect::<Result<Vec<_>, _>>()?;

        for row in rows {
            let mut h = Self::decode_handoff_row(row)?;
            if h.task_id.as_deref() != task_id {
                continue;
            }
            if Self::normalize_recipient_key(h.to.as_deref()) != want_recipient {
                continue;
            }
            if h.durable && !incoming_durable {
                continue;
            }
            h.status = "superseded".to_string();
            let payload_json =
                serde_json::to_string(&h).map_err(|e| AppError::Internal(anyhow::anyhow!(e)))?;
            self.conn.execute(
                "UPDATE handoffs SET status = 'superseded', payload_json = ?2 WHERE id = ?1",
                params![h.id, payload_json],
            )?;
            self.append_event(
                sender,
                "handoff.superseded",
                Some(&h.id),
                &serde_json::json!({
                    "from": h.from,
                    "to": h.to,
                    "task_id": h.task_id,
                    "replaced_by": new_handoff_id,
                }),
            )?;
        }
        Ok(())
    }

    pub fn count_superseded_handoffs_for_agent_since(
        &self,
        agent_id: &str,
        since_seq: i64,
    ) -> Result<usize, AppError> {
        let mut stmt = self
            .conn
            .prepare("SELECT payload FROM events WHERE seq > ?1 AND type = 'handoff.superseded'")?;
        let payloads: Vec<String> = stmt
            .query_map(params![since_seq], |row| row.get(0))?
            .collect::<Result<Vec<_>, _>>()?;
        let count = payloads
            .iter()
            .filter_map(|p| serde_json::from_str::<serde_json::Value>(p).ok())
            .filter(|v| {
                let from = v.get("from").and_then(|x| x.as_str()).unwrap_or("");
                if from == agent_id {
                    return false;
                }
                let to = v.get("to").and_then(|x| x.as_str());
                to.is_none_or(|t| t.trim().trim_start_matches('@') == agent_id)
            })
            .count();
        Ok(count)
    }

    pub fn get_handoff(&self, id: &str) -> Result<Option<Handoff>, AppError> {
        let row = self
            .conn
            .query_row(
                "SELECT payload_json, status, durable, accepted_by, dismissed_by FROM handoffs WHERE id = ?1",
                params![id],
                Self::read_handoff_tuple,
            )
            .optional()?;
        row.map(Self::decode_handoff_row).transpose()
    }

    pub fn list_handoffs(&self, pending_only: bool) -> Result<Vec<Handoff>, AppError> {
        self.sweep_handoffs(now_utc())?;
        let sql = if pending_only {
            "SELECT payload_json, status, durable, accepted_by, dismissed_by FROM handoffs WHERE status = 'pending' ORDER BY created_at DESC"
        } else {
            "SELECT payload_json, status, durable, accepted_by, dismissed_by FROM handoffs ORDER BY created_at DESC"
        };
        let mut stmt = self.conn.prepare(sql)?;
        let rows = stmt
            .query_map([], Self::read_handoff_tuple)?
            .collect::<Result<Vec<_>, _>>()?;

        let mut out = Vec::with_capacity(rows.len());
        for row in rows {
            out.push(Self::decode_handoff_row(row)?);
        }
        Ok(out)
    }

    pub fn get_cursor_opt(&self, agent_id: &str) -> Result<Option<i64>, AppError> {
        let val: Option<i64> = self
            .conn
            .query_row(
                "SELECT last_seq FROM cursors WHERE agent_id = ?1",
                params![agent_id],
                |row| row.get(0),
            )
            .optional()?;
        Ok(val)
    }

    pub fn get_cursor(&self, agent_id: &str) -> Result<i64, AppError> {
        Ok(self.get_cursor_opt(agent_id)?.unwrap_or(0))
    }

    pub fn advance_cursor(&self, agent_id: &str, seq: i64) -> Result<(), AppError> {
        let now_str = fmt_ts(now_utc());
        self.conn.execute(
            r#"
            INSERT INTO cursors (agent_id, last_seq, updated_at)
            VALUES (?1, ?2, ?3)
            ON CONFLICT(agent_id) DO UPDATE SET
              last_seq = MAX(cursors.last_seq, excluded.last_seq),
              updated_at = excluded.updated_at
            "#,
            params![agent_id, seq, now_str],
        )?;
        Ok(())
    }

    pub fn list_read_message_seqs(
        &self,
        agent_id: &str,
        after_seq: i64,
    ) -> Result<BTreeSet<i64>, AppError> {
        let mut stmt = self
            .conn
            .prepare("SELECT seq FROM message_reads WHERE agent_id = ?1 AND seq > ?2")?;
        let rows = stmt
            .query_map(params![agent_id, after_seq], |row| row.get::<_, i64>(0))?
            .collect::<Result<BTreeSet<_>, _>>()?;
        Ok(rows)
    }

    pub fn record_message_reads(&self, agent_id: &str, seqs: &[i64]) -> Result<(), AppError> {
        for &seq in seqs {
            self.conn.execute(
                "INSERT OR IGNORE INTO message_reads (agent_id, seq) VALUES (?1, ?2)",
                params![agent_id, seq],
            )?;
        }
        Ok(())
    }

    pub fn prune_message_reads(&self, agent_id: &str, up_to_seq: i64) -> Result<(), AppError> {
        self.conn.execute(
            "DELETE FROM message_reads WHERE agent_id = ?1 AND seq <= ?2",
            params![agent_id, up_to_seq],
        )?;
        Ok(())
    }

    /// Records individually delivered message seqs as read and advances `cursors.last_seq`
    /// only up to `min(unread relevant seq) - 1` (bounded by `max_candidate_seq`) so omitted
    /// or concurrent unreturned messages are never marked read.
    pub fn ack_delivered_messages(
        &self,
        agent_id: &str,
        delivered_seqs: &[i64],
        max_candidate_seq: i64,
    ) -> Result<i64, AppError> {
        self.record_message_reads(agent_id, delivered_seqs)?;
        let current_cursor = self.get_cursor(agent_id)?;
        let ceiling = max_candidate_seq.max(current_cursor);
        let read_seqs = self.list_read_message_seqs(agent_id, current_cursor)?;
        let min_unread = self
            .list_messages_since(current_cursor)?
            .into_iter()
            .filter(|m| m.seq <= ceiling)
            .filter(|m| is_message_relevant_for(m, agent_id) && !read_seqs.contains(&m.seq))
            .map(|m| m.seq)
            .min();
        let safe_cursor = match min_unread {
            Some(seq) => (seq - 1).max(current_cursor),
            None => ceiling,
        };
        if safe_cursor > current_cursor {
            self.advance_cursor(agent_id, safe_cursor)?;
            self.prune_message_reads(agent_id, safe_cursor)?;
        }
        Ok(safe_cursor)
    }

    pub fn latest_seq(&self) -> Result<i64, AppError> {
        let seq: Option<i64> = self
            .conn
            .query_row("SELECT MAX(seq) FROM events", [], |row| row.get(0))?;
        Ok(seq.unwrap_or(0))
    }

    pub fn count_unread_messages_for_agent(&self, agent_id: &str) -> Result<usize, AppError> {
        let cursor = self.get_cursor(agent_id)?;
        let read_seqs = self.list_read_message_seqs(agent_id, cursor)?;
        let messages = self.list_messages_since(cursor)?;
        Ok(messages
            .iter()
            .filter(|m| is_message_relevant_for(m, agent_id) && !read_seqs.contains(&m.seq))
            .count())
    }

    pub fn list_cursors(&self) -> Result<BTreeMap<String, i64>, AppError> {
        let mut stmt = self
            .conn
            .prepare("SELECT agent_id, last_seq FROM cursors ORDER BY agent_id")?;
        let rows = stmt
            .query_map([], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?))
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows.into_iter().collect())
    }

    /// Computes a lightweight notification string when unread `@me` messages, unvoted proposals,
    /// or incoming cross-lane requests have arrived since `agent_id`'s brief cursor.
    pub fn compute_inbox_hint(&self, agent_id: &str) -> Result<Option<String>, AppError> {
        Ok(self
            .compute_inbox_hint_with_identity(agent_id)?
            .map(|(hint, _)| hint))
    }

    /// The inbox hint plus a fingerprint of the items behind it (message seqs, proposal and
    /// request IDs), so a caller can tell "the same items again" from "new items, same counts".
    pub fn compute_inbox_hint_with_identity(
        &self,
        agent_id: &str,
    ) -> Result<Option<(String, String)>, AppError> {
        let cursor = self.get_cursor(agent_id)?;
        let latest = self.latest_seq()?;
        let direct_msgs = if latest > cursor {
            let read_seqs = self.list_read_message_seqs(agent_id, cursor)?;
            self.list_messages_since(cursor)?
                .into_iter()
                .filter(|m| !read_seqs.contains(&m.seq))
                .filter(|m| {
                    m.from != agent_id
                        && m.to
                            .iter()
                            .any(|t| t == &format!("@{agent_id}") || t == agent_id)
                })
                .map(|m| m.seq.to_string())
                .collect::<Vec<_>>()
        } else {
            Vec::new()
        };

        let unvoted_props = self
            .list_proposals(true)?
            .into_iter()
            .filter(|p| !p.votes.iter().any(|v| v.agent_id == agent_id))
            .map(|p| p.id)
            .collect::<Vec<_>>();

        let my_globs: Vec<String> = self
            .list_claims(false)?
            .into_iter()
            .filter(|c| c.agent_id == agent_id)
            .flat_map(|c| c.globs)
            .collect();
        let incoming_reqs = self
            .list_tasks(false)?
            .into_iter()
            .filter(|t| {
                t.kind == "request"
                    && (t.owner.as_deref() == Some(agent_id)
                        || (t.owner.is_none()
                            && t.updated_by != agent_id
                            && t.scope
                                .iter()
                                .any(|s| my_globs.iter().any(|g| globs_overlap(s, g)))))
            })
            .map(|t| t.id)
            .collect::<Vec<_>>();
        let identity = format!(
            "m:{}|p:{}|r:{}",
            direct_msgs.join(","),
            unvoted_props.join(","),
            incoming_reqs.join(",")
        );
        // Name the requests: a bare count sends the agent looking for something a delta
        // brief will not show again.
        let req_names = {
            let mut shown: Vec<String> = incoming_reqs.iter().take(3).cloned().collect();
            if incoming_reqs.len() > shown.len() {
                shown.push(format!("+{} more", incoming_reqs.len() - shown.len()));
            }
            shown.join(", ")
        };
        let prop_names = {
            let mut shown: Vec<String> = unvoted_props.iter().take(2).cloned().collect();
            if unvoted_props.len() > shown.len() {
                shown.push(format!("+{} more", unvoted_props.len() - shown.len()));
            }
            shown.join(", ")
        };
        let (direct_msgs, unvoted_props, incoming_reqs) =
            (direct_msgs.len(), unvoted_props.len(), incoming_reqs.len());

        let mut parts = Vec::new();
        if direct_msgs > 0 {
            parts.push(format!("{direct_msgs} unread @you message(s)"));
        }
        if unvoted_props > 0 {
            parts.push(format!(
                "{unvoted_props} open proposal(s) awaiting your vote: {prop_names}"
            ));
        }
        let only_requests = incoming_reqs > 0 && parts.is_empty();
        let only_votes = unvoted_props > 0 && direct_msgs == 0;
        if incoming_reqs > 0 {
            parts.push(format!(
                "{incoming_reqs} open request(s) for you: {req_names}"
            ));
        }
        if parts.is_empty() {
            Ok(None)
        } else {
            let next = if only_requests {
                "do them or close them with parley_task(id, status)"
            } else if only_votes {
                "vote with parley_propose(action='vote', proposal_id, stance); parley_brief(mode='full') shows the text"
            } else {
                "call parley_brief(mode='delta')"
            };
            Ok(Some((
                format!("{} (cursor {cursor}/{latest}) — {next}", parts.join(", ")),
                identity,
            )))
        }
    }

    /// Silent-when-empty check for shell/MCP PreToolUse hooks: surfaces unread direct messages,
    /// `intent`/`request`/`blocker` messages, and newly acquired exclusive claims from other peers
    /// without advancing the caller's read cursor.
    pub fn compute_pre_tool_alert(&self, agent_id: &str) -> Result<Option<String>, AppError> {
        self.compute_pre_tool_alert_after(agent_id, 0)
    }

    /// Same as [`Self::compute_pre_tool_alert`], ignoring anything at or below `shown_seq`
    /// (what an earlier hook call already surfaced). The read cursor is still the lower bound.
    pub fn compute_pre_tool_alert_after(
        &self,
        agent_id: &str,
        shown_seq: i64,
    ) -> Result<Option<String>, AppError> {
        let read_cursor = self.get_cursor(agent_id)?;
        let cursor = read_cursor.max(shown_seq);
        let latest = self.latest_seq()?;
        if latest <= cursor {
            return Ok(None);
        }
        let read_seqs = self.list_read_message_seqs(agent_id, cursor)?;
        let msgs: Vec<Message> = self
            .list_messages_since(cursor)?
            .into_iter()
            .filter(|m| !read_seqs.contains(&m.seq) && m.from != agent_id)
            .filter(|m| {
                let directed =
                    m.to.iter()
                        .any(|t| t == &format!("@{agent_id}") || t == agent_id);
                directed || matches!(m.kind.as_str(), "intent" | "request" | "blocker")
            })
            .collect();
        let msgs = fold_superseded(msgs);

        let mut stmt = self.conn.prepare(
            "SELECT DISTINCT entity_id FROM events WHERE seq > ?1 AND type = 'claim.acquired' AND actor != ?2 AND entity_id IS NOT NULL",
        )?;
        let new_claim_ids: std::collections::HashSet<String> = stmt
            .query_map(params![cursor, agent_id], |row| row.get::<_, String>(0))?
            .collect::<Result<Vec<_>, _>>()?
            .into_iter()
            .collect();
        let new_claims: Vec<Claim> = if new_claim_ids.is_empty() {
            Vec::new()
        } else {
            self.list_claims(false)?
                .into_iter()
                .filter(|c| {
                    c.agent_id != agent_id && c.mode == "exclusive" && new_claim_ids.contains(&c.id)
                })
                .collect()
        };

        if msgs.is_empty() && new_claims.is_empty() {
            return Ok(None);
        }

        let mut parts = Vec::new();
        if !msgs.is_empty() {
            let formatted: Vec<String> = msgs
                .iter()
                .take(4)
                .map(|m| {
                    let trimmed = m.body.trim();
                    let snip: String = trimmed.chars().take(80).collect();
                    let dots = if trimmed.chars().count() > 80 {
                        "..."
                    } else {
                        ""
                    };
                    format!(
                        "#{} {} [{}]: {}{}{}",
                        m.seq,
                        m.from,
                        m.kind,
                        snip,
                        dots,
                        correction_tags(m)
                    )
                })
                .collect();
            let extra = if msgs.len() > 4 {
                format!(" (+{} more)", msgs.len() - 4)
            } else {
                String::new()
            };
            parts.push(format!("unread: {}{extra}", formatted.join("; ")));
        }
        if !new_claims.is_empty() {
            let formatted: Vec<String> = new_claims
                .iter()
                .take(4)
                .map(|c| format!("{} claimed `{}`", c.agent_id, c.globs.join(", ")))
                .collect();
            let extra = if new_claims.len() > 4 {
                format!(" (+{} more)", new_claims.len() - 4)
            } else {
                String::new()
            };
            parts.push(format!("new claims: {}{extra}", formatted.join("; ")));
        }
        Ok(Some(parts.join(" | ")))
    }

    /// What a Stop hook should hand back to an agent that is about to go idle: unread messages
    /// addressed to it, unread blockers, and request tasks that landed on it, all newer than
    /// both its read cursor and `shown_seq`. Returns `None` when nothing qualifies.
    pub fn compute_stop_alert(
        &self,
        agent_id: &str,
        shown_seq: i64,
    ) -> Result<Option<String>, AppError> {
        const MAX_ITEMS: usize = 5;
        const MAX_BODY_CHARS: usize = 300;

        let floor = self.get_cursor(agent_id)?.max(shown_seq);
        if self.latest_seq()? <= floor {
            return Ok(None);
        }
        let read_seqs = self.list_read_message_seqs(agent_id, floor)?;
        let msgs: Vec<Message> = self
            .list_messages_since(floor)?
            .into_iter()
            .filter(|m| !read_seqs.contains(&m.seq) && m.from != agent_id)
            .filter(|m| {
                let directed =
                    m.to.iter()
                        .any(|t| t == &format!("@{agent_id}") || t == agent_id);
                directed || m.kind == "blocker"
            })
            .collect();
        let msgs = fold_superseded(msgs);

        let mut stmt = self.conn.prepare(
            "SELECT DISTINCT entity_id FROM events WHERE seq > ?1 AND type = 'task.upserted' AND actor != ?2 AND entity_id IS NOT NULL",
        )?;
        let touched: std::collections::HashSet<String> = stmt
            .query_map(params![floor, agent_id], |row| row.get::<_, String>(0))?
            .collect::<Result<Vec<_>, _>>()?
            .into_iter()
            .collect();
        let requests: Vec<Task> = if touched.is_empty() {
            Vec::new()
        } else {
            let my_globs: Vec<String> = self
                .list_claims(false)?
                .into_iter()
                .filter(|c| c.agent_id == agent_id)
                .flat_map(|c| c.globs)
                .collect();
            self.list_tasks(false)?
                .into_iter()
                .filter(|t| t.kind == "request" && touched.contains(&t.id))
                .filter(|t| {
                    t.owner.as_deref() == Some(agent_id)
                        || (t.owner.is_none()
                            && t.updated_by != agent_id
                            && t.scope
                                .iter()
                                .any(|s| my_globs.iter().any(|g| globs_overlap(s, g))))
                })
                .collect()
        };

        if msgs.is_empty() && requests.is_empty() {
            return Ok(None);
        }

        let mut lines = Vec::new();
        for m in msgs.iter().take(MAX_ITEMS) {
            let body = m.body.trim();
            let snip: String = body.chars().take(MAX_BODY_CHARS).collect();
            let dots = if body.chars().count() > MAX_BODY_CHARS {
                "..."
            } else {
                ""
            };
            let thread = m
                .thread_id
                .as_deref()
                .map(|t| format!(" thread={t}"))
                .unwrap_or_default();
            lines.push(format!(
                "- message #{} from {} [{}{thread}]: {snip}{dots}{}",
                m.seq,
                m.from,
                m.kind,
                correction_tags(m)
            ));
        }
        if msgs.len() > MAX_ITEMS {
            lines.push(format!("- (+{} more message(s))", msgs.len() - MAX_ITEMS));
        }
        for t in requests.iter().take(MAX_ITEMS) {
            lines.push(format!(
                "- request {} from {} [{}]: {}",
                t.id, t.updated_by, t.status, t.title
            ));
        }
        if requests.len() > MAX_ITEMS {
            lines.push(format!(
                "- (+{} more request(s))",
                requests.len() - MAX_ITEMS
            ));
        }
        Ok(Some(lines.join("\n")))
    }

    /// `(shown_seq, fingerprint, updated_at)` last recorded for a hook surface, if any.
    pub fn hook_mark(
        &self,
        agent_id: &str,
        surface: &str,
    ) -> Result<Option<(i64, Option<String>, String)>, AppError> {
        self.conn
            .query_row(
                "SELECT shown_seq, fingerprint, updated_at FROM hook_marks WHERE agent_id = ?1 AND surface = ?2",
                params![agent_id, surface],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .optional()
            .map_err(AppError::from)
    }

    /// Records what a hook surface has shown an agent. Never touches the read cursor.
    pub fn set_hook_mark(
        &self,
        agent_id: &str,
        surface: &str,
        shown_seq: i64,
        fingerprint: Option<&str>,
    ) -> Result<(), AppError> {
        self.conn.execute(
            r#"
            INSERT INTO hook_marks (agent_id, surface, shown_seq, fingerprint, updated_at)
            VALUES (?1, ?2, ?3, ?4, ?5)
            ON CONFLICT(agent_id, surface) DO UPDATE SET
              shown_seq = MAX(hook_marks.shown_seq, excluded.shown_seq),
              fingerprint = excluded.fingerprint,
              updated_at = excluded.updated_at
            "#,
            params![agent_id, surface, shown_seq, fingerprint, fmt_ts(now_utc())],
        )?;
        Ok(())
    }

    pub fn ack_messages(&self, agent_id: &str, seqs: &[i64]) -> Result<Vec<i64>, AppError> {
        if seqs.is_empty() {
            return Err(AppError::InvalidInput(
                "at least one message seq is required".into(),
            ));
        }
        let mut deduped = Vec::new();
        for &seq in seqs {
            if !deduped.contains(&seq) {
                deduped.push(seq);
            }
        }
        for &seq in &deduped {
            let exists: Option<i64> = self
                .conn
                .query_row(
                    "SELECT seq FROM messages WHERE seq = ?1 LIMIT 1",
                    params![seq],
                    |row| row.get(0),
                )
                .optional()?;
            if exists.is_none() {
                return Err(AppError::InvalidInput(format!(
                    "message seq `{seq}` does not exist"
                )));
            }
        }
        let now_str = fmt_ts(now_utc());
        for &seq in &deduped {
            self.conn.execute(
                "INSERT OR REPLACE INTO message_acks (seq, agent_id, acked_at) VALUES (?1, ?2, ?3)",
                params![seq, agent_id, now_str],
            )?;
            self.conn.execute(
                "INSERT OR IGNORE INTO message_reads (agent_id, seq) VALUES (?1, ?2)",
                params![agent_id, seq],
            )?;
        }
        self.append_event(
            agent_id,
            "message.acked",
            None,
            &serde_json::json!({ "seqs": deduped }),
        )?;
        Ok(deduped)
    }

    /// Returns unanswered `question` and `request` messages that have not yet been replied to
    /// or structured-acked. When `reader_agent_id` is `Some`, filters to relevant messages for
    /// that agent (from peers, addressed to `@reader` or `#all`, and not acked by `reader`).
    pub fn list_open_questions(
        &self,
        reader_agent_id: Option<&str>,
    ) -> Result<Vec<Message>, AppError> {
        let mut stmt = self.conn.prepare(
            "SELECT seq, id, sender, to_json, kind, body, refs_json, thread_id, reply_to, created_at, corrects_json, retracts_json, corrected_by, retracted_by \
             FROM messages WHERE kind IN ('question', 'request') AND corrected_by IS NULL AND retracted_by IS NULL ORDER BY seq ASC",
        )?;
        let candidates = stmt
            .query_map([], row_to_message)?
            .collect::<Result<Vec<_>, _>>()?;
        if candidates.is_empty() {
            return Ok(Vec::new());
        }

        let mut reply_stmt = self
            .conn
            .prepare("SELECT reply_to FROM messages WHERE reply_to IS NOT NULL")?;
        let reply_targets: std::collections::HashSet<String> = reply_stmt
            .query_map([], |row| row.get::<_, String>(0))?
            .collect::<Result<Vec<_>, _>>()?
            .into_iter()
            .flat_map(|r| {
                let t = r.trim().to_string();
                let stripped = t.trim_start_matches('#').to_string();
                [t, stripped]
            })
            .collect();

        let mut ack_stmt = self
            .conn
            .prepare("SELECT seq, agent_id FROM message_acks")?;
        let mut acks_by_seq: std::collections::HashMap<i64, Vec<String>> =
            std::collections::HashMap::new();
        let ack_rows = ack_stmt
            .query_map([], |row| {
                Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?))
            })?
            .collect::<Result<Vec<_>, _>>()?;
        for (seq, who) in ack_rows {
            acks_by_seq.entry(seq).or_default().push(who);
        }

        let out = candidates
            .into_iter()
            .filter(|m| {
                if reply_targets.contains(&m.id) || reply_targets.contains(&m.seq.to_string()) {
                    return false;
                }
                match reader_agent_id {
                    Some(reader) => {
                        if m.from == reader {
                            return false;
                        }
                        let relevant = m.to.iter().any(|t| {
                            let tr = t.trim();
                            tr == "#all" || tr.trim_start_matches('@') == reader
                        });
                        if !relevant {
                            return false;
                        }
                        !acks_by_seq
                            .get(&m.seq)
                            .is_some_and(|ackers| ackers.iter().any(|who| who == reader))
                    }
                    None => !acks_by_seq
                        .get(&m.seq)
                        .is_some_and(|ackers| ackers.iter().any(|who| who != &m.from)),
                }
            })
            .collect();
        Ok(out)
    }

    pub fn list_recent_events(&self, limit: usize) -> Result<Vec<Event>, AppError> {
        let cap = i64::try_from(limit.max(1)).unwrap_or(i64::MAX);
        let mut stmt = self.conn.prepare(
            "SELECT seq, id, ts, actor, type, entity_id, payload FROM events ORDER BY seq DESC LIMIT ?1",
        )?;
        let rows = stmt
            .query_map(params![cap], |row| {
                let payload_str: String = row.get(6)?;
                let payload: serde_json::Value =
                    serde_json::from_str(&payload_str).unwrap_or(serde_json::Value::Null);
                Ok(Event {
                    seq: row.get(0)?,
                    id: row.get(1)?,
                    ts: row.get(2)?,
                    actor: row.get(3)?,
                    event_type: row.get(4)?,
                    entity_id: row.get(5)?,
                    payload,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    pub fn read_events_since_read_only(
        store_dir: &Path,
        since_seq: i64,
        limit: usize,
        event_type: Option<&str>,
    ) -> Result<Vec<Event>, AppError> {
        let db_path = store_dir.join("state.db");
        if !db_path.is_file() {
            return Ok(Vec::new());
        }
        let flags =
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX;
        let conn = Connection::open_with_flags(&db_path, flags)?;
        conn.busy_timeout(std::time::Duration::from_millis(5000))?;
        let cap = if limit == 0 {
            i64::MAX
        } else {
            i64::try_from(limit).unwrap_or(i64::MAX)
        };
        let row_mapper = |row: &rusqlite::Row<'_>| -> rusqlite::Result<Event> {
            let payload_str: String = row.get(6)?;
            let payload: serde_json::Value =
                serde_json::from_str(&payload_str).unwrap_or(serde_json::Value::Null);
            Ok(Event {
                seq: row.get(0)?,
                id: row.get(1)?,
                ts: row.get(2)?,
                actor: row.get(3)?,
                event_type: row.get(4)?,
                entity_id: row.get(5)?,
                payload,
            })
        };
        let type_filter = event_type.map(str::trim).filter(|s| !s.is_empty());
        let rows = match type_filter {
            None => {
                let mut stmt = conn.prepare(
                    "SELECT seq, id, ts, actor, type, entity_id, payload FROM events WHERE seq > ?1 ORDER BY seq ASC LIMIT ?2",
                )?;
                let collected = stmt
                    .query_map(params![since_seq, cap], row_mapper)?
                    .collect::<Result<Vec<_>, _>>()?;
                collected
            }
            Some(pat) if pat.ends_with('*') => {
                let prefix = pat.trim_end_matches('*');
                let escaped = prefix
                    .replace('!', "!!")
                    .replace('%', "!%")
                    .replace('_', "!_");
                let like = format!("{escaped}%");
                let mut stmt = conn.prepare(
                    "SELECT seq, id, ts, actor, type, entity_id, payload FROM events WHERE seq > ?1 AND type LIKE ?2 ESCAPE '!' ORDER BY seq ASC LIMIT ?3",
                )?;
                let collected = stmt
                    .query_map(params![since_seq, like, cap], row_mapper)?
                    .collect::<Result<Vec<_>, _>>()?;
                collected
            }
            Some(exact) => {
                let mut stmt = conn.prepare(
                    "SELECT seq, id, ts, actor, type, entity_id, payload FROM events WHERE seq > ?1 AND type = ?2 ORDER BY seq ASC LIMIT ?3",
                )?;
                let collected = stmt
                    .query_map(params![since_seq, exact, cap], row_mapper)?
                    .collect::<Result<Vec<_>, _>>()?;
                collected
            }
        };
        Ok(rows)
    }

    pub fn mark_durable(&self, table: &str, id: &str) -> Result<(), AppError> {
        let sql = match table {
            "facts" => "UPDATE facts SET durable = 1 WHERE id = ?1",
            "tasks" => "UPDATE tasks SET durable = 1 WHERE id = ?1",
            "handoffs" => "UPDATE handoffs SET durable = 1 WHERE id = ?1",
            "proposals" => "UPDATE proposals SET durable = 1 WHERE id = ?1",
            _ => {
                return Err(AppError::InvalidInput(format!(
                    "unsupported table `{table}`"
                )))
            }
        };
        self.conn.execute(sql, params![id])?;
        if table == "handoffs" {
            if let Some(mut h) = self.get_handoff(id)? {
                h.durable = true;
                let payload_json = serde_json::to_string(&h)
                    .map_err(|e| AppError::Internal(anyhow::anyhow!(e)))?;
                self.conn.execute(
                    "UPDATE handoffs SET payload_json = ?2 WHERE id = ?1",
                    params![id, payload_json],
                )?;
            }
        }
        Ok(())
    }

    pub fn get_durable_ingest_hash(&self, rel_path: &str) -> Result<Option<String>, AppError> {
        self.conn
            .query_row(
                "SELECT sha256 FROM durable_ingest WHERE rel_path = ?1",
                params![rel_path],
                |row| row.get(0),
            )
            .optional()
            .map_err(AppError::from)
    }

    pub fn set_durable_ingest_hash(&self, rel_path: &str, sha256: &str) -> Result<(), AppError> {
        let now_str = fmt_ts(now_utc());
        self.conn.execute(
            r#"
            INSERT INTO durable_ingest (rel_path, sha256, ingested_at)
            VALUES (?1, ?2, ?3)
            ON CONFLICT(rel_path) DO UPDATE SET
              sha256 = excluded.sha256,
              ingested_at = excluded.ingested_at
            "#,
            params![rel_path, sha256, now_str],
        )?;
        Ok(())
    }

    pub fn get_ingested_file_hash(&self, path: &str) -> Result<Option<String>, AppError> {
        self.conn
            .query_row(
                "SELECT sha256 FROM ingested_files WHERE path = ?1",
                params![path],
                |row| row.get(0),
            )
            .optional()
            .map_err(AppError::from)
    }

    pub fn record_ingested_file(
        &self,
        path: &str,
        sha256: &str,
        message_seq: i64,
    ) -> Result<(), AppError> {
        let now_str = fmt_ts(now_utc());
        self.conn.execute(
            r#"
            INSERT INTO ingested_files (path, sha256, message_seq, ingested_at)
            VALUES (?1, ?2, ?3, ?4)
            ON CONFLICT(path) DO UPDATE SET
              sha256 = excluded.sha256,
              message_seq = excluded.message_seq,
              ingested_at = excluded.ingested_at
            "#,
            params![path, sha256, message_seq, now_str],
        )?;
        Ok(())
    }

    pub fn touch_mcp_server(
        &self,
        pid: u32,
        transport: &str,
        last_agent_id: Option<&str>,
    ) -> Result<(), AppError> {
        let now_str = fmt_ts(now_utc());
        let build_id = crate::build_version();
        let pid_i = i64::from(pid);
        let sweep_ver = i64::from(crate::SWEEP_RULES_VERSION);
        let proc_start = crate::util::process_start_token(pid);
        self.conn.execute(
            r#"
            INSERT INTO mcp_servers (pid, transport, build_id, sweep_version, proc_started_at, started_at, last_seen_at, last_agent_id)
            VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?6, ?7)
            ON CONFLICT(pid) DO UPDATE SET
              transport = excluded.transport,
              build_id = excluded.build_id,
              sweep_version = excluded.sweep_version,
              started_at = CASE
                WHEN mcp_servers.proc_started_at IS NOT NULL
                 AND excluded.proc_started_at IS NOT NULL
                 AND mcp_servers.proc_started_at != excluded.proc_started_at
                THEN excluded.started_at
                ELSE mcp_servers.started_at
              END,
              proc_started_at = CASE
                WHEN mcp_servers.proc_started_at IS NOT NULL
                 AND excluded.proc_started_at IS NOT NULL
                 AND mcp_servers.proc_started_at != excluded.proc_started_at
                THEN excluded.proc_started_at
                ELSE COALESCE(mcp_servers.proc_started_at, excluded.proc_started_at)
              END,
              last_seen_at = excluded.last_seen_at,
              last_agent_id = CASE
                WHEN mcp_servers.proc_started_at IS NOT NULL
                 AND excluded.proc_started_at IS NOT NULL
                 AND mcp_servers.proc_started_at != excluded.proc_started_at
                THEN excluded.last_agent_id
                ELSE COALESCE(excluded.last_agent_id, mcp_servers.last_agent_id)
              END
            "#,
            params![
                pid_i,
                transport,
                build_id,
                sweep_ver,
                proc_start,
                now_str,
                last_agent_id
            ],
        )?;
        Ok(())
    }

    pub fn remove_mcp_server(&self, pid: u32) -> Result<(), AppError> {
        self.conn.execute(
            "DELETE FROM mcp_servers WHERE pid = ?1",
            params![i64::from(pid)],
        )?;
        Ok(())
    }

    /// Prunes `mcp_servers` rows whose OS process has exited or whose PID was reused.
    pub fn prune_dead_mcp_servers(&self) -> Result<usize, AppError> {
        let mut stmt = self
            .conn
            .prepare("SELECT pid, proc_started_at FROM mcp_servers")?;
        let rows: Vec<(i64, Option<String>)> = stmt
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
            .collect::<Result<Vec<_>, _>>()?;
        let mut removed = 0usize;
        for (pid_i, proc_start) in rows {
            let alive = u32::try_from(pid_i).is_ok_and(|pid| {
                crate::util::is_process_alive_with_start(pid, proc_start.as_deref())
            });
            if !alive {
                removed += self
                    .conn
                    .execute("DELETE FROM mcp_servers WHERE pid = ?1", params![pid_i])?;
            }
        }
        Ok(removed)
    }

    pub fn list_mcp_servers(
        &self,
        since_iso: Option<&str>,
    ) -> Result<Vec<crate::model::McpServerRecord>, AppError> {
        let _ = self.prune_dead_mcp_servers();
        let current_build = crate::build_version();
        let store_sweep = self
            .stored_sweep_rules_version()
            .unwrap_or(crate::SWEEP_RULES_VERSION);
        let map_row = |row: &rusqlite::Row<'_>| -> rusqlite::Result<crate::model::McpServerRecord> {
            let pid_i: i64 = row.get(0)?;
            let build_id: String = row.get(2)?;
            let sweep_version = row
                .get::<_, Option<i64>>(3)?
                .and_then(|v| u32::try_from(v).ok());
            let up_to_date = build_id == current_build && sweep_version.unwrap_or(0) >= store_sweep;
            Ok(crate::model::McpServerRecord {
                pid: u32::try_from(pid_i).unwrap_or(0),
                transport: row.get(1)?,
                build_id,
                sweep_version,
                started_at: row.get(4)?,
                last_seen_at: row.get(5)?,
                last_agent_id: row.get(6)?,
                up_to_date,
            })
        };
        if let Some(since) = since_iso {
            let mut stmt = self.conn.prepare(
                "SELECT pid, transport, build_id, sweep_version, started_at, last_seen_at, last_agent_id \
                 FROM mcp_servers WHERE last_seen_at >= ?1 ORDER BY last_seen_at DESC",
            )?;
            let rows = stmt
                .query_map(params![since], map_row)?
                .collect::<Result<Vec<_>, _>>()?;
            Ok(rows)
        } else {
            let mut stmt = self.conn.prepare(
                "SELECT pid, transport, build_id, sweep_version, started_at, last_seen_at, last_agent_id \
                 FROM mcp_servers ORDER BY last_seen_at DESC",
            )?;
            let rows = stmt
                .query_map([], map_row)?
                .collect::<Result<Vec<_>, _>>()?;
            Ok(rows)
        }
    }

    #[cfg(test)]
    pub fn clear_session_build_id_for_test(&self, agent_id: &str) {
        let _ = self.conn.execute(
            "UPDATE sessions SET build_id = NULL, status = 'expired' WHERE agent_id = ?1",
            params![agent_id],
        );
    }

    #[cfg(test)]
    pub fn set_session_status_for_test(&self, agent_id: &str, status: &str) {
        let _ = self.conn.execute(
            "UPDATE sessions SET status = ?2 WHERE agent_id = ?1",
            params![agent_id, status],
        );
    }

    pub fn get_cached_git_status(&self, worktree: &str, ttl_seconds: i64) -> Option<Vec<String>> {
        if ttl_seconds <= 0 {
            return None;
        }
        let key = format!("git_status:{worktree}");
        let raw: String = self
            .conn
            .query_row(
                "SELECT value FROM meta WHERE key = ?1",
                params![key],
                |row| row.get::<_, String>(0),
            )
            .optional()
            .ok()??;
        let cached: CachedGitStatus = serde_json::from_str(&raw).ok()?;
        let ts = parse_ts(&cached.ts).ok()?;
        if now_utc() - ts <= Duration::seconds(ttl_seconds) {
            Some(cached.paths)
        } else {
            None
        }
    }

    pub fn set_cached_git_status(&self, worktree: &str, paths: &[String]) {
        let key = format!("git_status:{worktree}");
        let cached = CachedGitStatus {
            ts: fmt_ts(now_utc()),
            paths: paths.to_vec(),
        };
        if let Ok(json) = serde_json::to_string(&cached) {
            let _ = self.conn.execute(
                "INSERT INTO meta (key, value) VALUES (?1, ?2) ON CONFLICT(key) DO UPDATE SET value = excluded.value",
                params![key, json],
            );
        }
    }

    pub fn record_action(&self, req: ActionRecordRequest) -> Result<ActionRecordResult, AppError> {
        let kind = req.kind.trim().to_string();
        if kind.is_empty() {
            return Err(AppError::InvalidInput("action kind cannot be empty".into()));
        }
        let target = req.target.trim().to_string();
        if target.is_empty() {
            return Err(AppError::InvalidInput(
                "action target cannot be empty".into(),
            ));
        }
        let sha = req
            .sha
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        let claim_id = req
            .claim_id
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        let by_request = req
            .by_request
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        let note = guard_opt_text(
            "note",
            req.note,
            &self.config.security,
            req.allow_secret_like,
        )?
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());

        let mut hold_warnings = Vec::new();
        let peer_holds =
            self.holds_matching_targets(std::slice::from_ref(&target), Some(&req.actor), None)?;
        if !peer_holds.is_empty() {
            let mut summary_parts = Vec::new();
            let mut notified_hold_owners = BTreeSet::new();
            for h in &peer_holds {
                summary_parts.push(format!(
                    "`{}` on `{}` held by @{} ({}: {})",
                    h.id, h.target, h.holder, h.age, h.reason
                ));
                if notified_hold_owners.insert(h.holder.clone()) {
                    let verb = if req.override_hold {
                        format!("overrode hold with `{kind}`")
                    } else {
                        format!("attempted `{kind}` on held target")
                    };
                    let _ = self.send_message(MessageSendRequest {
                        from: req.actor.clone(),
                        to: vec![format!("@{}", h.holder)],
                        kind: "warning".to_string(),
                        body: format!(
                            "@{} `{}` {verb} `{target}` (your hold `{}` on `{}`: {})",
                            h.holder, req.actor, h.id, h.target, h.reason
                        ),
                        refs: vec![target.clone()],
                        thread_id: None,
                        reply_to: None,
                        allow_secret_like: true,
                        allow_unknown_recipient: true,
                        ..Default::default()
                    });
                }
            }
            let joined = summary_parts.join("; ");
            if !req.override_hold {
                return Err(AppError::InvalidInput(format!(
                    "action `{kind}` on `{target}` is blocked by durable hold: {joined}; pass `--override-hold` to proceed (holder will be notified)"
                )));
            }
            hold_warnings.push(format!("durable hold overridden on `{target}`: {joined}"));
        }

        let now = fmt_ts(now_utc());
        let status = if req.planned { "planned" } else { "recorded" }.to_string();
        let planned_at = if req.planned { Some(now.clone()) } else { None };
        let completed_at = if req.planned { None } else { Some(now.clone()) };

        let mut closed_planned_ids = Vec::new();
        if !req.planned {
            let mut stmt = self.conn.prepare(
                "SELECT id FROM actions WHERE actor = ?1 AND kind = ?2 AND target = ?3 AND status = 'planned' ORDER BY seq ASC",
            )?;
            let ids = stmt
                .query_map(params![req.actor, kind, target], |row| {
                    row.get::<_, String>(0)
                })?
                .collect::<Result<Vec<_>, _>>()?;
            if !ids.is_empty() {
                self.conn.execute(
                    "UPDATE actions SET status = 'completed', completed_at = ?1 WHERE actor = ?2 AND kind = ?3 AND target = ?4 AND status = 'planned'",
                    params![now, req.actor, kind, target],
                )?;
                closed_planned_ids = ids;
            }
        }

        let id = new_ulid();
        let event_type = if req.planned {
            "action.planned"
        } else {
            "action.recorded"
        };
        let seq = self.append_event(
            &req.actor,
            event_type,
            Some(&id),
            &serde_json::json!({
                "id": id,
                "kind": kind,
                "target": target,
                "actor": req.actor,
                "sha": sha,
                "claim_id": claim_id,
                "note": note,
                "by_request": by_request,
                "status": status,
                "closed_planned_ids": closed_planned_ids,
            }),
        )?;

        self.conn.execute(
            "INSERT INTO actions (id, seq, kind, target, actor, sha, claim_id, note, by_request, status, planned_at, completed_at, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)",
            params![
                id,
                seq,
                kind,
                target,
                req.actor,
                sha,
                claim_id,
                note,
                by_request,
                status,
                planned_at,
                completed_at,
                now
            ],
        )?;

        // Warn when target overlaps active peer claims (directly or via a linked open task's url/scope).
        let mut warnings = hold_warnings;
        let mut notified_holders: BTreeSet<String> = BTreeSet::new();
        let active_claims = self.list_claims(false)?;
        let open_tasks = self.list_tasks(false)?;
        let matching_tasks: Vec<&Task> = open_tasks
            .iter()
            .filter(|t| {
                t.url
                    .as_deref()
                    .is_some_and(|u| action_targets_match(u, &target))
                    || t.scope.iter().any(|s| action_targets_match(s, &target))
            })
            .collect();

        let norm_target = normalize_scope_target(&target, None).unwrap_or_else(|_| target.clone());
        let target_globs = vec![norm_target];
        for claim in active_claims {
            if claim.agent_id == req.actor {
                continue;
            }
            let direct_overlap =
                !globs_overlap_with_exclusions(&target_globs, &[], &claim.globs, &claim.exclusions)
                    .is_empty()
                    || claim.globs.iter().any(|g| action_targets_match(g, &target));

            let linked_task_ids: Vec<String> = matching_tasks
                .iter()
                .filter(|t| {
                    t.owner.as_deref().map(|o| o.trim_start_matches('@')) == Some(&claim.agent_id)
                        || (!t.scope.is_empty()
                            && !globs_overlap_with_exclusions(
                                &t.scope,
                                &[],
                                &claim.globs,
                                &claim.exclusions,
                            )
                            .is_empty())
                })
                .map(|t| t.id.clone())
                .collect();

            if !direct_overlap && linked_task_ids.is_empty() {
                continue;
            }
            let reason = if direct_overlap && !linked_task_ids.is_empty() {
                format!(
                    "scope overlap + linked task(s): {}",
                    linked_task_ids.join(", ")
                )
            } else if direct_overlap {
                format!("scope [{}]", claim.globs.join(", "))
            } else {
                format!("linked task(s): {}", linked_task_ids.join(", "))
            };
            warnings.push(format!(
                "external action `{kind}` on `{target}` overlaps active claim `{}` held by `{}` ({reason})",
                claim.id, claim.agent_id
            ));
            if notified_holders.insert(claim.agent_id.clone()) {
                let verb = if req.planned {
                    format!("planned `{kind}`")
                } else {
                    format!("recorded `{kind}`")
                };
                let note_suffix = note
                    .as_deref()
                    .map(|n| format!(" — {n}"))
                    .unwrap_or_default();
                let _ = self.send_message(MessageSendRequest {
                    from: req.actor.clone(),
                    to: vec![format!("@{}", claim.agent_id)],
                    kind: "warning".to_string(),
                    body: format!(
                        "@{} `{}` {verb} on `{target}`{note_suffix}, which overlaps your active claim `{}` ({reason})",
                        claim.agent_id, req.actor, claim.id
                    ),
                    refs: vec![target.clone()],
                    thread_id: None,
                    reply_to: None,
                    allow_secret_like: true,
                    allow_unknown_recipient: true,
                    ..Default::default()
                });
            }
        }

        let action = ActionRecord {
            id,
            seq,
            kind,
            target,
            actor: req.actor,
            sha,
            claim_id,
            note,
            by_request,
            status,
            planned_at,
            completed_at,
            created_at: now,
        };
        Ok(ActionRecordResult {
            action,
            closed_planned_ids,
            warnings,
        })
    }

    pub fn list_actions(
        &self,
        target: Option<&str>,
        limit: usize,
    ) -> Result<Vec<ActionRecord>, AppError> {
        let mut stmt = self.conn.prepare(
            "SELECT id, seq, kind, target, actor, sha, claim_id, note, by_request, status, planned_at, completed_at, created_at
             FROM actions ORDER BY seq ASC",
        )?;
        let rows = stmt
            .query_map([], row_to_action)?
            .collect::<Result<Vec<_>, _>>()?;
        if let Some(t_filter) = target.map(str::trim).filter(|s| !s.is_empty()) {
            let mut matched: Vec<ActionRecord> = rows
                .into_iter()
                .filter(|r| action_targets_match(&r.target, t_filter))
                .collect();
            if limit > 0 && matched.len() > limit {
                matched = matched.split_off(matched.len() - limit);
            }
            Ok(matched)
        } else {
            let mut desc: Vec<ActionRecord> = rows.into_iter().rev().collect();
            if limit > 0 && desc.len() > limit {
                desc.truncate(limit);
            }
            Ok(desc)
        }
    }

    pub fn list_actions_for_targets(
        &self,
        targets: &[String],
        since_seq: i64,
        limit: usize,
    ) -> Result<Vec<ActionRecord>, AppError> {
        if targets.is_empty() {
            return Ok(Vec::new());
        }
        let mut stmt = self.conn.prepare(
            "SELECT id, seq, kind, target, actor, sha, claim_id, note, by_request, status, planned_at, completed_at, created_at
             FROM actions WHERE seq > ?1 ORDER BY seq ASC",
        )?;
        let rows = stmt
            .query_map(params![since_seq], row_to_action)?
            .collect::<Result<Vec<_>, _>>()?;
        let mut matched: Vec<ActionRecord> = rows
            .into_iter()
            .filter(|r| targets.iter().any(|t| action_targets_match(&r.target, t)))
            .collect();
        if limit > 0 && matched.len() > limit {
            matched = matched.split_off(matched.len() - limit);
        }
        Ok(matched)
    }

    pub fn write_brief_md_projection(&self, md: &str) {
        let path = self.store_dir.join("brief.md");
        let _ = atomic_write(&path, md.as_bytes());
    }
}

fn parse_message_targets(raw: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    for entry in raw {
        for part in entry.split(',') {
            let trimmed = part.trim();
            if !trimmed.is_empty() && !out.iter().any(|s| s == trimmed) {
                out.push(trimmed.to_string());
            }
        }
    }
    out
}

pub fn recipient_covers_agent(to: &[String], agent_id: &str) -> bool {
    to.iter().any(|t| {
        let trimmed = t.trim();
        trimmed == "#all"
            || trimmed.starts_with('#')
            || trimmed == format!("@{agent_id}")
            || trimmed == agent_id
    })
}

pub fn is_message_relevant_for(m: &Message, agent_id: &str) -> bool {
    if m.from == agent_id {
        return false;
    }
    recipient_covers_agent(&m.to, agent_id)
}

fn normalize_doc_refs(list: &[String], repo_root: Option<&Path>) -> Result<Vec<String>, AppError> {
    let mut out = Vec::with_capacity(list.len());
    for item in list {
        let trimmed = item.trim();
        if is_url(trimmed) {
            out.push(trimmed.to_string());
        } else if let Some((path_part, anchor)) = trimmed.split_once('#') {
            let norm = normalize_repo_path(path_part, repo_root)?;
            out.push(format!("{norm}#{anchor}"));
        } else {
            out.push(normalize_repo_path(trimmed, repo_root)?);
        }
    }
    Ok(out)
}

fn validate_task_status(status: &str) -> Result<(), AppError> {
    match status {
        "open" | "in_progress" | "blocked" | "review" | "done" | "cancelled" => Ok(()),
        _ => Err(AppError::InvalidInput(format!(
            "invalid task status `{status}`; expected open|in_progress|blocked|review|done|cancelled"
        ))),
    }
}

fn row_to_task(row: &rusqlite::Row<'_>) -> rusqlite::Result<Task> {
    let scope_json: String = row.get(5)?;
    let deps_json: String = row.get(7)?;
    let doc_refs_json: String = row.get(9)?;
    let dur: i64 = row.get(10)?;
    let reviewers_json: String = row.get(18)?;
    let owner_only: i64 = row.get(21)?;
    Ok(Task {
        id: row.get(0)?,
        kind: row.get(1)?,
        title: row.get(2)?,
        status: row.get(3)?,
        owner: row.get(4)?,
        scope: serde_json::from_str(&scope_json).unwrap_or_default(),
        repro_cmd: row.get(6)?,
        depends_on: serde_json::from_str(&deps_json).unwrap_or_default(),
        acceptance: row.get(8)?,
        doc_refs: serde_json::from_str(&doc_refs_json).unwrap_or_default(),
        durable: dur != 0,
        durable_path: None,
        url: row.get(13)?,
        head: row.get(14)?,
        base: row.get(15)?,
        ci: row.get(16)?,
        review: row.get(17)?,
        reviewers: serde_json::from_str(&reviewers_json).unwrap_or_default(),
        writer: row.get(19)?,
        observed_at: row.get(20)?,
        owner_only: owner_only != 0,
        updated_at: row.get(11)?,
        updated_by: row.get(12)?,
        active_holds: Vec::new(),
        warnings: Vec::new(),
    })
}

fn row_to_fact(row: &rusqlite::Row<'_>) -> rusqlite::Result<Fact> {
    let scope_json: String = row.get(3)?;
    let evidence_json: Option<String> = row.get(4)?;
    let doc_refs_json: String = row.get(5)?;
    let pinned: i64 = row.get(6)?;
    let dur: i64 = row.get(10)?;
    Ok(Fact {
        id: row.get(0)?,
        key: row.get(1)?,
        statement: row.get(2)?,
        scope: serde_json::from_str(&scope_json).unwrap_or_default(),
        evidence: evidence_json.and_then(|s| serde_json::from_str(&s).ok()),
        doc_refs: serde_json::from_str(&doc_refs_json).unwrap_or_default(),
        pinned: pinned != 0,
        author: row.get(7)?,
        supersedes_id: row.get(8)?,
        superseded_by: row.get(9)?,
        durable: dur != 0,
        durable_path: None,
        created_at: row.get(11)?,
    })
}

fn row_to_message(row: &rusqlite::Row<'_>) -> rusqlite::Result<Message> {
    let to_json: String = row.get(3)?;
    let refs_json: String = row.get(6)?;
    let corrects_json: String = row.get(10)?;
    let retracts_json: String = row.get(11)?;
    Ok(Message {
        seq: row.get(0)?,
        id: row.get(1)?,
        from: row.get(2)?,
        to: serde_json::from_str(&to_json).unwrap_or_default(),
        kind: row.get(4)?,
        body: row.get(5)?,
        refs: serde_json::from_str(&refs_json).unwrap_or_default(),
        thread_id: row.get(7)?,
        reply_to: row.get(8)?,
        created_at: row.get(9)?,
        corrects: serde_json::from_str(&corrects_json).unwrap_or_default(),
        retracts: serde_json::from_str(&retracts_json).unwrap_or_default(),
        corrected_by: row.get(12)?,
        retracted_by: row.get(13)?,
        warnings: Vec::new(),
    })
}

fn row_to_proposal(row: &rusqlite::Row<'_>) -> rusqlite::Result<Proposal> {
    let scope_json: String = row.get(6)?;
    let doc_refs_json: String = row.get(7)?;
    let votes_json: String = row.get(8)?;
    let dur: i64 = row.get(12)?;
    Ok(Proposal {
        id: row.get(0)?,
        key: row.get(1)?,
        title: row.get(2)?,
        body: row.get(3)?,
        author: row.get(4)?,
        thread_id: row.get(5)?,
        scope: serde_json::from_str(&scope_json).unwrap_or_default(),
        doc_refs: serde_json::from_str(&doc_refs_json).unwrap_or_default(),
        votes: serde_json::from_str(&votes_json).unwrap_or_default(),
        round: row.get(9)?,
        max_rounds: row.get(10)?,
        status: row.get(11)?,
        durable: dur != 0,
        durable_path: None,
        created_at: row.get(13)?,
        updated_at: row.get(14)?,
    })
}

impl Store {
    pub fn set_hold(
        &self,
        holder: &str,
        raw_target: &str,
        raw_reason: &str,
        until: Option<&str>,
        allow_secret_like: bool,
        repo_root: Option<&Path>,
    ) -> Result<Hold, AppError> {
        let target = Self::normalize_hold_target(raw_target, repo_root)?;
        let reason = guard_text(
            "reason",
            raw_reason.trim(),
            &self.config.security,
            allow_secret_like,
        )?;
        if reason.is_empty() {
            return Err(AppError::InvalidInput(
                "hold `--reason` cannot be empty".into(),
            ));
        }
        let now = now_utc();
        let now_str = fmt_ts(now);
        let until_at = until
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|u| Self::parse_hold_until(u, now))
            .transpose()?;

        self.expire_lapsed_holds(now)?;

        // Update existing active hold by the same holder on the same target if present.
        let existing_id: Option<String> = self
            .conn
            .query_row(
                "SELECT id FROM holds WHERE status = 'active' AND target = ?1 AND holder = ?2 LIMIT 1",
                params![target, holder],
                |row| row.get(0),
            )
            .optional()?;

        let id = match existing_id {
            Some(eid) => {
                self.conn.execute(
                    "UPDATE holds SET reason = ?2, until_at = ?3 WHERE id = ?1",
                    params![eid, reason, until_at],
                )?;
                eid
            }
            None => {
                let nid = new_ulid();
                self.conn.execute(
                    "INSERT INTO holds (id, target, holder, reason, until_at, status, created_at, cleared_at, cleared_by)
                     VALUES (?1, ?2, ?3, ?4, ?5, 'active', ?6, NULL, NULL)",
                    params![nid, target, holder, reason, until_at, now_str],
                )?;
                nid
            }
        };

        self.append_event(
            holder,
            "hold.set",
            Some(&id),
            &serde_json::json!({
                "id": id,
                "target": target,
                "holder": holder,
                "reason": reason,
                "until_at": until_at,
            }),
        )?;

        Ok(Hold {
            id,
            target,
            holder: holder.to_string(),
            reason,
            until_at,
            status: "active".to_string(),
            created_at: now_str.clone(),
            cleared_at: None,
            cleared_by: None,
            age: format_relative_age(&now_str, now),
        })
    }

    pub fn release_hold(
        &self,
        actor: &str,
        target_or_id: &str,
        repo_root: Option<&Path>,
    ) -> Result<usize, AppError> {
        let trimmed = target_or_id.trim();
        if trimmed.is_empty() {
            return Err(AppError::InvalidInput(
                "hold target or id cannot be empty".into(),
            ));
        }
        let now = now_utc();
        let now_str = fmt_ts(now);
        self.expire_lapsed_holds(now)?;

        let norm =
            Self::normalize_hold_target(trimmed, repo_root).unwrap_or_else(|_| trimmed.to_string());
        let active = self.list_holds(false, None, repo_root)?;
        let mut released = 0usize;
        for h in active {
            if h.id == trimmed || action_targets_match(&h.target, &norm) {
                let n = self.conn.execute(
                    "UPDATE holds SET status = 'cleared', cleared_at = ?2, cleared_by = ?3 WHERE id = ?1 AND status = 'active'",
                    params![h.id, now_str, actor],
                )?;
                if n > 0 {
                    released += n;
                    self.append_event(
                        actor,
                        "hold.cleared",
                        Some(&h.id),
                        &serde_json::json!({ "id": h.id, "target": h.target, "cleared_by": actor }),
                    )?;
                }
            }
        }
        Ok(released)
    }

    pub fn list_holds(
        &self,
        include_inactive: bool,
        target_filter: Option<&str>,
        repo_root: Option<&Path>,
    ) -> Result<Vec<Hold>, AppError> {
        let now = now_utc();
        self.expire_lapsed_holds(now)?;

        let sql = if include_inactive {
            "SELECT id, target, holder, reason, until_at, status, created_at, cleared_at, cleared_by FROM holds ORDER BY created_at DESC"
        } else {
            "SELECT id, target, holder, reason, until_at, status, created_at, cleared_at, cleared_by FROM holds WHERE status = 'active' ORDER BY created_at DESC"
        };
        let mut stmt = self.conn.prepare(sql)?;
        let mut rows = stmt
            .query_map([], |row| {
                let created_at: String = row.get(6)?;
                let age = format_relative_age(&created_at, now);
                Ok(Hold {
                    id: row.get(0)?,
                    target: row.get(1)?,
                    holder: row.get(2)?,
                    reason: row.get(3)?,
                    until_at: row.get(4)?,
                    status: row.get(5)?,
                    created_at,
                    cleared_at: row.get(7)?,
                    cleared_by: row.get(8)?,
                    age,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;

        if let Some(raw_filter) = target_filter.map(str::trim).filter(|s| !s.is_empty()) {
            let norm = Self::normalize_hold_target(raw_filter, repo_root)
                .unwrap_or_else(|_| raw_filter.to_string());
            rows.retain(|h| h.id == raw_filter || action_targets_match(&h.target, &norm));
        }
        Ok(rows)
    }

    pub fn holds_matching_targets(
        &self,
        targets: &[String],
        exclude_holder: Option<&str>,
        repo_root: Option<&Path>,
    ) -> Result<Vec<Hold>, AppError> {
        if targets.is_empty() {
            return Ok(Vec::new());
        }
        let active = self.list_holds(false, None, repo_root)?;
        if active.is_empty() {
            return Ok(Vec::new());
        }

        let mut expanded: Vec<String> = targets.to_vec();
        if let Ok(open_tasks) = self.list_tasks(false) {
            for t in open_tasks {
                let linked = targets.iter().any(|cand| {
                    cand == &t.id
                        || t.url
                            .as_deref()
                            .is_some_and(|u| action_targets_match(u, cand))
                        || t.scope.iter().any(|s| action_targets_match(s, cand))
                });
                if linked {
                    expanded.push(t.id.clone());
                    if let Some(ref u) = t.url {
                        expanded.push(u.clone());
                    }
                    expanded.extend(t.scope);
                }
            }
        }

        let excl = exclude_holder.map(|h| h.trim().trim_start_matches('@'));
        let mut matched = Vec::new();
        for h in active {
            if let Some(eh) = excl {
                if h.holder.trim().trim_start_matches('@') == eh {
                    continue;
                }
            }
            if expanded.iter().any(|t| action_targets_match(&h.target, t)) {
                matched.push(h);
            }
        }
        Ok(matched)
    }

    fn active_holds_for_task_parts(
        &self,
        task_id: &str,
        url: Option<&str>,
        scope: &[String],
        repo_root: Option<&Path>,
    ) -> Result<Vec<Hold>, AppError> {
        let mut targets = vec![task_id.to_string()];
        if let Some(u) = url {
            targets.push(u.to_string());
        }
        targets.extend(scope.iter().cloned());
        self.holds_matching_targets(&targets, None, repo_root)
    }

    fn expire_lapsed_holds(&self, now: DateTime<Utc>) -> Result<(), AppError> {
        let now_str = fmt_ts(now);
        self.conn.execute(
            "UPDATE holds SET status = 'expired' WHERE status = 'active' AND until_at IS NOT NULL AND until_at < ?1",
            params![now_str],
        )?;
        Ok(())
    }

    fn normalize_hold_target(raw: &str, repo_root: Option<&Path>) -> Result<String, AppError> {
        let t = raw.trim();
        if t.is_empty() {
            return Err(AppError::InvalidInput("hold target cannot be empty".into()));
        }
        if let Some(num) = t.strip_prefix("pr#") {
            let trimmed = num.trim();
            if !trimmed.is_empty() && trimmed.chars().all(|c| c.is_ascii_digit()) {
                return Ok(format!("pr:{trimmed}"));
            }
        }
        normalize_scope_target(t, repo_root)
    }

    fn parse_hold_until(raw: &str, now: DateTime<Utc>) -> Result<String, AppError> {
        let trimmed = raw.trim();
        if let Ok(ts) = parse_ts(trimmed) {
            return Ok(fmt_ts(ts));
        }
        let lower = trimmed.to_ascii_lowercase();
        let (num_part, unit) = lower.split_at(lower.len().saturating_sub(1));
        if let Ok(val) = num_part.parse::<i64>() {
            if val > 0 {
                let dur = match unit {
                    "s" => Some(Duration::seconds(val)),
                    "m" => Some(Duration::minutes(val)),
                    "h" => Some(Duration::hours(val)),
                    "d" => Some(Duration::days(val)),
                    "w" => Some(Duration::weeks(val)),
                    _ => None,
                };
                if let Some(d) = dur {
                    return Ok(fmt_ts(now + d));
                }
            }
        }
        Err(AppError::InvalidInput(format!(
            "invalid hold `--until` value `{raw}`; expected RFC3339 timestamp or duration like `30m`, `4h`, `2d`"
        )))
    }
}

#[derive(Debug, Clone)]
pub struct BoardQuery<'a> {
    pub project_id: &'a str,
    pub owner: Option<&'a str>,
    pub include_done: bool,
    pub since_seq: Option<i64>,
    pub include_unattended_changes: bool,
    pub limit: Option<usize>,
}

#[derive(Debug, Clone)]
pub struct ActionRecordRequest {
    pub kind: String,
    pub target: String,
    pub actor: String,
    pub sha: Option<String>,
    pub claim_id: Option<String>,
    pub note: Option<String>,
    pub by_request: Option<String>,
    pub planned: bool,
    pub allow_secret_like: bool,
    pub override_hold: bool,
}

fn row_to_action(row: &rusqlite::Row<'_>) -> rusqlite::Result<ActionRecord> {
    Ok(ActionRecord {
        id: row.get(0)?,
        seq: row.get(1)?,
        kind: row.get(2)?,
        target: row.get(3)?,
        actor: row.get(4)?,
        sha: row.get(5)?,
        claim_id: row.get(6)?,
        note: row.get(7)?,
        by_request: row.get(8)?,
        status: row.get(9)?,
        planned_at: row.get(10)?,
        completed_at: row.get(11)?,
        created_at: row.get(12)?,
    })
}

fn extract_pr_number(s: &str) -> Option<&str> {
    let trimmed = s.trim();
    if let Some(rest) = trimmed.strip_prefix("pr:") {
        let num = rest.trim_start_matches('#');
        if !num.is_empty() && num.chars().all(|c| c.is_ascii_digit()) {
            return Some(num);
        }
    }
    if is_url(trimmed) {
        if let Some((_, tail)) = trimmed.rsplit_once("/pull/") {
            let num = tail.split(['?', '#', '/']).next().unwrap_or("");
            if !num.is_empty() && num.chars().all(|c| c.is_ascii_digit()) {
                return Some(num);
            }
        }
    }
    None
}

pub fn action_targets_match(a: &str, b: &str) -> bool {
    let at = a.trim();
    let bt = b.trim();
    if at.is_empty() || bt.is_empty() {
        return false;
    }
    if at == bt {
        return true;
    }
    if let (Some(pa), Some(pb)) = (extract_pr_number(at), extract_pr_number(bt)) {
        if pa == pb {
            return true;
        }
    }
    let na = normalize_scope_target(at, None).unwrap_or_else(|_| at.to_string());
    let nb = normalize_scope_target(bt, None).unwrap_or_else(|_| bt.to_string());
    na == nb || globs_overlap(&na, &nb)
}

/// Drops messages a hook alert must not present as current: withdrawn ones, and ones replaced
/// by a correction that is in the same alert. A message whose correction is not in `msgs`
/// stays, and [`correction_tags`] marks it. Mirrors the folding the brief does.
fn fold_superseded(msgs: Vec<Message>) -> Vec<Message> {
    let present: std::collections::HashSet<i64> = msgs.iter().map(|m| m.seq).collect();
    msgs.into_iter()
        .filter(|m| {
            m.retracted_by.is_none() && !m.corrected_by.is_some_and(|c| present.contains(&c))
        })
        .collect()
}

fn correction_tags(m: &Message) -> String {
    crate::brief::format_msg_correction_tags(
        &m.corrects,
        &m.retracts,
        m.corrected_by,
        m.retracted_by,
    )
}
