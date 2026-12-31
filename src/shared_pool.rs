use crate::config::SharedResourceConfig;
use crate::error::AppError;
use crate::model::{
    Claim, Conflict, ResourceQueueEntry, SharedResourceHolder, SharedResourceSummary,
};
use crate::queue::{Waiter, SLOT_HOLD_SECONDS};
use crate::store::ClaimAcquireResult;
use crate::util::{fmt_ts, new_ulid, now_utc, parse_ts};
use chrono::Duration;
use rusqlite::{params, Connection, OptionalExtension, Transaction, TransactionBehavior};
use std::path::{Path, PathBuf};
use std::time::Duration as StdDuration;

/// Input parameters for acquiring or checking a slot in a configured shared resource pool.
#[derive(Debug, Clone)]
pub struct SharedAcquireRequest<'a> {
    pub resource: &'a str,
    pub cfg: &'a SharedResourceConfig,
    pub base_dir: &'a Path,
    pub project_id: &'a str,
    pub agent_id: &'a str,
    pub intent: Option<&'a str>,
    pub explicit_capacity: Option<u32>,
    pub ttl_seconds: i64,
    pub strict: bool,
    pub force: bool,
    pub check_only: bool,
}

/// Resolves a configured `[shared_resources."resource:<name>"].store` path and ensures its
/// parent directory exists. Fails closed on invalid or unresolvable paths.
pub fn resolve_pool_db_path(store_spec: &str, base_dir: &Path) -> Result<PathBuf, AppError> {
    let trimmed = store_spec.trim();
    if trimmed.is_empty() {
        return Err(AppError::InvalidInput(
            "shared resource `store` path must not be empty".to_string(),
        ));
    }

    let expanded = if trimmed == "~" {
        std::env::var_os("HOME").map(PathBuf::from).ok_or_else(|| {
            AppError::InvalidInput(
                "cannot resolve `~` in shared resource `store`: HOME is unset".to_string(),
            )
        })?
    } else if let Some(rest) = trimmed.strip_prefix("~/") {
        let home = std::env::var_os("HOME").map(PathBuf::from).ok_or_else(|| {
            AppError::InvalidInput(
                "cannot resolve `~/` in shared resource `store`: HOME is unset".to_string(),
            )
        })?;
        home.join(rest)
    } else {
        let p = PathBuf::from(trimmed);
        if p.is_absolute() {
            p
        } else {
            base_dir.join(p)
        }
    };

    if expanded.is_dir() {
        return Ok(expanded.join("shared-pool.sqlite"));
    }
    if expanded.is_file() {
        return Ok(expanded);
    }
    let looks_like_db_file = matches!(
        expanded.extension().and_then(|e| e.to_str()),
        Some("sqlite") | Some("db") | Some("sqlite3")
    );
    if looks_like_db_file {
        if let Some(parent) = expanded.parent() {
            if !parent.as_os_str().is_empty() {
                crate::store::create_store_dir(parent).map_err(|e| {
                    AppError::Io(std::io::Error::new(
                        e.kind(),
                        format!(
                            "shared pool store `{}` is unavailable: {e}",
                            expanded.display()
                        ),
                    ))
                })?;
            }
        }
        return Ok(expanded);
    }

    crate::store::create_store_dir(&expanded).map_err(|e| {
        AppError::Io(std::io::Error::new(
            e.kind(),
            format!(
                "shared pool store `{}` is unavailable: {e}",
                expanded.display()
            ),
        ))
    })?;
    Ok(expanded.join("shared-pool.sqlite"))
}

pub(crate) fn is_sqlite_busy(err: &rusqlite::Error) -> bool {
    matches!(
        err,
        rusqlite::Error::SqliteFailure(inner, _)
            if matches!(
                inner.code,
                rusqlite::ErrorCode::DatabaseBusy | rusqlite::ErrorCode::DatabaseLocked
            )
    )
}

