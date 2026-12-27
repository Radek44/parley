//! Which agent a harness window is. Several windows of one tool can work in one checkout;
//! the first live one keeps the checkout's stable agent id, every further one gets its own.
//!
//! A window is known by its process and by its session id. Neither is enough alone: `/clear`
//! gives the process a new session id while its MCP server keeps the old one, and resuming a
//! session later gives it a new process. The rows live in `meta`:
//! `window:<scope>:pid:<pid>` and `window:<scope>:session:<session id>`.

use super::*;
use crate::identity::{short_hash, Window};
use crate::util::{is_same_process_alive, process_started};

/// How long a closed window can be resumed as the same agent.
const SESSION_ROW_DAYS: i64 = 30;

/// A running window.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct ProcessRow {
    agent: String,
    /// The session it shows now.
    session: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    started: Option<String>,
    /// Only the window's MCP server was heard so far. It may not know the real session, so
    /// the first hook or shell command can still correct the agent.
    #[serde(default)]
    provisional: bool,
}

/// The agent a session was last.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct SessionRow {
    agent: String,
    at: String,
}

#[derive(Default)]
struct WindowTable {
    processes: Vec<(u32, ProcessRow)>,
    sessions: Vec<(String, SessionRow)>,
}

impl WindowTable {
    fn process(&self, pid: u32) -> Option<&ProcessRow> {
        self.processes
            .iter()
            .find_map(|(p, row)| (*p == pid).then_some(row))
    }

    fn session(&self, session: &str) -> Option<&SessionRow> {
        self.sessions
            .iter()
            .find_map(|(s, row)| (s == session).then_some(row))
    }

    /// The other running windows of `agent`. The table holds running ones only.
    fn others<'t>(
        &'t self,
        agent: &'t str,
        window: &'t Window,
    ) -> impl Iterator<Item = &'t ProcessRow> {
        self.processes
            .iter()
            .filter(move |(pid, row)| *pid != window.pid && row.agent == agent)
            .map(|(_, row)| row)
    }
}

fn pid_key(scope: &str, pid: u32) -> String {
    format!("window:{scope}:pid:{pid}")
}

fn session_key(scope: &str, session: &str) -> String {
    format!("window:{scope}:session:{session}")
}

impl Store {
    /// The agent id of `window` in `scope` (one checkout and harness). `base` is the
    /// checkout's stable id.
    pub fn agent_for_window(
        &self,
        scope: &str,
        window: &Window,
        base: impl FnOnce() -> Result<String, AppError>,
    ) -> Result<String, AppError> {
        if let Some(agent) = self.known_window_agent(scope, window)? {
            return Ok(agent);
        }
        let base = base()?;
        // Two windows that open together must not both get the stable id.
        self.in_write_tx(|| {
            let table = self.sweep_windows(scope)?;
            let current = table.process(window.pid).cloned();
            let agent = self.choose_window_agent(scope, &table, window, &base)?;
            if let Some(guess) = current.filter(|row| row.agent != agent) {
                // Nobody works as the agent the MCP server had picked before.
                if table.others(&guess.agent, window).next().is_none() {
                    self.leave_session(&guess.agent, None)?;
                }
            }
            self.save_window(scope, window, &agent)?;
            Ok(agent)
        })
    }

    /// Makes `agent` the agent of `window`, unless the window already works as another one:
    /// an agent that joins next to it is a subagent then.
    pub fn assign_window(&self, scope: &str, window: &Window, agent: &str) -> Result<(), AppError> {
        self.in_write_tx(|| {
            let table = self.sweep_windows(scope)?;
            if let Some(row) = table.process(window.pid) {
                let works = self.get_session(&row.agent)?.is_some_and(|s| {
                    matches!(s.status.as_str(), "active" | "stale" | "blocked" | "away")
                });
                if row.agent == agent || works {
                    return Ok(());
                }
            }
            self.save_window(scope, window, agent)
        })
    }

