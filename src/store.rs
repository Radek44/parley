use crate::config::Config;
use crate::error::AppError;
use crate::git::GitContext;
use crate::model::{
    Claim, Conflict, Event, Fact, FactEvidence, Handoff, Message, Proposal, ProposalVote,
    ProposalVoteOutcome, Session, Task, VerifiedCommand, Worker,
};
use crate::security::{guard_opt_text, guard_text};
use crate::util::{
    atomic_write, fmt_ts, globs_overlap, is_virtual_target, new_ulid, normalize_claim_target,
    normalize_repo_path, now_utc, parse_ts,
};
use chrono::{DateTime, Duration, Utc};
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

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
    pub intent: Option<String>,
    pub ttl_seconds: Option<i64>,
    pub force: bool,
    pub strict: bool,
    pub check_only: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ClaimAcquireResult {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub claim: Option<Claim>,
    pub conflicts: Vec<Conflict>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub stolen_ids: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub protected_warnings: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub lane_warnings: Vec<String>,
}

#[derive(Debug, Clone)]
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
    pub updated_by: String,
    pub allow_secret_like: bool,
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

#[derive(Debug, Clone)]
pub struct MessageSendRequest {
    pub from: String,
    pub to: Vec<String>,
    pub kind: String,
    pub body: String,
    pub refs: Vec<String>,
    pub thread_id: Option<String>,
    pub reply_to: Option<String>,
    pub allow_secret_like: bool,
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
    pub created_at: Option<String>,
    pub allow_secret_like: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct CachedGitStatus {
    ts: String,
    paths: Vec<String>,
}

/// A session branch switch as `(from, to)`; `None` means detached HEAD.
pub type BranchChange = (Option<String>, Option<String>);

pub struct Store {
    conn: Connection,
    store_dir: PathBuf,
    config: Config,
    journal_mode: String,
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

        let store = Self {
            conn,
            store_dir: store_dir.to_path_buf(),
            config,
            journal_mode,
        };
        store.init_schema()?;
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
              status           TEXT NOT NULL,
              summary          TEXT,
              joined_at        TEXT NOT NULL,
              last_seen_at     TEXT NOT NULL,
              lease_expires_at TEXT NOT NULL
            );