fn open_pool_conn(
    resource: &str,
    cfg: &SharedResourceConfig,
    base_dir: &Path,
) -> Result<(Connection, PathBuf), AppError> {
    if cfg.capacity == 0 {
        return Err(AppError::InvalidInput(format!(
            "shared resource `{resource}` configured capacity must be >= 1"
        )));
    }
    let db_path = resolve_pool_db_path(&cfg.store, base_dir)?;
    let mut conn = Connection::open(&db_path).map_err(|e| {
        AppError::InvalidInput(format!(
            "shared resource `{resource}` store `{}` is unavailable: {e}",
            db_path.display()
        ))
    })?;
    conn.busy_timeout(StdDuration::from_millis(5000))
        .map_err(|e| {
            AppError::InvalidInput(format!(
                "shared resource `{resource}` store `{}` failed busy_timeout: {e}",
                db_path.display()
            ))
        })?;

    // Retry transient SQLITE_BUSY/LOCKED when two processes initialize a brand-new pool DB simultaneously.
    for attempt in 0..15 {
        match conn.execute_batch("PRAGMA journal_mode = WAL; PRAGMA synchronous = NORMAL;") {
            Ok(()) => break,
            Err(e) if is_sqlite_busy(&e) && attempt < 14 => {
                std::thread::sleep(StdDuration::from_millis(25));
            }
            Err(e) => {
                return Err(AppError::InvalidInput(format!(
                    "shared resource `{resource}` store `{}` cannot initialize schema: {e}",
                    db_path.display()
                )));
            }
        }
    }

    let user_ver: i64 = conn
        .query_row("PRAGMA user_version;", [], |row| row.get(0))
        .map_err(|e| {
            AppError::InvalidInput(format!(
                "shared resource `{resource}` store `{}` cannot read schema version: {e}",
                db_path.display()
            ))
        })?;
    if user_ver != 1 {
        for attempt in 0..15 {
            let init_res = (|| -> Result<(), rusqlite::Error> {
                let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
                let cur_ver: i64 = tx.query_row("PRAGMA user_version;", [], |row| row.get(0))?;
                if cur_ver != 1 {
                    tx.execute_batch(
                        "CREATE TABLE IF NOT EXISTS pool_meta (
                             resource TEXT PRIMARY KEY,
                             capacity INTEGER NOT NULL,
                             updated_at TEXT NOT NULL
                         );
                         CREATE TABLE IF NOT EXISTS pool_claims (
                             id TEXT PRIMARY KEY,
                             resource TEXT NOT NULL,
                             project_id TEXT NOT NULL,
                             agent_id TEXT NOT NULL,
                             intent TEXT,
                             status TEXT NOT NULL,
                             ttl_seconds INTEGER NOT NULL,
                             created_at TEXT NOT NULL,
                             lease_expires_at TEXT NOT NULL,
                             ended_at TEXT,
                             ended_by TEXT
                         );
                         CREATE INDEX IF NOT EXISTS idx_pool_claims_res_status ON pool_claims(resource, status);
                         CREATE TABLE IF NOT EXISTS pool_queues (
                             id TEXT PRIMARY KEY,
                             resource TEXT NOT NULL,
                             project_id TEXT NOT NULL,
                             agent_id TEXT NOT NULL,
                             capacity INTEGER NOT NULL,
                             intent TEXT,
                             status TEXT NOT NULL,
                             created_at TEXT NOT NULL,
                             notified_at TEXT
                         );
                         CREATE INDEX IF NOT EXISTS idx_pool_queues_res_status ON pool_queues(resource, status, created_at);
                         CREATE TABLE IF NOT EXISTS pool_events (
                             seq INTEGER PRIMARY KEY AUTOINCREMENT,
                             ts TEXT NOT NULL,
                             resource TEXT NOT NULL,
                             event_type TEXT NOT NULL,
                             target_project_id TEXT,
                             target_agent_id TEXT,
                             claim_id TEXT,
                             queue_id TEXT,
                             detail TEXT,
                             consumed_at TEXT
                         );
                         CREATE INDEX IF NOT EXISTS idx_pool_events_res_seq ON pool_events(resource, seq);
                         PRAGMA user_version = 1;",
                    )?;
                }
                tx.commit()
            })();
            match init_res {
                Ok(()) => break,
                Err(e) if is_sqlite_busy(&e) && attempt < 14 => {
                    std::thread::sleep(StdDuration::from_millis(25));
                }
                Err(e) => {
                    return Err(AppError::InvalidInput(format!(
                        "shared resource `{resource}` store `{}` cannot initialize schema: {e}",
                        db_path.display()
                    )));
                }
            }
        }
    }
    Ok((conn, db_path))
}

fn check_explicit_capacity(
    resource: &str,
    cfg: &SharedResourceConfig,
    explicit: Option<u32>,
) -> Result<(), AppError> {
    if let Some(cap) = explicit {
        if cap != cfg.capacity {
            return Err(AppError::InvalidInput(format!(
                "shared resource `{resource}` capacity mismatch: requested `--capacity {cap}` differs from configured capacity {}",
                cfg.capacity
            )));
        }
    }
    Ok(())
}

