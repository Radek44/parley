//! Which agent a harness window is. Several windows of one tool can work in one checkout;
//! the first live one keeps the checkout's stable agent id, every further one gets its own.
//!
//! A window is known by its process and by its session id. Neither is enough alone: `/clear`
//! gives the process a new session id while its MCP server keeps the old one, and resuming a
//! session later gives it a new process. The rows live in `meta`:
//! `window:<scope>:pid:<pid>` and `window:<scope>:session:<session id>`.

use super::*;
use crate::identity::{short_hash, Window};
use crate::util::{is_window_process_alive, window_process_start};

/// Rows of windows that ended this long ago are dropped.
const WINDOW_ROW_DAYS: i64 = 30;

#[derive(Debug, Clone, Serialize, Deserialize)]
struct WindowRow {
    agent: String,
    /// The session the window shows now. Its MCP server may still report an older one.
    session: String,
    /// Start time of the process, on `pid` rows: a pid alone can be reused.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    started: Option<String>,
    at: String,
}

struct WindowTable {
    /// Rows by pid and by session id.
    pids: Vec<(u32, WindowRow)>,
    sessions: Vec<(String, WindowRow)>,
}

fn pid_key(scope: &str, pid: u32) -> String {
    format!("window:{scope}:pid:{pid}")
}

fn session_key(scope: &str, session: &str) -> String {
    format!("window:{scope}:session:{session}")
}

impl Store {
    /// The agent id `window` already has, if nothing about the window is new.
    pub fn known_window_agent(
        &self,
        scope: &str,
        window: &Window,
    ) -> Result<Option<String>, AppError> {
        let by_pid = self.window_row(&pid_key(scope, window.pid))?;
        let by_session = self.window_row(&session_key(scope, &window.session))?;
        Ok(match (by_pid, by_session) {
            (Some(p), Some(s)) if p.agent == s.agent => Some(p.agent),
            _ => None,
        })
    }

    /// The agent id of `window` in `scope` (one checkout and harness). `base` is the
    /// checkout's stable id. `joined` is an agent that already works here without a known
    /// window, and is taken over in preference to `base`.
    pub fn agent_for_window(
        &self,
        scope: &str,
        window: &Window,
        base: &str,
        joined: Option<&str>,
    ) -> Result<String, AppError> {
        // Two windows that open together must not both get the stable id.
        let started = window_process_start(window.pid);
        self.in_write_tx(|| {
            let table = self.window_table(scope)?;
            let agent = self.choose_window_agent(&table, window, &started, base, joined)?;
            let row = WindowRow {
                agent: agent.clone(),
                session: window.session.clone(),
                started,
                at: fmt_ts(now_utc()),
            };
            self.set_window_row(&pid_key(scope, window.pid), &row)?;
            let row = WindowRow {
                started: None,
                ..row
            };
            self.set_window_row(&session_key(scope, &window.session), &row)?;
            Ok(agent)
        })
    }

    fn choose_window_agent(
        &self,
        table: &WindowTable,
        window: &Window,
        started: &Option<String>,
        base: &str,
        joined: Option<&str>,
    ) -> Result<String, AppError> {
        // The same process is the same window, whatever session it shows now.
        let same_process = table.pids.iter().find(|(pid, row)| {
            *pid == window.pid && (started.is_none() || row.started == *started)
        });
        if let Some((_, row)) = same_process {
            return Ok(row.agent.clone());
        }

        // A known session in a new process was resumed, unless its old window went on to
        // another session and still runs.
        let known = table.sessions.iter().find(|(s, _)| *s == window.session);
        if let Some((_, row)) = known {
            let moved_on = self
                .live_windows(table, &row.agent, window, started)?
                .iter()
                .any(|other| other.session != window.session);
            if !moved_on {
                return Ok(row.agent.clone());
            }
        }

        for candidate in joined.into_iter().chain([base]) {
            if self
                .live_windows(table, candidate, window, started)?
                .is_empty()
            {
                self.forget_windows_of(candidate)?;
                self.forget_old_windows(table)?;
                return Ok(candidate.to_string());
            }
        }
        self.forget_old_windows(table)?;
        let mut len = 4;
        loop {
            let own = format!("{base}-{}", short_hash(&window.session, len));
            let taken = |row: &WindowRow| row.agent == own;
            let used = table.pids.iter().any(|(_, r)| taken(r))
                || table.sessions.iter().any(|(_, r)| taken(r));
            if !used || len >= 32 {
                return Ok(own);
            }
            len += 4;
        }
    }