            CREATE TABLE IF NOT EXISTS claims (
              id               TEXT PRIMARY KEY,
              agent_id         TEXT NOT NULL,
              worktree         TEXT NOT NULL,
              globs_json       TEXT NOT NULL,
              mode             TEXT NOT NULL CHECK (mode IN ('exclusive', 'shared')),
              intent           TEXT,
              status           TEXT NOT NULL,
              created_at       TEXT NOT NULL,
              lease_expires_at TEXT NOT NULL
            );
            CREATE INDEX IF NOT EXISTS idx_claims_status ON claims(status, lease_expires_at);
            CREATE INDEX IF NOT EXISTS idx_claims_agent ON claims(agent_id, status);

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
              updated_at      TEXT NOT NULL,
              updated_by      TEXT NOT NULL
            );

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
              seq         INTEGER NOT NULL UNIQUE,
              id          TEXT PRIMARY KEY,
              sender      TEXT NOT NULL,
              to_json     TEXT NOT NULL,
              kind        TEXT NOT NULL,
              body        TEXT NOT NULL,
              refs_json   TEXT NOT NULL DEFAULT '[]',
              thread_id   TEXT,
              reply_to    TEXT,
              created_at  TEXT NOT NULL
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
              accepted_by    TEXT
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

            CREATE TABLE IF NOT EXISTS workers (
              id                TEXT PRIMARY KEY,
              agent_id          TEXT NOT NULL UNIQUE,
              harness           TEXT NOT NULL,
              model             TEXT,
              role              TEXT,
              capabilities_json TEXT NOT NULL DEFAULT '[]',
              parent_agent_id   TEXT NOT NULL,
              workspace         TEXT NOT NULL,
              branch            TEXT,
              thread_id         TEXT NOT NULL,
              task_id           TEXT,
              native_session_id TEXT,
              pid               INTEGER,
              status            TEXT NOT NULL,
              turns             INTEGER NOT NULL DEFAULT 0,
              permission_mode   TEXT,
              last_prompt       TEXT,
              last_output       TEXT,
              last_error        TEXT,
              log_path          TEXT,
              created_at        TEXT NOT NULL,
              updated_at        TEXT NOT NULL
            );
            CREATE INDEX IF NOT EXISTS idx_workers_parent ON workers(parent_agent_id, status);
            "#,
        )?;

        // Idempotent column migrations for any older v0.1 DBs.
        self.ensure_column("tasks", "kind", "TEXT NOT NULL DEFAULT 'task'")?;
        self.ensure_column("tasks", "scope_json", "TEXT NOT NULL DEFAULT '[]'")?;
        self.ensure_column("tasks", "repro_cmd", "TEXT")?;
        self.ensure_column("tasks", "doc_refs_json", "TEXT NOT NULL DEFAULT '[]'")?;
        self.ensure_column("facts", "doc_refs_json", "TEXT NOT NULL DEFAULT '[]'")?;
        self.ensure_column("facts", "pinned", "INTEGER NOT NULL DEFAULT 0")?;
        self.ensure_column("sessions", "parent_agent_id", "TEXT")?;
        self.ensure_column("sessions", "role", "TEXT")?;
        self.ensure_column(
            "sessions",
            "capabilities_json",
            "TEXT NOT NULL DEFAULT '[]'",
        )?;
        self.ensure_column("messages", "thread_id", "TEXT")?;
        self.ensure_column("messages", "reply_to", "TEXT")?;
        self.conn.execute_batch(
            "CREATE INDEX IF NOT EXISTS idx_messages_thread ON messages(thread_id, seq);",
        )?;
        Ok(())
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
            self.conn.execute(
                "UPDATE claims SET status = 'expired' WHERE agent_id = ?1 AND status IN ('active', 'stale')",
                params![agent_id],
            )?;
            self.append_event(
                "system",
                "session.expired",
                Some(&agent_id),
                &serde_json::json!({ "agent_id": agent_id }),
            )?;
        }

        self.conn.execute(
            "UPDATE claims SET status = 'expired' WHERE status IN ('active', 'stale') AND lease_expires_at < ?1",
            params![cutoff],
        )?;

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
    ) -> Result<Session, AppError> {
        let now = now_utc();
        self.sweep_leases(now)?;

        let ttl = ttl_seconds.unwrap_or(self.config.leases.session_ttl_seconds);
        let now_str = fmt_ts(now);
        let exp_str = fmt_ts(now + Duration::seconds(ttl.max(1)));

        struct ExistingSessionRow {
            status: String,
            joined_at: String,
            model: Option<String>,
            task_id: Option<String>,
            summary: Option<String>,
            parent_agent_id: Option<String>,
            worktree: String,
            branch: Option<String>,
            role: Option<String>,
            capabilities: Vec<String>,
        }
        let existing: Option<ExistingSessionRow> = self
            .conn
            .query_row(
                "SELECT status, joined_at, model, task_id, summary, parent_agent_id, worktree, branch, role, capabilities_json FROM sessions WHERE agent_id = ?1",
                params![agent_id],
                |row| {
                    let caps_json: String = row.get::<_, Option<String>>(9)?.unwrap_or_else(|| "[]".into());
                    Ok(ExistingSessionRow {
                        status: row.get(0)?,
                        joined_at: row.get(1)?,
                        model: row.get(2)?,
                        task_id: row.get(3)?,
                        summary: row.get(4)?,
                        parent_agent_id: row.get(5)?,
                        worktree: row.get(6)?,
                        branch: row.get(7)?,
                        role: row.get(8)?,
                        capabilities: serde_json::from_str(&caps_json).unwrap_or_default(),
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
            joined_at,
            is_new_join,
            final_model,
            final_task,
            final_summary,
            final_parent,
            final_role,
            final_caps,
        ) = match existing {
            Some(prev) => {
                let rejoined = prev.status == "left" || prev.status == "expired";
                (
                    if rejoined {
                        now_str.clone()
                    } else {
                        prev.joined_at
                    },
                    rejoined,
                    model.map(str::to_string).or(prev.model),
                    if rejoined {
                        task_id.map(str::to_string)
                    } else {
                        task_id.map(str::to_string).or(prev.task_id)
                    },
                    if rejoined {
                        summary.map(str::to_string)
                    } else {
                        summary.map(str::to_string).or(prev.summary)
                    },
                    if rejoined {
                        parent_agent_id.map(str::to_string)
                    } else {
                        parent_agent_id.map(str::to_string).or(prev.parent_agent_id)
                    },
                    if rejoined { None } else { prev.role },
                    if rejoined {
                        Vec::new()
                    } else {
                        prev.capabilities
                    },
                )
            }
            None => (
                now_str.clone(),
                true,
                model.map(str::to_string),
                task_id.map(str::to_string),
                summary.map(str::to_string),
                parent_agent_id.map(str::to_string),
                None,
                Vec::new(),
            ),
        };

        let final_caps_json = serde_json::to_string(&final_caps)
            .map_err(|e| AppError::Internal(anyhow::anyhow!(e)))?;
        self.conn.execute(
            r#"
            INSERT INTO sessions (agent_id, harness, model, worktree, branch, task_id, parent_agent_id, role, capabilities_json, status, summary, joined_at, last_seen_at, lease_expires_at)
            VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, 'active', ?10, ?11, ?12, ?13)
            ON CONFLICT(agent_id) DO UPDATE SET
              harness = excluded.harness,
              model = excluded.model,
              worktree = excluded.worktree,
              branch = excluded.branch,
              task_id = excluded.task_id,
              parent_agent_id = excluded.parent_agent_id,
              role = excluded.role,
              capabilities_json = excluded.capabilities_json,
              status = 'active',
              summary = excluded.summary,
              joined_at = excluded.joined_at,
              last_seen_at = excluded.last_seen_at,
              lease_expires_at = excluded.lease_expires_at
            "#,
            params![
                agent_id,
                harness,
                final_model,
                worktree,
                branch,
                final_task,
                final_parent,
                final_role,
                final_caps_json,
                final_summary,
                joined_at,
                now_str,
                exp_str
            ],
        )?;

        if renew_claims {
            let claim_exp =
                fmt_ts(now + Duration::seconds(self.config.leases.claim_ttl_seconds.max(1)));
            self.conn.execute(
                "UPDATE claims SET lease_expires_at = ?1, status = 'active' WHERE agent_id = ?2 AND status IN ('active', 'stale')",
                params![claim_exp, agent_id],
            )?;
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
                "harness": harness,
                "branch": branch,
                "task_id": final_task,
                "parent_agent_id": final_parent
            }),
        )?;

        Ok(Session {
            agent_id: agent_id.to_string(),
            harness: harness.to_string(),
            model: final_model,
            worktree: worktree.to_string(),
            branch: branch.map(str::to_string),
            task_id: final_task,
            parent_agent_id: final_parent,
            role: final_role,
            capabilities: final_caps,
            status: "active".to_string(),
            summary: final_summary,
            joined_at,
            last_seen_at: now_str,
            lease_expires_at: exp_str,
        })
    }

    pub fn set_session_profile(
        &self,
        agent_id: &str,
        role: Option<&str>,
        capabilities: &[String],
    ) -> Result<(), AppError> {
        if role.is_none() && capabilities.is_empty() {
            return Ok(());
        }
        let caps_json = if capabilities.is_empty() {
            None
        } else {
            Some(
                serde_json::to_string(capabilities)
                    .map_err(|e| AppError::Internal(anyhow::anyhow!(e)))?,
            )
        };
        self.conn.execute(
            "UPDATE sessions SET role = COALESCE(?2, role), capabilities_json = COALESCE(?3, capabilities_json) WHERE agent_id = ?1",
            params![agent_id, role, caps_json],
        )?;
        Ok(())
    }

    pub fn leave_session(&self, agent_id: &str, summary: Option<&str>) -> Result<usize, AppError> {
        let now_str = fmt_ts(now_utc());
        let released = self.conn.execute(
            "UPDATE claims SET status = 'released' WHERE agent_id = ?1 AND status IN ('active', 'stale')",
            params![agent_id],
        )?;
        self.conn.execute(
            "UPDATE sessions SET status = 'left', last_seen_at = ?2, summary = COALESCE(?3, summary) WHERE agent_id = ?1",
            params![agent_id, now_str, summary],
        )?;
        self.append_event(
            agent_id,
            "session.left",
            Some(agent_id),
            &serde_json::json!({ "released_claims": released, "summary": summary }),
        )?;
        Ok(released)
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
        let n = self.conn.execute(
            "UPDATE sessions SET last_seen_at = ?1, lease_expires_at = ?2 \
             WHERE agent_id = ?3 AND status = 'active' AND worktree = ?4 AND branch IS ?5",
            params![fmt_ts(now), exp, agent_id, worktree, branch],
        )?;
        Ok(n > 0)
    }

    pub fn list_sessions(&self, include_inactive: bool) -> Result<Vec<Session>, AppError> {
        let now = now_utc();
        self.sweep_leases(now)?;

        let sql = if include_inactive {
            "SELECT agent_id, harness, model, worktree, branch, task_id, status, summary, joined_at, last_seen_at, lease_expires_at, parent_agent_id, role, capabilities_json FROM sessions ORDER BY last_seen_at DESC"
        } else {
            "SELECT agent_id, harness, model, worktree, branch, task_id, status, summary, joined_at, last_seen_at, lease_expires_at, parent_agent_id, role, capabilities_json FROM sessions WHERE status IN ('active', 'stale') ORDER BY last_seen_at DESC"
        };
        let mut stmt = self.conn.prepare(sql)?;
        let rows = stmt
            .query_map([], |row| {
                let caps_json: String = row
                    .get::<_, Option<String>>(13)?
                    .unwrap_or_else(|| "[]".into());
                Ok(Session {
                    agent_id: row.get(0)?,
                    harness: row.get(1)?,
                    model: row.get(2)?,
                    worktree: row.get(3)?,
                    branch: row.get(4)?,
                    task_id: row.get(5)?,
                    status: row.get(6)?,
                    summary: row.get(7)?,
                    joined_at: row.get(8)?,
                    last_seen_at: row.get(9)?,
                    lease_expires_at: row.get(10)?,
                    parent_agent_id: row.get(11)?,
                    role: row.get(12)?,
                    capabilities: serde_json::from_str(&caps_json).unwrap_or_default(),
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;

        let mut out = Vec::new();
        for mut s in rows {
            s.status = self.effective_status(&s.status, &s.lease_expires_at, now);
            if include_inactive || s.status == "active" || s.status == "stale" {
                out.push(s);
            }
        }
        Ok(out)
    }

    pub fn list_claims(&self, include_inactive: bool) -> Result<Vec<Claim>, AppError> {
        let now = now_utc();
        self.sweep_leases(now)?;

        let sql = if include_inactive {
            "SELECT id, agent_id, worktree, globs_json, mode, intent, status, created_at, lease_expires_at FROM claims ORDER BY created_at DESC"
        } else {
            "SELECT id, agent_id, worktree, globs_json, mode, intent, status, created_at, lease_expires_at FROM claims WHERE status IN ('active', 'stale') ORDER BY created_at DESC"
        };
        let mut stmt = self.conn.prepare(sql)?;
        let rows = stmt
            .query_map([], |row| {
                let globs_json: String = row.get(3)?;
                let globs: Vec<String> = serde_json::from_str(&globs_json).unwrap_or_default();
                Ok(Claim {
                    id: row.get(0)?,
                    agent_id: row.get(1)?,
                    worktree: row.get(2)?,
                    globs,
                    mode: row.get(4)?,
                    intent: row.get(5)?,
                    status: row.get(6)?,
                    created_at: row.get(7)?,
                    lease_expires_at: row.get(8)?,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;

        let mut out = Vec::new();
        for mut c in rows {
            c.status = self.effective_status(&c.status, &c.lease_expires_at, now);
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
            let mut overlapping = Vec::new();
            for inc in incoming_globs {
                for existing in &claim.globs {
                    if globs_overlap(inc, existing) {
                        overlapping.push(existing.clone());
                    }
                }
            }
            overlapping.sort();
            overlapping.dedup();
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
        let mode = req.mode.to_ascii_lowercase();
        if mode != "exclusive" && mode != "shared" {
            return Err(AppError::InvalidInput(format!(
                "invalid claim mode `{mode}`; expected `exclusive` or `shared`"
            )));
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

        let conflicts = self.find_conflicts_for_globs(&req.agent_id, &norm_globs, &mode)?;
        let lane_warnings = self.compute_lane_warnings(&req.agent_id, &norm_globs, repo_root)?;
        let strict = req.strict || self.config.claims.is_strict();
        let has_blocking = conflicts
            .iter()
            .any(|c| c.owner_status == "active" && (c.mode == "exclusive" || mode == "exclusive"));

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
                stolen_ids: Vec::new(),
                protected_warnings,
                lane_warnings,
            });
        }

        if strict && !req.force && has_blocking {
            return Err(AppError::StrictConflict {
                message: format!(
                    "strict claim rejected: overlaps with {} active claim(s); pass --force to override",
                    conflicts.len()
                ),
                conflicts,
            });
        }

        let mut stolen_ids = Vec::new();
        if req.force && !conflicts.is_empty() {
            for c in &conflicts {
                self.conn.execute(
                    "UPDATE claims SET status = 'stolen' WHERE id = ?1",
                    params![c.claim_id],
                )?;
                stolen_ids.push(c.claim_id.clone());
                self.append_event(
                    &req.agent_id,
                    "claim.stolen",
                    Some(&c.claim_id),
                    &serde_json::json!({
                        "displaced_agent": c.owner,
                        "globs": c.overlapping_globs,
                        "intent": req.intent
                    }),
                )?;
                let _ = self.send_message(MessageSendRequest {
                    from: req.agent_id.clone(),
                    to: vec![format!("@{}", c.owner)],
                    kind: "warning".to_string(),
                    body: format!(
                        "Claim {} ({}) was force-taken by {} ({}).",
                        c.claim_id,
                        c.overlapping_globs.join(", "),
                        req.agent_id,
                        req.intent.as_deref().unwrap_or("no intent given")
                    ),
                    refs: c.overlapping_globs.clone(),
                    thread_id: None,
                    reply_to: None,
                    allow_secret_like: true,
                });
            }
        }

        let ttl = req
            .ttl_seconds
            .unwrap_or(self.config.leases.claim_ttl_seconds)
            .max(1);
        let now_str = fmt_ts(now);
        let exp_str = fmt_ts(now + Duration::seconds(ttl));
        let globs_json = serde_json::to_string(&norm_globs)
            .map_err(|e| AppError::Internal(anyhow::anyhow!(e)))?;

        let existing_same: Option<String> = self
            .conn
            .query_row(
                "SELECT id FROM claims WHERE agent_id = ?1 AND globs_json = ?2 AND mode = ?3 AND status IN ('active', 'stale') LIMIT 1",
                params![req.agent_id, globs_json, mode],
                |row| row.get(0),
            )
            .optional()?;

        let claim = if let Some(existing_id) = existing_same {
            self.conn.execute(
                "UPDATE claims SET status = 'active', intent = COALESCE(?2, intent), lease_expires_at = ?3, worktree = ?4 WHERE id = ?1",
                params![existing_id, req.intent, exp_str, req.worktree],
            )?;
            Claim {
                id: existing_id,
                agent_id: req.agent_id,
                worktree: req.worktree,
                globs: norm_globs,
                mode,
                intent: req.intent,
                status: "active".to_string(),
                created_at: now_str,
                lease_expires_at: exp_str,
            }
        } else {
            let id = new_ulid();
            self.conn.execute(
                "INSERT INTO claims (id, agent_id, worktree, globs_json, mode, intent, status, created_at, lease_expires_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, 'active', ?7, ?8)",
                params![id, req.agent_id, req.worktree, globs_json, mode, req.intent, now_str, exp_str],
            )?;
            self.append_event(
                &req.agent_id,
                "claim.acquired",
                Some(&id),
                &serde_json::json!({ "globs": norm_globs, "mode": mode, "intent": req.intent }),
            )?;
            Claim {
                id,
                agent_id: req.agent_id,
                worktree: req.worktree,
                globs: norm_globs,
                mode,
                intent: req.intent,
                status: "active".to_string(),
                created_at: now_str,
                lease_expires_at: exp_str,
            }
        };

        let remaining_conflicts = if req.force { Vec::new() } else { conflicts };
        Ok(ClaimAcquireResult {
            claim: Some(claim),
            conflicts: remaining_conflicts,
            stolen_ids,
            protected_warnings,
            lane_warnings,
        })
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
                    "UPDATE claims SET status = 'released' WHERE id = ?1",
                    params![c.id],
                )?;
                self.append_event(
                    agent_id,
                    "claim.released",
                    Some(&c.id),
                    &serde_json::json!({ "globs": c.globs }),
                )?;
                released_ids.push(c.id);
            }
        }
        Ok(released_ids)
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
                    norm.push(normalize_claim_target(&s, repo_root)?);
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
        let updated_at = fmt_ts(now_utc());
        let scope_json =
            serde_json::to_string(&scope).map_err(|e| AppError::Internal(anyhow::anyhow!(e)))?;
        let depends_json = serde_json::to_string(&depends_on)
            .map_err(|e| AppError::Internal(anyhow::anyhow!(e)))?;
        let doc_refs_json =
            serde_json::to_string(&doc_refs).map_err(|e| AppError::Internal(anyhow::anyhow!(e)))?;

        self.conn.execute(
            r#"
            INSERT INTO tasks (id, kind, title, status, owner, scope_json, repro_cmd, depends_on_json, acceptance, doc_refs_json, durable, updated_at, updated_by)
            VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)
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
            updated_at,
            updated_by: req.updated_by,
        })
    }

    pub fn get_task(&self, id: &str) -> Result<Option<Task>, AppError> {
        self.conn
            .query_row(
                "SELECT id, kind, title, status, owner, scope_json, repro_cmd, depends_on_json, acceptance, doc_refs_json, durable, updated_at, updated_by FROM tasks WHERE id = ?1",
                params![id],
                row_to_task,
            )
            .optional()
            .map_err(AppError::from)
    }

    pub fn list_tasks(&self, include_done: bool) -> Result<Vec<Task>, AppError> {
        let sql = if include_done {
            "SELECT id, kind, title, status, owner, scope_json, repro_cmd, depends_on_json, acceptance, doc_refs_json, durable, updated_at, updated_by FROM tasks ORDER BY updated_at DESC"
        } else {
            "SELECT id, kind, title, status, owner, scope_json, repro_cmd, depends_on_json, acceptance, doc_refs_json, durable, updated_at, updated_by FROM tasks WHERE status NOT IN ('done', 'cancelled') ORDER BY updated_at DESC"
        };
        let mut stmt = self.conn.prepare(sql)?;
        let rows = stmt
            .query_map([], row_to_task)?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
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
            norm_scope.push(normalize_claim_target(s, repo_root)?);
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
            created_at,
        })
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

    pub fn send_message(&self, req: MessageSendRequest) -> Result<Message, AppError> {
        let kind = req.kind.to_ascii_lowercase();
        if !matches!(
            kind.as_str(),
            "info" | "question" | "warning" | "request" | "blocker"
        ) {
            return Err(AppError::InvalidInput(format!(
                "invalid message kind `{kind}`"
            )));
        }
        let body = guard_text(
            "body",
            req.body.trim(),
            &self.config.security,
            req.allow_secret_like,
        )?;
        if body.is_empty() {
            return Err(AppError::InvalidInput(
                "message `body` cannot be empty".into(),
            ));
        }
        let to = if req.to.is_empty() {
            vec!["#all".to_string()]
        } else {
            req.to
        };
        let id = new_ulid();
        let created_at = fmt_ts(now_utc());
        let to_json =
            serde_json::to_string(&to).map_err(|e| AppError::Internal(anyhow::anyhow!(e)))?;
        let refs_json =
            serde_json::to_string(&req.refs).map_err(|e| AppError::Internal(anyhow::anyhow!(e)))?;

        let seq = self.append_event(
            &req.from,
            "message.sent",
            Some(&id),
            &serde_json::json!({ "to": to, "kind": kind, "thread_id": req.thread_id }),
        )?;

        self.conn.execute(
            "INSERT INTO messages (seq, id, sender, to_json, kind, body, refs_json, thread_id, reply_to, created_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
            params![
                seq,
                id,
                req.from,
                to_json,
                kind,
                body,
                refs_json,
                req.thread_id,
                req.reply_to,
                created_at
            ],
        )?;

        Ok(Message {
            seq,
            id,
            from: req.from,
            to,
            kind,
            body,
            refs: req.refs,
            thread_id: req.thread_id,
            reply_to: req.reply_to,
            created_at,
        })
    }

    pub fn list_messages_since(&self, since_seq: i64) -> Result<Vec<Message>, AppError> {
        let mut stmt = self.conn.prepare(
            "SELECT seq, id, sender, to_json, kind, body, refs_json, thread_id, reply_to, created_at FROM messages WHERE seq > ?1 ORDER BY seq ASC",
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
            "SELECT seq, id, sender, to_json, kind, body, refs_json, thread_id, reply_to, created_at FROM messages WHERE thread_id = ?1 AND seq > ?2 ORDER BY seq ASC",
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
            norm_scope.push(normalize_claim_target(s, repo_root)?);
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
            created_at: created_at.clone(),
            updated_at: created_at,
        })
    }

    pub fn vote_proposal(
        &self,
        req: ProposalVoteRequest,
        repo_root: Option<&Path>,
    ) -> Result<ProposalVoteOutcome, AppError> {
        let stance = req.stance.to_ascii_lowercase();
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
            p.round += 1;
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
                self.matching_claim_releases_since(since_seq, &norm_watch)?
            } else {
                Vec::new()
            };
            let handoffs = if on_handoff && latest_seq > since_seq {
                self.matching_handoffs_since(since_seq, agent_id)?
            } else {
                Vec::new()
            };

            if !messages.is_empty()
                || proposal_changed
                || !released_claims.is_empty()
                || !handoffs.is_empty()
            {
                return Ok(WaitResult {
                    woke_up: true,
                    timed_out: false,
                    since_seq,
                    latest_seq,
                    messages,
                    proposals,
                    released_claims,
                    handoffs,
                });
            }

            if std::time::Instant::now() >= deadline {
                return Ok(WaitResult {
                    woke_up: false,
                    timed_out: true,
                    since_seq,
                    latest_seq,
                    messages: Vec::new(),
                    proposals,
                    released_claims: Vec::new(),
                    handoffs: Vec::new(),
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
            "SELECT payload FROM events WHERE seq > ?1 AND type IN ('claim.released', 'claim.expired', 'claim.stolen') ORDER BY seq ASC",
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
        let id = req.id.unwrap_or_else(new_ulid);
        let created_at = req.created_at.unwrap_or_else(|| fmt_ts(now_utc()));

        if is_fresh {
            self.supersede_pending_handoffs(&req.from, req.task_id.as_deref())?;
        }

        let handoff = Handoff {
            id: id.clone(),
            from: req.from.clone(),
            to: req.to.clone(),
            task_id: req.task_id.clone(),
            branch: req.branch.clone(),
            summary: summary.clone(),
            changed_files: norm_changed,
            verified: req.verified,
            remaining,
            risks,
            status: "pending".to_string(),
            durable: req.durable,
            created_at: created_at.clone(),
            accepted_by: None,
        };

        let payload_json =
            serde_json::to_string(&handoff).map_err(|e| AppError::Internal(anyhow::anyhow!(e)))?;

        self.conn.execute(
            r#"
            INSERT INTO handoffs (id, sender, recipient, task_id, branch, summary, payload_json, status, durable, created_at, accepted_by)
            VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, 'pending', ?8, ?9, NULL)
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

        Ok(handoff)
    }

    pub fn accept_handoff(&self, handoff_id: &str, agent_id: &str) -> Result<Handoff, AppError> {
        let mut h = self
            .get_handoff(handoff_id)?
            .ok_or_else(|| AppError::InvalidInput(format!("handoff `{handoff_id}` not found")))?;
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
        let mut h = self
            .get_handoff(handoff_id)?
            .ok_or_else(|| AppError::InvalidInput(format!("handoff `{handoff_id}` not found")))?;
        h.status = "superseded".to_string();
        let payload_json =
            serde_json::to_string(&h).map_err(|e| AppError::Internal(anyhow::anyhow!(e)))?;
        self.conn.execute(
            "UPDATE handoffs SET status = 'superseded', payload_json = ?2 WHERE id = ?1",
            params![handoff_id, payload_json],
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
    ) -> Result<(), AppError> {
        let ids: Vec<String> = match task_id {
            Some(tid) => {
                let mut stmt = self.conn.prepare(
                    "SELECT id FROM handoffs WHERE sender = ?1 AND status = 'pending' AND task_id = ?2",
                )?;
                let rows = stmt
                    .query_map(params![sender, tid], |row| row.get(0))?
                    .collect::<Result<Vec<_>, _>>()?;
                rows
            }
            None => {
                let mut stmt = self.conn.prepare(
                    "SELECT id FROM handoffs WHERE sender = ?1 AND status = 'pending' AND task_id IS NULL",
                )?;
                let rows = stmt
                    .query_map(params![sender], |row| row.get(0))?
                    .collect::<Result<Vec<_>, _>>()?;
                rows
            }
        };
        for hid in ids {
            if let Some(mut h) = self.get_handoff(&hid)? {
                h.status = "superseded".to_string();
                let payload_json = serde_json::to_string(&h)
                    .map_err(|e| AppError::Internal(anyhow::anyhow!(e)))?;
                self.conn.execute(
                    "UPDATE handoffs SET status = 'superseded', payload_json = ?2 WHERE id = ?1",
                    params![hid, payload_json],
                )?;
            }
        }
        Ok(())
    }

    pub fn get_handoff(&self, id: &str) -> Result<Option<Handoff>, AppError> {
        self.conn
            .query_row(
                "SELECT payload_json, status, durable, accepted_by FROM handoffs WHERE id = ?1",
                params![id],
                |row| {
                    let payload: String = row.get(0)?;
                    let status: String = row.get(1)?;
                    let durable: i64 = row.get(2)?;
                    let accepted_by: Option<String> = row.get(3)?;
                    Ok((payload, status, durable != 0, accepted_by))
                },
            )
            .optional()?
            .map(|(payload, status, durable, accepted_by)| {
                let mut h: Handoff = serde_json::from_str(&payload)
                    .map_err(|e| AppError::Internal(anyhow::anyhow!(e)))?;
                h.status = status;
                h.durable = durable;
                h.accepted_by = accepted_by;
                Ok(h)
            })
            .transpose()
    }

    pub fn list_handoffs(&self, pending_only: bool) -> Result<Vec<Handoff>, AppError> {
        let sql = if pending_only {
            "SELECT payload_json, status, durable, accepted_by FROM handoffs WHERE status = 'pending' ORDER BY created_at DESC"
        } else {
            "SELECT payload_json, status, durable, accepted_by FROM handoffs ORDER BY created_at DESC"
        };
        let mut stmt = self.conn.prepare(sql)?;
        let rows = stmt
            .query_map([], |row| {
                let payload: String = row.get(0)?;
                let status: String = row.get(1)?;
                let durable: i64 = row.get(2)?;
                let accepted_by: Option<String> = row.get(3)?;
                Ok((payload, status, durable != 0, accepted_by))
            })?
            .collect::<Result<Vec<_>, _>>()?;

        let mut out = Vec::with_capacity(rows.len());
        for (payload, status, durable, accepted_by) in rows {
            let mut h: Handoff = serde_json::from_str(&payload)
                .map_err(|e| AppError::Internal(anyhow::anyhow!(e)))?;
            h.status = status;
            h.durable = durable;
            h.accepted_by = accepted_by;
            out.push(h);
        }
        Ok(out)
    }

    pub fn get_cursor(&self, agent_id: &str) -> Result<i64, AppError> {
        let val: Option<i64> = self
            .conn
            .query_row(
                "SELECT last_seq FROM cursors WHERE agent_id = ?1",
                params![agent_id],
                |row| row.get(0),
            )
            .optional()?;
        Ok(val.unwrap_or(0))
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

    pub fn latest_seq(&self) -> Result<i64, AppError> {
        let seq: Option<i64> = self
            .conn
            .query_row("SELECT MAX(seq) FROM events", [], |row| row.get(0))?;
        Ok(seq.unwrap_or(0))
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
        let cursor = self.get_cursor(agent_id)?;
        let latest = self.latest_seq()?;
        let direct_msgs = if latest > cursor {
            self.list_messages_since(cursor)?
                .into_iter()
                .filter(|m| {
                    m.from != agent_id
                        && m.to
                            .iter()
                            .any(|t| t == &format!("@{agent_id}") || t == agent_id)
                })
                .count()
        } else {
            0
        };

        let unvoted_props = self
            .list_proposals(true)?
            .into_iter()
            .filter(|p| !p.votes.iter().any(|v| v.agent_id == agent_id))
            .count();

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
            .count();

        let mut parts = Vec::new();
        if direct_msgs > 0 {
            parts.push(format!("{direct_msgs} unread @you message(s)"));
        }
        if unvoted_props > 0 {
            parts.push(format!(
                "{unvoted_props} open proposal(s) awaiting your vote"
            ));
        }
        if incoming_reqs > 0 {
            parts.push(format!("{incoming_reqs} incoming request(s)"));
        }
        if parts.is_empty() {
            Ok(None)
        } else {
            Ok(Some(format!(
                "{} (cursor {cursor}/{latest}) — call parley_brief(mode='delta')",
                parts.join(", ")
            )))
        }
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

    pub fn write_brief_md_projection(&self, md: &str) {
        let path = self.store_dir.join("brief.md");
        let _ = atomic_write(&path, md.as_bytes());
    }

    pub fn create_worker(&self, w: &Worker) -> Result<Worker, AppError> {
        let caps_json = serde_json::to_string(&w.capabilities)
            .map_err(|e| AppError::Internal(anyhow::anyhow!(e)))?;
        self.conn.execute(
            r#"
            INSERT INTO workers (
                id, agent_id, harness, model, role, capabilities_json, parent_agent_id,
                workspace, branch, thread_id, task_id, native_session_id, pid, status, turns,
                permission_mode, last_prompt, last_output, last_error, log_path, created_at, updated_at
            ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?19, ?20, ?21, ?22)
            "#,
            params![
                w.id,
                w.agent_id,
                w.harness,
                w.model,
                w.role,
                caps_json,
                w.parent_agent_id,
                w.workspace,
                w.branch,
                w.thread_id,
                w.task_id,
                w.native_session_id,
                w.pid.map(i64::from),
                w.status,
                i64::from(w.turns),
                w.permission_mode,
                w.last_prompt,
                w.last_output,
                w.last_error,
                w.log_path,
                w.created_at,
                w.updated_at,
            ],
        )?;
        self.append_event(
            &w.parent_agent_id,
            "worker.spawned",
            Some(&w.id),
            &serde_json::json!({
                "agent_id": w.agent_id,
                "harness": w.harness,
                "workspace": w.workspace,
                "thread_id": w.thread_id,
                "status": w.status,
            }),
        )?;
        Ok(w.clone())
    }

    pub fn get_worker(&self, id_or_agent: &str) -> Result<Option<Worker>, AppError> {
        let mut w: Option<Worker> = self
            .conn
            .query_row(
                "SELECT id, agent_id, harness, model, role, capabilities_json, parent_agent_id, \
                 workspace, branch, thread_id, task_id, native_session_id, pid, status, turns, \
                 permission_mode, last_prompt, last_output, last_error, log_path, created_at, updated_at \
                 FROM workers WHERE id = ?1 OR agent_id = ?1",
                params![id_or_agent],
                row_to_worker,
            )
            .optional()?;
        if let Some(ref mut worker) = w {
            self.reconcile_worker_liveness(worker);
        }
        Ok(w)
    }

    pub fn list_workers(&self, include_stopped: bool) -> Result<Vec<Worker>, AppError> {
        let sql = "SELECT id, agent_id, harness, model, role, capabilities_json, parent_agent_id, \
                   workspace, branch, thread_id, task_id, native_session_id, pid, status, turns, \
                   permission_mode, last_prompt, last_output, last_error, log_path, created_at, updated_at \
                   FROM workers ORDER BY updated_at DESC";
        let mut stmt = self.conn.prepare(sql)?;
        let rows = stmt
            .query_map([], row_to_worker)?
            .collect::<Result<Vec<_>, _>>()?;
        let mut out = Vec::new();
        for mut w in rows {
            self.reconcile_worker_liveness(&mut w);
            if include_stopped || w.status != "stopped" {
                out.push(w);
            }
        }
        Ok(out)
    }

    fn reconcile_worker_liveness(&self, w: &mut Worker) {
        if w.status == "running" {
            if let Some(pid) = w.pid {
                if !is_pid_alive(pid) {
                    let now_str = fmt_ts(now_utc());
                    let msg =
                        format!("worker runner process {pid} exited without reporting completion");
                    let _ = self.conn.execute(
                        "UPDATE workers SET status = 'failed', pid = NULL, last_error = COALESCE(last_error, ?2), updated_at = ?3 WHERE id = ?1 AND status = 'running'",
                        params![w.id, msg, now_str],
                    );
                    w.status = "failed".to_string();
                    w.pid = None;
                    if w.last_error.is_none() {
                        w.last_error = Some(msg);
                    }
                    w.updated_at = now_str;
                }
            }
        }
    }

    pub fn update_worker_running(
        &self,
        worker_id: &str,
        pid: u32,
        prompt: &str,
    ) -> Result<(), AppError> {
        let now_str = fmt_ts(now_utc());
        self.conn.execute(
            "UPDATE workers SET status = 'running', pid = ?2, last_prompt = ?3, last_error = NULL, updated_at = ?4 WHERE id = ?1",
            params![worker_id, i64::from(pid), prompt, now_str],
        )?;
        Ok(())
    }

    pub fn update_worker_turn_result(
        &self,
        worker_id: &str,
        status: &str,
        native_session_id: Option<&str>,
        last_output: Option<&str>,
        last_error: Option<&str>,
        increment_turn: bool,
    ) -> Result<Worker, AppError> {
        let now_str = fmt_ts(now_utc());
        let turn_inc = i64::from(increment_turn);
        self.conn.execute(
            "UPDATE workers SET \
               status = ?2, \
               pid = NULL, \
               native_session_id = COALESCE(?3, native_session_id), \
               last_output = COALESCE(?4, last_output), \
               last_error = ?5, \
               turns = turns + ?6, \
               updated_at = ?7 \
             WHERE id = ?1",
            params![
                worker_id,
                status,
                native_session_id,
                last_output,
                last_error,
                turn_inc,
                now_str
            ],
        )?;
        let w = self.get_worker(worker_id)?.ok_or_else(|| {
            AppError::InvalidInput(format!("worker `{worker_id}` not found after update"))
        })?;
        let ev_type = if status == "failed" {
            "worker.failed"
        } else {
            "worker.turn_completed"
        };
        let _ = self.append_event(
            &w.agent_id,
            ev_type,
            Some(&w.id),
            &serde_json::json!({
                "harness": w.harness,
                "status": w.status,
                "turns": w.turns,
                "native_session_id": w.native_session_id,
            }),
        );
        Ok(w)
    }

    pub fn stop_worker_record(&self, worker_id: &str) -> Result<Worker, AppError> {
        let now_str = fmt_ts(now_utc());
        self.conn.execute(
            "UPDATE workers SET status = 'stopped', pid = NULL, updated_at = ?2 WHERE id = ?1",
            params![worker_id, now_str],
        )?;
        let w = self
            .get_worker(worker_id)?
            .ok_or_else(|| AppError::InvalidInput(format!("worker `{worker_id}` not found")))?;
        let _ = self.append_event(
            &w.parent_agent_id,
            "worker.stopped",
            Some(&w.id),
            &serde_json::json!({ "agent_id": w.agent_id }),
        );
        Ok(w)
    }
}

fn is_pid_alive(pid: u32) -> bool {
    std::process::Command::new("/bin/kill")
        .args(["-0", &pid.to_string()])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

fn row_to_worker(row: &rusqlite::Row<'_>) -> rusqlite::Result<Worker> {
    let caps_json: String = row
        .get::<_, Option<String>>(5)?
        .unwrap_or_else(|| "[]".into());
    let pid_i: Option<i64> = row.get(12)?;
    let turns_i: i64 = row.get(14)?;
    Ok(Worker {
        id: row.get(0)?,
        agent_id: row.get(1)?,
        harness: row.get(2)?,
        model: row.get(3)?,
        role: row.get(4)?,
        capabilities: serde_json::from_str(&caps_json).unwrap_or_default(),
        parent_agent_id: row.get(6)?,
        workspace: row.get(7)?,
        branch: row.get(8)?,
        thread_id: row.get(9)?,
        task_id: row.get(10)?,
        native_session_id: row.get(11)?,
        pid: pid_i.and_then(|v| u32::try_from(v).ok()),
        status: row.get(13)?,
        turns: u32::try_from(turns_i.max(0)).unwrap_or(0),
        permission_mode: row.get(15)?,
        last_prompt: row.get(16)?,
        last_output: row.get(17)?,
        last_error: row.get(18)?,
        log_path: row.get(19)?,
        created_at: row.get(20)?,
        updated_at: row.get(21)?,
    })
}

fn normalize_doc_refs(list: &[String], repo_root: Option<&Path>) -> Result<Vec<String>, AppError> {
    let mut out = Vec::with_capacity(list.len());
    for item in list {
        if let Some((path_part, anchor)) = item.split_once('#') {
            let norm = normalize_repo_path(path_part, repo_root)?;
            out.push(format!("{norm}#{anchor}"));
        } else {
            out.push(normalize_repo_path(item, repo_root)?);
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
        updated_at: row.get(11)?,
        updated_by: row.get(12)?,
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
        created_at: row.get(11)?,
    })
}

fn row_to_message(row: &rusqlite::Row<'_>) -> rusqlite::Result<Message> {
    let to_json: String = row.get(3)?;
    let refs_json: String = row.get(6)?;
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
        created_at: row.get(13)?,
        updated_at: row.get(14)?,
    })
}