fn ensure_pool_capacity_tx(
    tx: &Transaction<'_>,
    resource: &str,
    configured_capacity: u32,
    db_path: &Path,
    now_str: &str,
) -> Result<(), AppError> {
    let existing: Option<i64> = tx
        .query_row(
            "SELECT capacity FROM pool_meta WHERE resource = ?1",
            params![resource],
            |row| row.get(0),
        )
        .optional()?;
    match existing {
        Some(found) if found != i64::from(configured_capacity) => Err(AppError::InvalidInput(
            format!(
                "shared resource `{resource}` capacity mismatch: local config specifies {configured_capacity}, shared pool `{}` is configured with capacity {found}",
                db_path.display()
            ),
        )),
        Some(_) => Ok(()),
        None => {
            tx.execute(
                "INSERT INTO pool_meta (resource, capacity, updated_at) VALUES (?1, ?2, ?3)",
                params![resource, i64::from(configured_capacity), now_str],
            )?;
            Ok(())
        }
    }
}

fn display_agent(holder_project: &str, holder_agent: &str, viewer_project: &str) -> String {
    if holder_project == viewer_project {
        holder_agent.to_string()
    } else {
        format!("{holder_agent}@{holder_project}")
    }
}

/// Agents waiting for a slot, in the order they came. Their sessions are in other stores, so
/// only the time limit tells whether one is still there.
fn list_waiters_tx(
    tx: &Transaction<'_>,
    resource: &str,
) -> Result<Vec<(Waiter, String, String)>, AppError> {
    let mut stmt = tx.prepare(
        "SELECT id, project_id, agent_id, notified_at FROM pool_queues \
         WHERE resource = ?1 AND status = 'waiting' ORDER BY created_at ASC, id ASC",
    )?;
    let rows = stmt
        .query_map(params![resource], |row| {
            Ok((
                Waiter {
                    queue_id: row.get(0)?,
                    told_at: row
                        .get::<_, Option<String>>(3)?
                        .and_then(|t| parse_ts(&t).ok()),
                    gone: false,
                },
                row.get(1)?,
                row.get(2)?,
            ))
        })?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(rows)
}

/// Holds every free slot for the agent whose turn it is, and passes on slots that nobody
/// picked up in time.
fn settle_queue_tx(
    tx: &Transaction<'_>,
    resource: &str,
    capacity: u32,
    ended_claim_id: Option<&str>,
    ended_holder: Option<&str>,
    now_str: &str,
) -> Result<(), AppError> {
    let waiting = list_waiters_tx(tx, resource)?;
    if waiting.is_empty() {
        return Ok(());
    }
    let active_count: u32 = tx.query_row(
        "SELECT COUNT(*) FROM pool_claims WHERE resource = ?1 AND status = 'active'",
        params![resource],
        |row| row.get(0),
    )?;
    let waiters: Vec<Waiter> = waiting.iter().map(|(w, ..)| w.clone()).collect();
    let free = capacity.saturating_sub(active_count) as usize;
    let plan = crate::queue::plan(&waiters, free, parse_ts(now_str)?);

    let add_event = |kind: &str, queue_id: &str, project: &str, agent: &str| {
        tx.execute(
            "INSERT INTO pool_events \
             (ts, resource, event_type, target_project_id, target_agent_id, claim_id, queue_id, detail, consumed_at) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, NULL)",
            params![
                now_str,
                resource,
                kind,
                project,
                agent,
                ended_claim_id,
                queue_id,
                ended_holder
            ],
        )
    };
    for (w, project, agent) in &waiting {
        let id = &w.queue_id;
        if plan.tell.contains(id) {
            tx.execute(
                "UPDATE pool_queues SET notified_at = ?2 WHERE id = ?1",
                params![id, now_str],
            )?;
            add_event("slot_available", id, project, agent)?;
            continue;
        }
        let dropped = plan.drop.contains(id);
        if dropped {
            tx.execute(
                "UPDATE pool_queues SET status = 'lapsed' WHERE id = ?1",
                params![id],
            )?;
            add_event("queue_lapsed", id, project, agent)?;
        } else if plan.untell.contains(id) {
            tx.execute(
                "UPDATE pool_queues SET notified_at = NULL WHERE id = ?1",
                params![id],
            )?;
        } else {
            continue;
        }
        // The slot it was told about is no longer its own.
        tx.execute(
            "UPDATE pool_events SET consumed_at = ?2 \
             WHERE queue_id = ?1 AND event_type = 'slot_available' AND consumed_at IS NULL",
            params![id, now_str],
        )?;
    }
    Ok(())
}

/// Tells an agent once that it lost its place in the queue since its last claim.
fn take_lapse_warning_tx(
    tx: &Transaction<'_>,
    req: &SharedAcquireRequest<'_>,
    now_str: &str,
) -> Result<Vec<String>, AppError> {
    let lapsed = tx.execute(
        "UPDATE pool_events SET consumed_at = ?4 \
         WHERE resource = ?1 AND target_project_id = ?2 AND target_agent_id = ?3 \
           AND event_type = 'queue_lapsed' AND consumed_at IS NULL",
        params![req.resource, req.project_id, req.agent_id, now_str],
    )?;
    Ok(if lapsed == 0 {
        Vec::new()
    } else {
        vec![format!(
            "you lost your earlier place in the queue for `{}`: a slot was held for you for {} minutes and you didn't take it",
            req.resource,
            SLOT_HOLD_SECONDS / 60
        )]
    })
}