    /// The agent `window` already is, when nothing about the window is new.
    fn known_window_agent(&self, scope: &str, window: &Window) -> Result<Option<String>, AppError> {
        let Some(row) = self.window_row::<ProcessRow>(&pid_key(scope, window.pid))? else {
            return Ok(None);
        };
        let started = process_started(window.pid);
        if started.is_some() && row.started != started {
            return Ok(None);
        }
        let known = if window.from_server {
            true
        } else {
            !row.provisional
                && row.session == window.session
                && self
                    .window_row::<SessionRow>(&session_key(scope, &window.session))?
                    .is_some_and(|s| s.agent == row.agent)
        };
        Ok(known.then_some(row.agent))
    }

    fn choose_window_agent(
        &self,
        scope: &str,
        table: &WindowTable,
        window: &Window,
        base: &str,
    ) -> Result<String, AppError> {
        // A known session in a new process was resumed, unless its old window went on to
        // another session and still runs. What a server guessed for its window doesn't count.
        let resumed = table
            .session(&window.session)
            .map(|row| row.agent.as_str())
            .filter(|agent| {
                table
                    .others(agent, window)
                    .all(|other| other.provisional || other.session == window.session)
            });
        // The same process is the same window, whatever session it shows now.
        let row = table.process(window.pid);
        if let Some(row) = row.filter(|row| window.from_server || !row.provisional) {
            return Ok(row.agent.clone());
        }
        if let Some(agent) = resumed {
            return Ok(agent.to_string());
        }
        let guess = row.map(|row| row.agent.as_str());
        for free in guess.into_iter().chain([base]) {
            if table.others(free, window).next().is_some() {
                continue;
            }
            if !window.from_server {
                // Sessions of its former window are other agents from now on.
                let own = |session: &str| row.is_some_and(|row| row.session == session);
                for (session, former) in &table.sessions {
                    if former.agent == free && !own(session) {
                        self.delete_meta(&session_key(scope, session))?;
                    }
                }
            }
            return Ok(free.to_string());
        }
        let mut len = 4;
        loop {
            let own = format!("{base}-{}", short_hash(&window.session, len));
            let used = table.processes.iter().any(|(_, r)| r.agent == own)
                || table.sessions.iter().any(|(_, r)| r.agent == own);
            if !used || len >= 32 {
                return Ok(own);
            }
            len += 4;
        }
    }

    fn save_window(&self, scope: &str, window: &Window, agent: &str) -> Result<(), AppError> {
        let key = pid_key(scope, window.pid);
        let before = self.window_row::<ProcessRow>(&key)?;
        let row = ProcessRow {
            agent: agent.to_string(),
            session: match &before {
                Some(row) if window.from_server => row.session.clone(),
                _ => window.session.clone(),
            },
            started: process_started(window.pid)
                .or_else(|| before.as_ref().and_then(|row| row.started.clone())),
            provisional: window.from_server && before.is_none_or(|row| row.provisional),
        };
        self.set_window_row(&key, &row)?;

        let key = session_key(scope, &window.session);
        if window.from_server && self.window_row::<SessionRow>(&key)?.is_some() {
            return Ok(());
        }
        let row = SessionRow {
            agent: agent.to_string(),
            at: fmt_ts(now_utc()),
        };
        self.set_window_row(&key, &row)
    }