    /// Rows of the other windows that still run as `agent`.
    fn live_windows<'t>(
        &self,
        table: &'t WindowTable,
        agent: &str,
        window: &Window,
        started: &Option<String>,
    ) -> Result<Vec<&'t WindowRow>, AppError> {
        // Where processes can't be looked up (some sandboxes), the session lease decides.
        let agent_is_live = match started {
            Some(_) => true,
            None => self.get_session(agent)?.is_some_and(|s| {
                matches!(s.status.as_str(), "active" | "stale" | "blocked" | "away")
            }),
        };
        Ok(table
            .pids
            .iter()
            .filter(|(pid, row)| *pid != window.pid && row.agent == agent)
            .filter(|(pid, row)| match started {
                Some(_) => is_window_process_alive(*pid, row.started.as_deref()),
                None => agent_is_live,
            })
            .map(|(_, row)| row)
            .collect())
    }

    /// True when a window is, or was last, `agent`.
    pub fn has_window(&self, scope: &str, agent: &str) -> Result<bool, AppError> {
        let table = self.window_table(scope)?;
        Ok(table.pids.iter().any(|(_, row)| row.agent == agent))
    }

    fn window_row(&self, key: &str) -> Result<Option<WindowRow>, AppError> {
        Ok(self
            .get_meta(key)?
            .and_then(|raw| serde_json::from_str(&raw).ok()))
    }

    fn set_window_row(&self, key: &str, row: &WindowRow) -> Result<(), AppError> {
        let raw = serde_json::to_string(row).map_err(|e| AppError::Internal(e.into()))?;
        self.set_meta(key, &raw)
    }

    fn window_table(&self, scope: &str) -> Result<WindowTable, AppError> {
        let prefix = format!("window:{scope}:");
        let mut stmt = self
            .conn
            .prepare("SELECT key, value FROM meta WHERE substr(key, 1, length(?1)) = ?1")?;
        let rows = stmt
            .query_map(params![prefix], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })?
            .collect::<Result<Vec<_>, _>>()?;
        let mut table = WindowTable {
            pids: Vec::new(),
            sessions: Vec::new(),
        };
        for (key, raw) in rows {
            let Ok(row) = serde_json::from_str::<WindowRow>(&raw) else {
                continue;
            };
            let name = &key[prefix.len()..];
            if let Some(pid) = name.strip_prefix("pid:").and_then(|p| p.parse().ok()) {
                table.pids.push((pid, row));
            } else if let Some(session) = name.strip_prefix("session:") {
                table.sessions.push((session.to_string(), row));
            }
        }
        Ok(table)
    }

    fn forget_windows_of(&self, agent: &str) -> Result<(), AppError> {
        self.conn.execute(
            "DELETE FROM meta WHERE substr(key, 1, 7) = 'window:' AND json_valid(value) AND json_extract(value, '$.agent') = ?1",
            params![agent],
        )?;
        Ok(())
    }

    fn forget_old_windows(&self, table: &WindowTable) -> Result<(), AppError> {
        let cutoff = fmt_ts(now_utc() - Duration::days(WINDOW_ROW_DAYS));
        let all = || {
            let pids = table.pids.iter().map(|(_, row)| row);
            pids.chain(table.sessions.iter().map(|(_, row)| row))
        };
        let old: BTreeSet<&str> = all()
            .filter(|row| row.at < cutoff)
            .map(|row| row.agent.as_str())
            .collect();
        for agent in old {
            let in_use = all().any(|row| row.agent == agent && row.at >= cutoff)
                || table.pids.iter().any(|(pid, row)| {
                    row.agent == agent && is_window_process_alive(*pid, row.started.as_deref())
                });
            if !in_use {
                self.forget_windows_of(agent)?;
            }
        }
        Ok(())
    }
}