fn sweep_expired_tx(
    tx: &Transaction<'_>,
    resource: &str,
    capacity: u32,
    now_str: &str,
) -> Result<(), AppError> {
    let mut stmt = tx.prepare(
        "SELECT id, project_id, agent_id FROM pool_claims \
         WHERE resource = ?1 AND status = 'active' AND lease_expires_at <= ?2",
    )?;
    let expired: Vec<(String, String, String)> = stmt
        .query_map(params![resource, now_str], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?))
        })?
        .collect::<Result<Vec<_>, _>>()?;
    drop(stmt);

    for (claim_id, holder_project, holder_agent) in &expired {
        tx.execute(
            "UPDATE pool_claims SET status = 'expired', ended_at = ?2, ended_by = 'lease-expiry' WHERE id = ?1",
            params![claim_id, now_str],
        )?;
        tx.execute(
            "INSERT INTO pool_events \
             (ts, resource, event_type, target_project_id, target_agent_id, claim_id, queue_id, detail, consumed_at) \
             VALUES (?1, ?2, 'slot_expired', NULL, NULL, ?3, NULL, ?4, NULL)",
            params![
                now_str,
                resource,
                claim_id,
                format!("{holder_agent}@{holder_project}"),
            ],
        )?;
    }

    let last = expired
        .last()
        .map(|(id, p, a)| (id.as_str(), format!("{a}@{p}")));
    settle_queue_tx(
        tx,
        resource,
        capacity,
        last.as_ref().map(|(id, _)| *id),
        last.as_ref().map(|(_, d)| d.as_str()),
        now_str,
    )
}

struct PoolClaimRow {
    id: String,
    project_id: String,
    agent_id: String,
    intent: Option<String>,
    ttl_seconds: i64,
    created_at: String,
    lease_expires_at: String,
}

impl PoolClaimRow {
    fn to_claim(&self, resource: &str, viewer_project_id: &str, capacity: u32) -> Claim {
        Claim {
            id: self.id.clone(),
            agent_id: display_agent(&self.project_id, &self.agent_id, viewer_project_id),
            worktree: format!("shared:{}", self.project_id),
            globs: vec![resource.to_string()],
            exclusions: Vec::new(),
            mode: "shared".to_string(),
            capacity: Some(capacity),
            intent: self.intent.clone(),
            held_by: None,
            status: "active".to_string(),
            ttl_seconds: Some(self.ttl_seconds),
            created_at: self.created_at.clone(),
            lease_expires_at: self.lease_expires_at.clone(),
        }
    }
}