    /// Reads the windows of `scope`, dropping processes that ended and sessions that
    /// nobody resumed for a long time.
    fn sweep_windows(&self, scope: &str) -> Result<WindowTable, AppError> {
        let prefix = format!("window:{scope}:");
        let rows = {
            let mut stmt = self
                .conn
                .prepare("SELECT key, value FROM meta WHERE key >= ?1 AND key < ?2")?;
            // `;` is the character after `:`.
            let end = format!("window:{scope};");
            let rows = stmt.query_map(params![prefix, end], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })?;
            rows.collect::<Result<Vec<_>, _>>()?
        };
        let mut table = WindowTable::default();
        for (key, raw) in &rows {
            let name = &key[prefix.len()..];
            if let Some(pid) = name.strip_prefix("pid:").and_then(|p| p.parse().ok()) {
                match serde_json::from_str::<ProcessRow>(raw) {
                    Ok(row) if is_same_process_alive(pid, row.started.as_deref()) => {
                        table.processes.push((pid, row));
                    }
                    _ => self.delete_meta(key)?,
                }
            }
        }
        let cutoff = fmt_ts(now_utc() - Duration::days(SESSION_ROW_DAYS));
        for (key, raw) in &rows {
            let name = &key[prefix.len()..];
            if let Some(session) = name.strip_prefix("session:") {
                match serde_json::from_str::<SessionRow>(raw) {
                    Ok(row)
                        if row.at >= cutoff
                            || table.processes.iter().any(|(_, p)| p.agent == row.agent) =>
                    {
                        table.sessions.push((session.to_string(), row));
                    }
                    _ => self.delete_meta(key)?,
                }
            }
        }
        Ok(table)
    }

    fn delete_meta(&self, key: &str) -> Result<(), AppError> {
        self.conn
            .execute("DELETE FROM meta WHERE key = ?1", params![key])?;
        Ok(())
    }

    fn window_row<T: serde::de::DeserializeOwned>(&self, key: &str) -> Result<Option<T>, AppError> {
        Ok(self
            .get_meta(key)?
            .and_then(|raw| serde_json::from_str(&raw).ok()))
    }

    fn set_window_row<T: Serialize>(&self, key: &str, row: &T) -> Result<(), AppError> {
        let raw = serde_json::to_string(row).map_err(|e| AppError::Internal(e.into()))?;
        self.set_meta(key, &raw)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Process(std::process::Child);

    impl Process {
        fn start() -> Self {
            let mut sleep = std::process::Command::new("sleep");
            Self(sleep.arg("60").spawn().unwrap())
        }

        fn seen(&self, session: &str, from_server: bool) -> Window {
            Window {
                pid: self.0.id(),
                session: session.to_string(),
                from_server,
            }
        }
    }

    impl Drop for Process {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    #[test]
    fn test_windows_restored_together_find_themselves() {
        let tmp = tempfile::TempDir::new().unwrap();
        let store = Store::open(tmp.path(), Config::default()).unwrap();
        let id = |w: Window| {
            store
                .agent_for_window("wt-claude-code", &w, || Ok("base".to_string()))
                .unwrap()
        };
        let (a, b) = (Process::start(), Process::start());
        assert_eq!(id(a.seen("s-a", false)), "base");
        let b_id = id(b.seen("s-b", false));
        assert_ne!(b_id, "base");
        drop((a, b));

        // Both servers start before any hook, and know only startup ids.
        let (a, b, c) = (Process::start(), Process::start(), Process::start());
        id(b.seen("start-b", true));
        id(a.seen("start-a", true));
        let c_guess = id(c.seen("start-c", true));
        assert_eq!(id(a.seen("s-a", false)), "base");
        assert_eq!(id(b.seen("s-b", false)), b_id);
        assert_eq!(id(c.seen("s-new", false)), c_guess);
        // The servers follow.
        assert_eq!(id(a.seen("start-a", true)), "base");
        assert_eq!(id(b.seen("start-b", true)), b_id);
    }

    #[test]
    fn test_a_new_window_gives_way_to_the_resumed_owner_of_its_guess() {
        let tmp = tempfile::TempDir::new().unwrap();
        let store = Store::open(tmp.path(), Config::default()).unwrap();
        let id = |w: Window| {
            store
                .agent_for_window("wt-claude-code", &w, || Ok("base".to_string()))
                .unwrap()
        };
        let a = Process::start();
        assert_eq!(id(a.seen("s-a", false)), "base");
        drop(a);
        let (a, new) = (Process::start(), Process::start());
        assert_eq!(id(new.seen("start-new", true)), "base");
        assert_eq!(id(a.seen("s-a", false)), "base");
        let own = id(new.seen("s-new", false));
        assert_ne!(own, "base");
        assert_eq!(id(new.seen("start-new", true)), own);
    }
}
