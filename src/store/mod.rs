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
use crate::security::{guard_list, guard_opt_text, guard_text};
use crate::util::{
    atomic_write, canonical_str, fmt_ts, format_relative_age, glob_covers, globs_overlap,
    globs_overlap_with_exclusions, is_link, is_url, is_virtual_target, new_ulid,
    normalize_claim_target, normalize_repo_path, normalize_scope_target, now_utc, parse_ts,
};
use chrono::{DateTime, Duration, Utc};
use rusqlite::{params, Connection, OptionalExtension, Transaction, TransactionBehavior};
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

pub(crate) fn sanitize_slug(input: &str, max_len: usize) -> String {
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
/// 2. The shared store the user picked for this clone in `~/.parley/config.toml`
/// 3. `config.project_id` in `.parley/config.toml`
/// 4. Normalized Git `origin` remote URL -> `<repo_name>-<8-char-sha256>`
/// 5. Git root commit SHA -> `git-<first-12-chars>`
/// 6. Fallback -> `<dir_slug>-<8-char-sha256-of-canonical-path>`
pub fn derive_project_id(config: &Config, git: Option<&GitContext>, cwd: &Path) -> String {
    if let Ok(env_proj) = std::env::var("PARLEY_PROJECT") {
        let trimmed = env_proj.trim();
        if !trimmed.is_empty() {
            return sanitize_slug(trimmed, 48);
        }
    }
    if let Some(ref shared) = config.shared_store {
        return shared.clone();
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
        .map(PathBuf::from)
        .filter(|home| home.is_absolute())
}

/// `<root>/.parley/local`, the store kept inside a project folder. Every part has to be a real
/// folder or file, so that a project's store is always its own.
pub fn folder_store_dir(root: &Path) -> Result<PathBuf, AppError> {
    let durable = root.join(".parley");
    let local = durable.join("local");
    let entries = std::fs::read_dir(&local).into_iter().flatten().flatten();
    let linked = [durable, local.clone()]
        .into_iter()
        .chain(entries.map(|entry| entry.path()))
        .find(|path| is_link(path));
    match linked {
        Some(path) => Err(AppError::InvalidInput(format!(
            "{} is a link, so the store in .parley/local is not used; replace it with a real \
             file or folder, or pick a store yourself with --store or PARLEY_DIR",
            path.display()
        ))),
        None => Ok(local),
    }
}

/// A store folder named explicitly: the `--store` override, then `PARLEY_DIR`.
fn explicit_store_dir(override_dir: Option<&Path>) -> Option<PathBuf> {
    if let Some(dir) = override_dir {
        return Some(dir.to_path_buf());
    }
    let env_dir = std::env::var("PARLEY_DIR").ok()?;
    let trimmed = env_dir.trim();
    (!trimmed.is_empty()).then(|| PathBuf::from(trimmed))
}

/// `<home>/.local/share/parley/projects/<name>` when the user listed this clone under
/// `[shared_stores]` in their own config. Nothing in the repository can select it.
fn shared_store_dir(config: &Config, home_override: Option<&Path>) -> Option<PathBuf> {
    let name = config.shared_store.as_deref()?;
    Some(
        resolve_home_dir(home_override)?
            .join(".local")
            .join("share")
            .join("parley")
            .join("projects")
            .join(name),
    )
}

/// The clone's own store folder, found without reading any config:
/// 1. Explicit `--store` override
/// 2. `PARLEY_DIR` env var
/// 3. `<git.common_dir>/parley`
/// 4. `<cwd>/.parley/local` in a folder without git
///
/// The `parley enable`/`disable` markers live here, so both work whatever the config files say.
/// The answer never depends on whether the folder can be written to: agents that ended up in
/// different stores would not see each other's claims.
pub fn local_store_location(
    override_dir: Option<&Path>,
    cwd: &Path,
    git: Option<&GitContext>,
) -> Result<PathBuf, AppError> {
    if let Some(dir) = explicit_store_dir(override_dir) {
        return Ok(dir);
    }
    match git {
        Some(g) => Ok(g.common_dir.join("parley")),
        None => folder_store_dir(cwd),
    }
}

/// The live store folder: an explicit one, then the shared store the user picked for this
/// clone, then the clone's own ([`local_store_location`]). Touches nothing on disk.
pub fn store_location(
    override_dir: Option<&Path>,
    cwd: &Path,
    git: Option<&GitContext>,
    config: &Config,
    home_override: Option<&Path>,
) -> Result<PathBuf, AppError> {
    if let Some(dir) = explicit_store_dir(override_dir) {
        return Ok(dir);
    }
    match shared_store_dir(config, home_override) {
        Some(dir) => Ok(dir),
        None => local_store_location(None, cwd, git),
    }
}

/// [`store_location`], created if needed and checked to be writable.
pub fn resolve_store_dir(
    override_dir: Option<&Path>,
    cwd: &Path,
    git: Option<&GitContext>,
    config: &Config,
    home_override: Option<&Path>,
) -> Result<PathBuf, AppError> {
    let dir = store_location(override_dir, cwd, git, config, home_override)?;
    require_writable(&dir)?;
    Ok(dir)
}

/// [`store_location`] if there is a store already. Creates nothing.
pub fn resolve_existing_store_dir(
    override_dir: Option<&Path>,
    cwd: &Path,
    git: Option<&GitContext>,
    config: &Config,
    home_override: Option<&Path>,
) -> Option<PathBuf> {
    store_location(override_dir, cwd, git, config, home_override)
        .ok()
        .filter(|dir| dir.join("state.db").is_file())
}

/// Creates a folder for a store that only its owner can open. One that exists stays as it is.
pub(crate) fn create_store_dir(dir: &Path) -> std::io::Result<()> {
    if dir.is_dir() {
        return Ok(());
    }
    if let Some(parent) = dir.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let mut builder = std::fs::DirBuilder::new();
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    match builder.create(dir) {
        // Another agent was faster.
        Err(_) if dir.is_dir() => Ok(()),
        done => done,
    }
}

/// Creates the store folder if needed and makes sure that this process can write to it.
pub fn require_writable(dir: &Path) -> Result<(), AppError> {
    let probe = dir.join(format!(".probe-{}", new_ulid()));
    create_store_dir(dir)
        .and_then(|()| std::fs::write(&probe, b""))
        .map_err(|cause| AppError::StoreUnwritable {
            dir: dir.to_path_buf(),
            cause,
        })?;
    let _ = std::fs::remove_file(&probe);
    Ok(())
}

/// Switches the store to write-ahead logging, or to a plain journal where the filesystem
/// can't do that. Being busy is neither: SQLite does not wait for this lock by itself, and
/// several agents often open a new store together.
fn enter_wal_mode(conn: &Connection) -> Result<String, AppError> {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        match conn.query_row("PRAGMA journal_mode = WAL;", [], |row| {
            row.get::<_, String>(0)
        }) {
            Ok(mode) if mode.eq_ignore_ascii_case("wal") => {
                let _ = conn.execute_batch("PRAGMA synchronous = NORMAL;");
                return Ok("WAL".to_string());
            }
            Err(err) if crate::shared_pool::is_sqlite_busy(&err) => {
                if std::time::Instant::now() >= deadline {
                    return Err(err.into());
                }
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            _ => {
                let _ = conn.execute_batch("PRAGMA journal_mode = DELETE;");
                return Ok("DELETE".to_string());
            }
        }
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

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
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
    /// `claim` was held before and got a new lease; it is not a new one.
    #[serde(skip)]
    pub renewed: bool,
}

/// What `release` gave up.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ReleaseReport {
    /// Claims that ended.
    pub released_ids: Vec<String>,
    /// Claims that go on without the released part, as they are now.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub partly_released: Vec<Claim>,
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

/// Monotonic SQLite `PRAGMA user_version` stamp for fast-path schema initialization.
/// Bump this whenever tables, columns, or indexes in `init_schema` change.
const SQLITE_USER_VERSION: i64 = 13;

pub struct Store {
    conn: Connection,
    store_dir: PathBuf,
    config: Config,
    journal_mode: String,
    last_swept_ms: std::cell::Cell<Option<i64>>,
}

pub struct WaitPollStep {
    pub ready: Option<WaitResult>,
    pub latest_seq: i64,
    pub proposals: Vec<Proposal>,
    pub upgrade_notice: Option<String>,
}

impl Store {
    pub fn open(store_dir: &Path, config: Config) -> Result<Self, AppError> {
        create_store_dir(store_dir)?;
        let db_path = store_dir.join("state.db");
        let conn = Connection::open(&db_path)?;
        conn.busy_timeout(std::time::Duration::from_millis(5000))?;
        conn.execute_batch("PRAGMA foreign_keys = ON;")?;

        let journal_mode = enter_wal_mode(&conn)?;

        let store = Self {
            conn,
            store_dir: store_dir.to_path_buf(),
            config,
            journal_mode,
            last_swept_ms: std::cell::Cell::new(None),
        };
        store.require_compatible_schema()?;
        store.init_schema()?;
        if !store.is_build_recorded()? {
            store.in_write_tx(|| store.record_build_upgrade_check())?;
        }
        Ok(store)
    }

    /// Runs `f` as one locked step: no other process can write between its reads and its
    /// writes, and it is saved completely or, on an error, not at all. Inside a step that
    /// already runs, `f` joins it.
    pub(crate) fn in_write_tx<T>(
        &self,
        f: impl FnOnce() -> Result<T, AppError>,
    ) -> Result<T, AppError> {
        if !self.conn.is_autocommit() {
            return f();
        }
        let tx = Transaction::new_unchecked(&self.conn, TransactionBehavior::Immediate)?;
        let swept = self.last_swept_ms.get();
        let done = f().and_then(|out| {
            tx.commit()?;
            Ok(out)
        });
        if done.is_err() {
            // A sweep inside this step was undone with it.
            self.last_swept_ms.set(swept);
        }
        done
    }

    /// Refuses a store that a newer parley has made unreadable for this build.
    fn require_compatible_schema(&self) -> Result<(), AppError> {
        let has_meta: bool = self
            .conn
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'meta')",
                [],
                |row| row.get(0),
            )
            .unwrap_or(false);
        if !has_meta {
            return Ok(());
        }
        let min_req = self
            .get_meta("min_compatible_schema")?
            .and_then(|s| s.parse::<u32>().ok());
        match min_req {
            Some(req) if req > crate::SCHEMA_VERSION => Err(AppError::InvalidInput(format!(
                "store requires schema v{req}, but this parley build ({}) supports up to schema v{}; restart this session on the upgraded binary",
                crate::build_version(),
                crate::SCHEMA_VERSION
            ))),
            _ => Ok(()),
        }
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

    fn is_schema_current(&self) -> bool {
        let user_ver: i64 = self
            .conn
            .query_row("PRAGMA user_version;", [], |row| row.get(0))
            .unwrap_or(0);
        user_ver == SQLITE_USER_VERSION
    }

    fn init_schema(&self) -> Result<(), AppError> {
        if self.is_schema_current() {
            return Ok(());
        }
        self.in_write_tx(|| {
            // Another process may have done it, or gone further, while this one waited.
            self.require_compatible_schema()?;
            if self.is_schema_current() {
                return Ok(());
            }
            self.create_or_upgrade_schema()
        })
    }

    fn create_or_upgrade_schema(&self) -> Result<(), AppError> {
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
        self.ensure_column("resource_queues", "notified_at", "TEXT")?;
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
        self.conn
            .execute_batch(&format!("PRAGMA user_version = {SQLITE_USER_VERSION};"))?;
        Ok(())
    }

    /// True when `record_build_upgrade_check` has nothing to write.
    fn is_build_recorded(&self) -> Result<bool, AppError> {
        let build = self.get_meta("latest_build")?;
        let rank = self.get_meta("latest_build_rank")?;
        let build_known = match (build, rank) {
            (None, _) => false,
            (Some(b), None) => b == crate::build_version(),
            (Some(b), Some(r)) => b == crate::build_version() || crate::build_rank() <= r,
        };
        let sweep = self
            .get_meta("sweep_rules_version")?
            .and_then(|s| s.parse::<u32>().ok())
            .unwrap_or(0);
        Ok(build_known && crate::SWEEP_RULES_VERSION <= sweep)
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
        let now_ms = now.timestamp_millis();
        if let Some(prev_ms) = self.last_swept_ms.get() {
            if now_ms >= prev_ms && (now_ms - prev_ms) < 500 {
                return Ok(());
            }
        }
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
            // Checked again on write: the agent may have come back since the list was read.
            let n = self.conn.execute(
                "UPDATE sessions SET status = 'expired' WHERE agent_id = ?1 \
                 AND status IN ('active', 'stale') AND lease_expires_at < ?2",
                params![agent_id, cutoff],
            )?;
            if n > 0 {
                self.append_event(
                    "system",
                    "session.expired",
                    Some(&agent_id),
                    &serde_json::json!({ "agent_id": agent_id, "sweeper_build": sweeper_build }),
                )?;
            }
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
                "UPDATE claims SET status = 'expired', ended_at = ?2, ended_by = 'system' \
                 WHERE id = ?1 AND status IN ('active', 'stale') AND lease_expires_at < ?3 \
                 AND agent_id NOT IN (SELECT agent_id FROM sessions WHERE status IN ('blocked', 'away'))",
                params![claim_id, ended_at_str, cutoff],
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
            }
        }

        self.settle_resource_queues(now)?;
        self.sweep_handoffs(now)?;
        self.sweep_release_requests(now)?;
        self.last_swept_ms.set(Some(now_ms));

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
            let n = self.conn.execute(
                "UPDATE handoffs SET status = 'expired', payload_json = ?2 WHERE id = ?1 AND status = 'pending'",
                params![h.id, updated_json],
            )?;
            if n == 0 {
                continue;
            }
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
}

mod actions_holds;
mod claims;
mod facts_messages_proposals;
mod handoffs_alerts;
mod sessions;
mod tasks_board;
mod windows;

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

/// Commands that a handoff reports, checked like its other texts.
fn guard_verified(
    commands: Vec<VerifiedCommand>,
    cfg: &crate::config::SecurityConfig,
    allow_secret_like: bool,
) -> Result<Vec<VerifiedCommand>, AppError> {
    commands
        .into_iter()
        .map(|mut v| {
            v.command = guard_text("verified", &v.command, cfg, allow_secret_like)?;
            v.commit = guard_opt_text("verified", v.commit, cfg, allow_secret_like)?;
            Ok(v)
        })
        .collect()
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_schema_user_version_fast_path_and_sweep_throttle() {
        let tmp = tempfile::TempDir::new().unwrap();
        let store = Store::open(tmp.path(), Config::default()).unwrap();
        let ver: i64 = store
            .conn
            .query_row("PRAGMA user_version;", [], |row| row.get(0))
            .unwrap();
        assert_eq!(ver, SQLITE_USER_VERSION);
        drop(store);

        // Warm reopen skips schema work and preserves user_version.
        let store2 = Store::open(tmp.path(), Config::default()).unwrap();
        let ver2: i64 = store2
            .conn
            .query_row("PRAGMA user_version;", [], |row| row.get(0))
            .unwrap();
        assert_eq!(ver2, SQLITE_USER_VERSION);

        let now = now_utc();
        store2.sweep_leases(now).unwrap();
        assert!(store2.last_swept_ms.get().is_some());
        let recorded = store2.last_swept_ms.get();
        // Immediate second sweep within 500ms is throttled without updating timestamp.
        store2
            .sweep_leases(now + Duration::milliseconds(100))
            .unwrap();
        assert_eq!(store2.last_swept_ms.get(), recorded);
        // Sweep after >= 500ms runs and updates timestamp.
        store2
            .sweep_leases(now + Duration::milliseconds(600))
            .unwrap();
        assert_ne!(store2.last_swept_ms.get(), recorded);
    }
}