fn list_active_holders_tx(
    tx: &Transaction<'_>,
    resource: &str,
) -> Result<Vec<PoolClaimRow>, AppError> {
    let mut stmt = tx.prepare(
        "SELECT id, project_id, agent_id, intent, ttl_seconds, created_at, lease_expires_at \
         FROM pool_claims WHERE resource = ?1 AND status = 'active' ORDER BY created_at ASC, id ASC",
    )?;
    let rows = stmt
        .query_map(params![resource], |row| {
            Ok(PoolClaimRow {
                id: row.get(0)?,
                project_id: row.get(1)?,
                agent_id: row.get(2)?,
                intent: row.get(3)?,
                ttl_seconds: row.get(4)?,
                created_at: row.get(5)?,
                lease_expires_at: row.get(6)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(rows)
}

fn holder_conflicts(
    resource: &str,
    holders: &[PoolClaimRow],
    viewer_project_id: &str,
    exclude_self: Option<(&str, &str)>,
) -> Vec<Conflict> {
    holders
        .iter()
        .filter(|h| exclude_self != Some((h.project_id.as_str(), h.agent_id.as_str())))
        .map(|h| Conflict {
            claim_id: h.id.clone(),
            owner: display_agent(&h.project_id, &h.agent_id, viewer_project_id),
            owner_status: "active".to_string(),
            mode: "shared".to_string(),
            branch: None,
            worktree: format!("shared:{}", h.project_id),
            overlapping_globs: vec![resource.to_string()],
            intent: h.intent.clone(),
        })
        .collect()
}

/// Acquires or checks a slot on a configured cross-project shared resource pool.
pub fn acquire(req: SharedAcquireRequest<'_>) -> Result<ClaimAcquireResult, AppError> {
    check_explicit_capacity(req.resource, req.cfg, req.explicit_capacity)?;
    let (mut conn, db_path) = open_pool_conn(req.resource, req.cfg, req.base_dir)?;
    let now = now_utc();
    let now_str = fmt_ts(now);
    let ttl = req.ttl_seconds.max(1);
    let exp_str = fmt_ts(now + Duration::seconds(ttl));

    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    ensure_pool_capacity_tx(&tx, req.resource, req.cfg.capacity, &db_path, &now_str)?;
    sweep_expired_tx(&tx, req.resource, req.cfg.capacity, &now_str)?;

    let holders = list_active_holders_tx(&tx, req.resource)?;
    let existing_mine = holders
        .iter()
        .position(|h| h.project_id == req.project_id && h.agent_id == req.agent_id);
    let other_holders_count = holders
        .iter()
        .filter(|h| !(h.project_id == req.project_id && h.agent_id == req.agent_id))
        .count();
    let conflicts = holder_conflicts(
        req.resource,
        &holders,
        req.project_id,
        Some((req.project_id, req.agent_id)),
    );

    if let Some(idx) = existing_mine {
        let mine = &holders[idx];
        if req.check_only {
            tx.commit()?;
            return Ok(ClaimAcquireResult::default());
        }
        let next_intent = req
            .intent
            .map(str::to_string)
            .or_else(|| mine.intent.clone());
        tx.execute(
            "UPDATE pool_claims SET ttl_seconds = ?2, lease_expires_at = ?3, intent = ?4 WHERE id = ?1",
            params![mine.id, ttl, exp_str, next_intent],
        )?;
        let updated = PoolClaimRow {
            id: mine.id.clone(),
            project_id: mine.project_id.clone(),
            agent_id: mine.agent_id.clone(),
            intent: next_intent,
            ttl_seconds: ttl,
            created_at: mine.created_at.clone(),
            lease_expires_at: exp_str,
        };
        tx.commit()?;
        return Ok(ClaimAcquireResult {
            claim: Some(updated.to_claim(req.resource, req.project_id, req.cfg.capacity)),
            renewed: true,
            ..Default::default()
        });
    }

    // Those in front of the caller come first, each with a slot.
    let ahead: Vec<String> = list_waiters_tx(&tx, req.resource)?
        .into_iter()
        .take_while(|(_, project, agent)| !(project == req.project_id && agent == req.agent_id))
        .map(|(_, project, agent)| display_agent(&project, &agent, req.project_id))
        .collect();
    let full = other_holders_count >= req.cfg.capacity as usize;
    if other_holders_count + ahead.len() < req.cfg.capacity as usize {
        if req.check_only {
            tx.commit()?;
            return Ok(ClaimAcquireResult::default());
        }

        let warnings = take_lapse_warning_tx(&tx, &req, &now_str)?;
        let cid = new_ulid();
        let intent_owned = req.intent.map(str::to_string);
        tx.execute(
            "INSERT INTO pool_claims \
             (id, resource, project_id, agent_id, intent, status, ttl_seconds, created_at, lease_expires_at, ended_at, ended_by) \
             VALUES (?1, ?2, ?3, ?4, ?5, 'active', ?6, ?7, ?8, NULL, NULL)",
            params![
                cid,
                req.resource,
                req.project_id,
                req.agent_id,
                intent_owned,
                ttl,
                now_str,
                exp_str,
            ],
        )?;
        tx.execute(
            "UPDATE pool_queues SET status = 'granted' WHERE resource = ?1 AND project_id = ?2 AND agent_id = ?3 AND status = 'waiting'",
            params![req.resource, req.project_id, req.agent_id],
        )?;
        tx.execute(
            "UPDATE pool_events SET consumed_at = ?4 \
             WHERE resource = ?1 AND target_project_id = ?2 AND target_agent_id = ?3 \
               AND event_type = 'slot_available' AND consumed_at IS NULL",
            params![req.resource, req.project_id, req.agent_id, now_str],
        )?;
        let created_row = PoolClaimRow {
            id: cid,
            project_id: req.project_id.to_string(),
            agent_id: req.agent_id.to_string(),
            intent: intent_owned,
            ttl_seconds: ttl,
            created_at: now_str,
            lease_expires_at: exp_str,
        };
        tx.commit()?;
        return Ok(ClaimAcquireResult {
            claim: Some(created_row.to_claim(req.resource, req.project_id, req.cfg.capacity)),
            warnings,
            ..Default::default()
        });
    }

    // Pool is at capacity, or what is free is held for others.
    let reason = match ahead.first() {
        Some(first) if !full => format!(
            "the free slot of shared resource `{}` is held for `{first}`, who is first in the queue",
            req.resource
        ),
        _ => format!(
            "shared resource `{}` is at capacity ({}/{} held)",
            req.resource, other_holders_count, req.cfg.capacity
        ),
    };
    if req.force {
        return Err(AppError::InvalidInput(if full {
            format!(
                "cannot force-steal configured shared resource `{}` while pool is at capacity ({})",
                req.resource, req.cfg.capacity
            )
        } else {
            format!("cannot force: {reason}")
        }));
    }
    if req.strict {
        tx.commit()?;
        return Err(AppError::StrictConflict {
            message: reason,
            conflicts,
        });
    }
    let mut warnings = Vec::new();
    if !full {
        warnings.push(reason);
    }
    if req.check_only {
        tx.commit()?;
        return Ok(ClaimAcquireResult {
            conflicts,
            warnings,
            ..Default::default()
        });
    }

    let existing_q: Option<ResourceQueueEntry> = tx
        .query_row(
            "SELECT id, resource, agent_id, capacity, intent, status, created_at \
             FROM pool_queues WHERE resource = ?1 AND project_id = ?2 AND agent_id = ?3 AND status = 'waiting' \
             ORDER BY created_at ASC, id ASC LIMIT 1",
            params![req.resource, req.project_id, req.agent_id],
            |row| {
                let cap_i: i64 = row.get(3)?;
                Ok(ResourceQueueEntry {
                    id: row.get(0)?,
                    resource: row.get(1)?,
                    agent_id: row.get(2)?,
                    capacity: u32::try_from(cap_i).unwrap_or(req.cfg.capacity),
                    intent: row.get(4)?,
                    status: row.get(5)?,
                    created_at: row.get(6)?,
                })
            },
        )
        .optional()?;

    let entry = if let Some(mut q) = existing_q {
        if let Some(intent_s) = req.intent {
            tx.execute(
                "UPDATE pool_queues SET capacity = ?2, intent = ?3 WHERE id = ?1",
                params![q.id, i64::from(req.cfg.capacity), intent_s],
            )?;
            q.intent = Some(intent_s.to_string());
        } else {
            tx.execute(
                "UPDATE pool_queues SET capacity = ?2 WHERE id = ?1",
                params![q.id, i64::from(req.cfg.capacity)],
            )?;
        }
        q.capacity = req.cfg.capacity;
        q
    } else {
        let qid = new_ulid();
        let intent_owned = req.intent.map(str::to_string);
        tx.execute(
            "INSERT INTO pool_queues \
             (id, resource, project_id, agent_id, capacity, intent, status, created_at, notified_at) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, 'waiting', ?7, NULL)",
            params![
                qid,
                req.resource,
                req.project_id,
                req.agent_id,
                i64::from(req.cfg.capacity),
                intent_owned,
                now_str,
            ],
        )?;
        ResourceQueueEntry {
            id: qid,
            resource: req.resource.to_string(),
            agent_id: req.agent_id.to_string(),
            capacity: req.cfg.capacity,
            intent: intent_owned,
            status: "waiting".to_string(),
            created_at: now_str.clone(),
        }
    };

    let mut q_stmt = tx.prepare(
        "SELECT id FROM pool_queues WHERE resource = ?1 AND status = 'waiting' ORDER BY created_at ASC, id ASC",
    )?;
    let ordered_ids: Vec<String> = q_stmt
        .query_map(params![req.resource], |row| row.get(0))?
        .collect::<Result<Vec<_>, _>>()?;
    drop(q_stmt);
    let pos = ordered_ids
        .iter()
        .position(|id| id == &entry.id)
        .map(|i| i + 1)
        .unwrap_or(1);

    warnings.extend(take_lapse_warning_tx(&tx, &req, &now_str)?);
    tx.commit()?;
    Ok(ClaimAcquireResult {
        conflicts,
        queued: Some(entry),
        queue_position: Some(pos),
        warnings,
        ..Default::default()
    })
}

/// Releases caller's active slot and/or waiting queue entry on a shared resource pool.
pub fn release_by_resource(
    resource: &str,
    cfg: &SharedResourceConfig,
    base_dir: &Path,
    project_id: &str,
    agent_id: &str,
) -> Result<Vec<String>, AppError> {
    let (mut conn, db_path) = open_pool_conn(resource, cfg, base_dir)?;
    let now_str = fmt_ts(now_utc());
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    ensure_pool_capacity_tx(&tx, resource, cfg.capacity, &db_path, &now_str)?;
    sweep_expired_tx(&tx, resource, cfg.capacity, &now_str)?;

    let mut stmt = tx.prepare(
        "SELECT id FROM pool_claims WHERE resource = ?1 AND project_id = ?2 AND agent_id = ?3 AND status = 'active'",
    )?;
    let ids: Vec<String> = stmt
        .query_map(params![resource, project_id, agent_id], |row| row.get(0))?
        .collect::<Result<Vec<_>, _>>()?;
    drop(stmt);

    for cid in &ids {
        tx.execute(
            "UPDATE pool_claims SET status = 'released', ended_at = ?2, ended_by = ?3 WHERE id = ?1",
            params![cid, now_str, agent_id],
        )?;
        tx.execute(
            "INSERT INTO pool_events \
             (ts, resource, event_type, target_project_id, target_agent_id, claim_id, queue_id, detail, consumed_at) \
             VALUES (?1, ?2, 'slot_released', NULL, NULL, ?3, NULL, ?4, NULL)",
            params![
                now_str,
                resource,
                cid,
                format!("{agent_id}@{project_id}"),
            ],
        )?;
    }

    tx.execute(
        "UPDATE pool_queues SET status = 'cancelled' WHERE resource = ?1 AND project_id = ?2 AND agent_id = ?3 AND status = 'waiting'",
        params![resource, project_id, agent_id],
    )?;

    let holder = (!ids.is_empty()).then(|| format!("{agent_id}@{project_id}"));
    settle_queue_tx(
        &tx,
        resource,
        cfg.capacity,
        ids.last().map(String::as_str),
        holder.as_deref(),
        &now_str,
    )?;

    tx.commit()?;
    Ok(ids)
}

/// Releases one active claim by ID on a configured shared resource pool if owned by caller.
pub fn release_by_id(
    resource: &str,
    cfg: &SharedResourceConfig,
    base_dir: &Path,
    project_id: &str,
    agent_id: &str,
    claim_id: &str,
) -> Result<Vec<String>, AppError> {
    let (mut conn, db_path) = open_pool_conn(resource, cfg, base_dir)?;
    let now_str = fmt_ts(now_utc());
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    ensure_pool_capacity_tx(&tx, resource, cfg.capacity, &db_path, &now_str)?;
    sweep_expired_tx(&tx, resource, cfg.capacity, &now_str)?;

    let matched: Option<String> = tx
        .query_row(
            "SELECT id FROM pool_claims \
             WHERE id = ?1 AND resource = ?2 AND project_id = ?3 AND agent_id = ?4 AND status = 'active'",
            params![claim_id, resource, project_id, agent_id],
            |row| row.get(0),
        )
        .optional()?;
    let Some(cid) = matched else {
        tx.commit()?;
        return Ok(Vec::new());
    };

    tx.execute(
        "UPDATE pool_claims SET status = 'released', ended_at = ?2, ended_by = ?3 WHERE id = ?1",
        params![cid, now_str, agent_id],
    )?;
    let holder = format!("{agent_id}@{project_id}");
    tx.execute(
        "INSERT INTO pool_events \
         (ts, resource, event_type, target_project_id, target_agent_id, claim_id, queue_id, detail, consumed_at) \
         VALUES (?1, ?2, 'slot_released', NULL, NULL, ?3, NULL, ?4, NULL)",
        params![now_str, resource, cid, holder],
    )?;
    settle_queue_tx(
        &tx,
        resource,
        cfg.capacity,
        Some(&cid),
        Some(&holder),
        &now_str,
    )?;

    tx.commit()?;
    Ok(vec![cid])
}

/// Reads minimal holder and queue visibility for one shared resource pool without exposing any
/// project tasks, file globs, or messages.
pub fn summary(
    resource: &str,
    cfg: &SharedResourceConfig,
    base_dir: &Path,
    viewer_project_id: &str,
) -> Result<(SharedResourceSummary, Vec<Claim>, Vec<ResourceQueueEntry>), AppError> {
    let (mut conn, db_path) = open_pool_conn(resource, cfg, base_dir)?;
    let now_str = fmt_ts(now_utc());
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    ensure_pool_capacity_tx(&tx, resource, cfg.capacity, &db_path, &now_str)?;
    sweep_expired_tx(&tx, resource, cfg.capacity, &now_str)?;

    let active = list_active_holders_tx(&tx, resource)?;
    let mut holders = Vec::with_capacity(active.len());
    let mut claims = Vec::with_capacity(active.len());
    for row in active {
        claims.push(row.to_claim(resource, viewer_project_id, cfg.capacity));
        holders.push(SharedResourceHolder {
            claim_id: row.id,
            project_id: row.project_id,
            agent_id: row.agent_id,
            intent: row.intent,
            lease_expires_at: row.lease_expires_at,
        });
    }

    let mut q_stmt = tx.prepare(
        "SELECT id, resource, project_id, agent_id, capacity, intent, status, created_at \
         FROM pool_queues WHERE resource = ?1 AND status = 'waiting' ORDER BY created_at ASC, id ASC",
    )?;
    let queue: Vec<ResourceQueueEntry> = q_stmt
        .query_map(params![resource], |row| {
            let pid: String = row.get(2)?;
            let aid: String = row.get(3)?;
            let cap_i: i64 = row.get(4)?;
            Ok(ResourceQueueEntry {
                id: row.get(0)?,
                resource: row.get(1)?,
                agent_id: display_agent(&pid, &aid, viewer_project_id),
                capacity: u32::try_from(cap_i).unwrap_or(cfg.capacity),
                intent: row.get(5)?,
                status: row.get(6)?,
                created_at: row.get(7)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;
    drop(q_stmt);

    tx.commit()?;
    let summary = SharedResourceSummary {
        resource: resource.to_string(),
        capacity: cfg.capacity,
        holders,
        queue: queue.clone(),
    };
    Ok((summary, claims, queue))
}

/// Validates the shared store and returns its latest pool event sequence number.
pub fn latest_event_seq(
    resource: &str,
    cfg: &SharedResourceConfig,
    base_dir: &Path,
) -> Result<i64, AppError> {
    let (mut conn, db_path) = open_pool_conn(resource, cfg, base_dir)?;
    let now_str = fmt_ts(now_utc());
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    ensure_pool_capacity_tx(&tx, resource, cfg.capacity, &db_path, &now_str)?;
    sweep_expired_tx(&tx, resource, cfg.capacity, &now_str)?;
    let seq: i64 = tx.query_row(
        "SELECT COALESCE(MAX(seq), 0) FROM pool_events WHERE resource = ?1",
        params![resource],
        |row| row.get(0),
    )?;
    tx.commit()?;
    Ok(seq)
}

/// Checks once (and sweeps expired leases) whether the caller should wake on a shared pool release
/// or expiry. Targeted `slot_available` wakes for FIFO waiters are consumed atomically at most once.
pub fn poll_wait_wake(
    resource: &str,
    cfg: &SharedResourceConfig,
    base_dir: &Path,
    project_id: &str,
    agent_id: &str,
    since_seq: i64,
) -> Result<Option<i64>, AppError> {
    let (mut conn, db_path) = open_pool_conn(resource, cfg, base_dir)?;
    let now_str = fmt_ts(now_utc());
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    ensure_pool_capacity_tx(&tx, resource, cfg.capacity, &db_path, &now_str)?;
    sweep_expired_tx(&tx, resource, cfg.capacity, &now_str)?;

    // 1. Targeted FIFO slot-available notification (at-most-once delivery via `consumed_at`).
    let targeted: Option<i64> = tx
        .query_row(
            "SELECT seq FROM pool_events \
             WHERE resource = ?1 AND event_type = 'slot_available' \
               AND target_project_id = ?2 AND target_agent_id = ?3 AND consumed_at IS NULL \
             ORDER BY seq ASC LIMIT 1",
            params![resource, project_id, agent_id],
            |row| row.get(0),
        )
        .optional()?;
    if let Some(ev_seq) = targeted {
        let updated = tx.execute(
            "UPDATE pool_events SET consumed_at = ?2 WHERE seq = ?1 AND consumed_at IS NULL",
            params![ev_seq, now_str],
        )?;
        if updated > 0 {
            tx.commit()?;
            return Ok(Some(ev_seq));
        }
    }

    // 2. If caller is NOT waiting in the queue, wake once on an observed release/expiry when an
    // unqueued slot opens after `since_seq` and no waiting entry is queued ahead.
    let caller_waiting: i64 = tx.query_row(
        "SELECT COUNT(*) FROM pool_queues WHERE resource = ?1 AND project_id = ?2 AND agent_id = ?3 AND status = 'waiting'",
        params![resource, project_id, agent_id],
        |row| row.get(0),
    )?;
    if caller_waiting == 0 {
        let any_waiting: i64 = tx.query_row(
            "SELECT COUNT(*) FROM pool_queues WHERE resource = ?1 AND status = 'waiting'",
            params![resource],
            |row| row.get(0),
        )?;
        if any_waiting == 0 {
            let unqueued_release: Option<i64> = tx
                .query_row(
                    "SELECT seq FROM pool_events \
                     WHERE resource = ?1 AND seq > ?2 AND event_type IN ('slot_released', 'slot_expired') \
                     ORDER BY seq DESC LIMIT 1",
                    params![resource, since_seq],
                    |row| row.get(0),
                )
                .optional()?;
            if let Some(ev_seq) = unqueued_release {
                tx.commit()?;
                return Ok(Some(ev_seq));
            }
        }
    }

    tx.commit()?;
    Ok(None)
}
