//! Agents that act at the same moment, and several windows of one tool in one checkout.

mod common;

use common::*;
use parley::error::AppError;
use parley::store::{ClaimAcquireRequest, ClaimAcquireResult};
use std::sync::{Arc, Barrier};

const AGENTS: usize = 8;

fn request(agent: usize, target: &str) -> ClaimAcquireRequest {
    ClaimAcquireRequest {
        agent_id: format!("racer{agent}"),
        worktree: "/tmp/race".to_string(),
        globs: vec![target.to_string()],
        mode: "exclusive".to_string(),
        capacity: None,
        intent: Some("race".to_string()),
        ttl_seconds: None,
        force: false,
        reason: None,
        strict: false,
        check_only: false,
        held_by: None,
        override_hold: false,
        ack_expired: false,
    }
}

/// Every agent, each with its own connection, claims the same target at the same moment.
/// Returns the results of each round.
fn race(
    store_dir: &Path,
    rounds: usize,
    build: impl Fn(usize, usize) -> ClaimAcquireRequest + Send + Sync + 'static,
) -> Vec<Vec<Result<ClaimAcquireResult, AppError>>> {
    drop(Store::open(store_dir, Config::default()).unwrap());
    let barrier = Arc::new(Barrier::new(AGENTS));
    let build = Arc::new(build);
    let handles: Vec<_> = (0..AGENTS)
        .map(|agent| {
            let (barrier, build) = (barrier.clone(), build.clone());
            let dir = store_dir.to_path_buf();
            std::thread::spawn(move || {
                let store = Store::open(&dir, Config::default()).unwrap();
                (0..rounds)
                    .map(|round| {
                        let req = build(agent, round);
                        barrier.wait();
                        store.acquire_claim(req, None)
                    })
                    .collect::<Vec<_>>()
            })
        })
        .collect();
    let mut by_round: Vec<Vec<_>> = (0..rounds).map(|_| Vec::new()).collect();
    for handle in handles {
        for (round, result) in handle.join().unwrap().into_iter().enumerate() {
            by_round[round].push(result);
        }
    }
    by_round
}

#[test]
fn test_simultaneous_strict_claims_have_one_winner() {
    let tmp = TempDir::new().unwrap();
    let rounds = race(&tmp.path().join("store"), 40, |agent, round| {
        ClaimAcquireRequest {
            strict: true,
            ..request(agent, &format!("src/f{round}.rs"))
        }
    });
    for (round, results) in rounds.iter().enumerate() {
        let won = results.iter().filter(|r| r.is_ok()).count();
        assert_eq!(won, 1, "round {round}: {won} agents hold the claim");
        for r in results.iter().filter_map(|r| r.as_ref().err()) {
            assert!(
                matches!(r, AppError::StrictConflict { .. }),
                "round {round}: {r}"
            );
        }
    }
}

#[test]
fn test_simultaneous_claims_all_learn_of_the_first_one() {
    let tmp = TempDir::new().unwrap();
    let rounds = race(&tmp.path().join("store"), 40, |agent, round| {
        request(agent, &format!("src/f{round}.rs"))
    });
    for (round, results) in rounds.iter().enumerate() {
        let unaware = results
            .iter()
            .filter(|r| r.as_ref().unwrap().conflicts.is_empty())
            .count();
        assert_eq!(
            unaware, 1,
            "round {round}: {unaware} agents saw no conflict"
        );
    }
}

#[test]
fn test_simultaneous_pool_claims_stay_within_capacity() {
    let tmp = TempDir::new().unwrap();
    let rounds = race(&tmp.path().join("store"), 40, |agent, round| {
        ClaimAcquireRequest {
            capacity: Some(3),
            ..request(agent, &format!("resource:pool{round}"))
        }
    });
    for (round, results) in rounds.iter().enumerate() {
        let seats = results
            .iter()
            .filter(|r| r.as_ref().unwrap().claim.is_some())
            .count();
        assert_eq!(seats, 3, "round {round}: {seats} holders of 3 seats");
        let mut positions: Vec<usize> = results
            .iter()
            .filter_map(|r| r.as_ref().unwrap().queue_position)
            .collect();
        positions.sort_unstable();
        assert_eq!(positions, vec![1, 2, 3, 4, 5], "round {round}");
    }
}

fn open_together(store_dir: &Path) -> Vec<Result<String, String>> {
    let barrier = Arc::new(Barrier::new(AGENTS));
    let handles: Vec<_> = (0..AGENTS)
        .map(|_| {
            let (barrier, dir) = (barrier.clone(), store_dir.to_path_buf());
            std::thread::spawn(move || {
                barrier.wait();
                Store::open(&dir, Config::default())
                    .map(|s| s.journal_mode().to_string())
                    .map_err(|e| e.to_string())
            })
        })
        .collect();
    handles.into_iter().map(|h| h.join().unwrap()).collect()
}

#[test]
fn test_agents_can_open_a_new_store_together() {
    let tmp = TempDir::new().unwrap();
    for round in 0..40 {
        let results = open_together(&tmp.path().join(format!("store{round}")));
        for r in results {
            assert_eq!(r.as_deref(), Ok("WAL"), "round {round}");
        }
    }
}

#[test]
fn test_agents_can_upgrade_an_old_store_together() {
    let tmp = TempDir::new().unwrap();
    for round in 0..20 {
        let dir = tmp.path().join(format!("store{round}"));
        drop(Store::open(&dir, Config::default()).unwrap());
        let conn = rusqlite::Connection::open(dir.join("state.db")).unwrap();
        conn.execute_batch(
            "ALTER TABLE claims DROP COLUMN capacity;
             ALTER TABLE tasks DROP COLUMN owner_only;
             ALTER TABLE sessions DROP COLUMN stop_reason;
             DELETE FROM meta WHERE key = 'latest_build_rank';
             UPDATE meta SET value = 'an older build' WHERE key = 'latest_build';
             PRAGMA user_version = 3;",
        )
        .unwrap();
        drop(conn);

        for r in open_together(&dir) {
            assert_eq!(r.as_deref(), Ok("WAL"), "round {round}");
        }
        let conn = rusqlite::Connection::open(dir.join("state.db")).unwrap();
        let upgrades: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM events WHERE type = 'parley.upgraded'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(upgrades, 1, "round {round}: the upgrade is announced once");
    }
}

#[test]
fn test_simultaneous_with_lock_runs_one_command_at_a_time() {
    let tmp = TempDir::new().unwrap();
    let repo = init_plain_repo(&tmp);
    assert_eq!(run_parley(&repo, &["init"]).0, 0);
    for round in 0..6 {
        let log = tmp.path().join(format!("lock{round}.log"));
        let script = format!(
            "echo in >> '{0}'; sleep 0.3; echo out >> '{0}'",
            log.display()
        );
        let children: Vec<_> = (0..AGENTS)
            .map(|i| {
                let lock = format!("resource:race{round}");
                let agent = format!("racer{i}");
                parley_command()
                    .current_dir(&repo)
                    .args(["--agent", &agent, "with-lock", &lock, "--"])
                    .args(["/bin/sh", "-c", &script])
                    .stdout(std::process::Stdio::null())
                    .stderr(std::process::Stdio::null())
                    .spawn()
                    .unwrap()
            })
            .collect();
        for mut child in children {
            let code = child.wait().unwrap().code();
            assert!(matches!(code, Some(0 | 3)), "round {round}: exit {code:?}");
        }
        let text = std::fs::read_to_string(&log).unwrap();
        let mut inside = 0;
        for line in text.lines() {
            inside += if line == "in" { 1 } else { -1 };
            assert!(inside <= 1, "round {round}: two commands ran at once");
        }
    }
}

/// A Claude Code window: a running process and the session it shows.
struct ClaudeWindow {
    process: std::process::Child,
    session: String,
}

impl ClaudeWindow {
    fn open(session: &str) -> Self {
        Self {
            process: Command::new("sleep").arg("300").spawn().unwrap(),
            session: session.to_string(),
        }
    }

    fn command(&self, repo: &Path, args: &[&str]) -> Command {
        let mut cmd = parley_command();
        cmd.current_dir(repo)
            .env("CLAUDECODE", "1")
            .env("CLAUDE_PID", self.process.id().to_string())
            .env("CLAUDE_CODE_SESSION_ID", &self.session)
            .args(args);
        cmd
    }

    fn run(&self, repo: &Path, args: &[&str]) -> (i32, String) {
        let out = self.command(repo, args).output().unwrap();
        let mut text = String::from_utf8_lossy(&out.stdout).into_owned();
        text.push_str(&String::from_utf8_lossy(&out.stderr));
        (out.status.code().unwrap_or(-1), text)
    }

    /// Calls a hook the way Claude Code does, with its JSON on stdin.
    fn hook(&self, repo: &Path, name: &str, payload: Value) -> String {
        let mut child = self
            .command(repo, &["hook", name, "--harness", "claude-code"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let mut stdin = child.stdin.take().unwrap();
        stdin.write_all(payload.to_string().as_bytes()).unwrap();
        drop(stdin);
        let out = child.wait_with_output().unwrap();
        assert!(out.status.success(), "{out:?}");
        String::from_utf8_lossy(&out.stdout).into_owned()
    }

    fn agent(&self, repo: &Path) -> String {
        let (code, out) = self.run(repo, &["--format", "json", "whoami"]);
        assert_eq!(code, 0, "{out}");
        let who: Value = serde_json::from_str(&out).unwrap();
        who["agent_id"].as_str().unwrap().to_string()
    }

    fn close(&mut self) {
        let _ = self.process.kill();
        let _ = self.process.wait();
    }
}

impl Drop for ClaudeWindow {
    fn drop(&mut self) {
        self.close();
    }
}

fn enabled_repo(tmp: &TempDir) -> std::path::PathBuf {
    let repo = init_plain_repo(tmp);
    assert_eq!(run_parley(&repo, &["enable"]).0, 0);
    repo
}

fn worktree_agent(repo: &Path) -> String {
    let args = ["--format", "json", "--harness", "claude-code", "whoami"];
    let (code, out, err) = run_parley(repo, &args);
    assert_eq!(code, 0, "{err}");
    let who: Value = serde_json::from_str(&out).unwrap();
    who["agent_id"].as_str().unwrap().to_string()
}

fn claim_owners(repo: &Path) -> Vec<String> {
    let mut owners: Vec<String> = status_json(repo)["claims"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|c| c["status"] == "active")
        .map(|c| c["agent_id"].as_str().unwrap().to_string())
        .collect();
    owners.sort();
    owners
}

#[test]
fn test_two_windows_in_one_checkout_are_two_agents() {
    let tmp = TempDir::new().unwrap();
    let repo = enabled_repo(&tmp);
    let (one, two) = (ClaudeWindow::open("s-one"), ClaudeWindow::open("s-two"));
    one.hook(&repo, "session-start", json!({ "session_id": "s-one" }));
    let brief = two.hook(&repo, "session-start", json!({ "session_id": "s-two" }));

    let (a, b) = (one.agent(&repo), two.agent(&repo));
    assert_eq!(a, worktree_agent(&repo), "the first window keeps the id");
    assert!(b.starts_with(&format!("{a}-")), "{b}");
    assert!(brief.contains("share this worktree"), "{brief}");

    // Each is warned about the other's file, and not about its own.
    assert_eq!(one.run(&repo, &["claim", "README.md"]).0, 0);
    let edit = json!({
        "hook_event_name": "PreToolUse", "tool_name": "Edit",
        "tool_input": { "file_path": repo.join("README.md") },
    });
    let warned = two.hook(&repo, "pre-edit", edit.clone());
    assert!(warned.contains(&a), "{warned}");
    let own = one.hook(&repo, "pre-edit", edit);
    assert!(!own.contains("claim"), "{own}");
    let (code, out) = two.run(&repo, &["claim", "README.md", "--strict"]);
    assert_eq!(code, 3, "{out}");

    // Closing one leaves the other's claims alone.
    assert_eq!(two.run(&repo, &["claim", "docs/**"]).0, 0);
    let mut both = vec![a.clone(), b];
    both.sort();
    assert_eq!(claim_owners(&repo), both);
    two.hook(&repo, "session-end", json!({ "session_id": "s-two" }));
    assert_eq!(claim_owners(&repo), vec![a]);
}

#[test]
fn test_windows_that_open_together_get_one_id_each() {
    let tmp = TempDir::new().unwrap();
    let repo = enabled_repo(&tmp);
    let windows: Vec<_> = (0..6)
        .map(|i| ClaudeWindow::open(&format!("s-{i}")))
        .collect();
    // Two calls per window: its hook and its shell may both be first.
    let calls: Vec<_> = windows
        .iter()
        .flat_map(|w| [w, w])
        .map(|w| {
            let mut cmd = w.command(&repo, &["--format", "json", "whoami"]);
            cmd.stdout(Stdio::piped()).spawn().unwrap()
        })
        .collect();
    let ids: Vec<String> = calls
        .into_iter()
        .map(|c| {
            let out = c.wait_with_output().unwrap();
            let who: Value = serde_json::from_slice(&out.stdout).unwrap();
            who["agent_id"].as_str().unwrap().to_string()
        })
        .collect();
    for pair in ids.chunks(2) {
        assert_eq!(pair[0], pair[1], "one window, one id");
    }
    let distinct: std::collections::BTreeSet<_> = ids.iter().collect();
    assert_eq!(distinct.len(), windows.len(), "{ids:?}");
    assert!(distinct.contains(&worktree_agent(&repo)), "{ids:?}");
}

#[test]
fn test_a_window_keeps_its_id_through_clear_and_resume() {
    let tmp = TempDir::new().unwrap();
    let repo = enabled_repo(&tmp);
    let one = ClaudeWindow::open("s-one");
    let mut two = ClaudeWindow::open("s-two");
    let (a, b) = (one.agent(&repo), two.agent(&repo));
    assert_ne!(a, b);

    // `/clear` gives the process a new session.
    two.session = "s-two-cleared".to_string();
    assert_eq!(two.agent(&repo), b);

    // The session it left, resumed next to it, is another window.
    let mut left_behind = ClaudeWindow::open("s-two");
    let c = left_behind.agent(&repo);
    assert!(c != a && c != b, "{c}");
    left_behind.close();

    // Closed and resumed later: a new process, the same agent.
    two.close();
    let resumed = ClaudeWindow::open("s-two-cleared");
    assert_eq!(resumed.agent(&repo), b);
    assert_eq!(one.agent(&repo), a);
}

#[test]
fn test_the_next_window_continues_as_the_same_agent() {
    let tmp = TempDir::new().unwrap();
    let repo = enabled_repo(&tmp);
    let mut first = ClaudeWindow::open("s-monday");
    let id = first.agent(&repo);
    assert_eq!(first.run(&repo, &["claim", "README.md"]).0, 0);
    // Killed without a SessionEnd hook: its claims are still there for the next one.
    first.close();
    let next = ClaudeWindow::open("s-tuesday");
    assert_eq!(next.agent(&repo), id);
    assert_eq!(next.run(&repo, &["claim", "README.md", "--strict"]).0, 0);
}

#[test]
fn test_window_identity_steps_aside() {
    let tmp = TempDir::new().unwrap();
    let repo = enabled_repo(&tmp);
    let (one, two) = (ClaudeWindow::open("s-one"), ClaudeWindow::open("s-two"));
    let (a, b) = (one.agent(&repo), two.agent(&repo));

    let (_, out) = two.run(&repo, &["--agent", "me", "whoami", "--export"]);
    assert!(out.contains("PARLEY_AGENT_ID='me'"), "{out}");
    let out = two
        .command(&repo, &["whoami", "--export"])
        .env("PARLEY_AGENT_ID", "pinned")
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&out.stdout).into_owned();
    assert!(text.contains("PARLEY_AGENT_ID='pinned'"), "{text}");
    // Another harness started from the window's shell is not the window.
    let (_, out) = two.run(&repo, &["--harness", "codex", "whoami", "--export"]);
    assert!(out.contains("PARLEY_AGENT_ID='codex-"), "{out}");
    // Versions that don't name their process share the checkout's id, as before.
    let out = two
        .command(&repo, &["whoami", "--export"])
        .env_remove("CLAUDE_PID")
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&out.stdout).into_owned();
    assert!(text.contains(&format!("PARLEY_AGENT_ID='{a}'")), "{text}");
    assert_ne!(a, b);
}

/// Who a shell command is whose window is this test process.
fn own_shell_agent(repo: &Path, session: &str) -> String {
    let out = parley_command()
        .current_dir(repo)
        .env("CLAUDECODE", "1")
        .env("CLAUDE_PID", std::process::id().to_string())
        .env("CLAUDE_CODE_SESSION_ID", session)
        .args(["--format", "json", "whoami"])
        .output()
        .unwrap();
    let who: Value = serde_json::from_slice(&out.stdout).unwrap();
    who["agent_id"].as_str().unwrap().to_string()
}

/// Asks a stdio MCP server started by this test process who it is.
fn mcp_agent(repo: &Path, session: &str, version: &str) -> String {
    let mut child = parley_command()
        .current_dir(repo)
        .env("CLAUDECODE", "1")
        .env("CLAUDE_CODE_SESSION_ID", session)
        // Inherited from a window further up; not the one that started this server.
        .env("CLAUDE_PID", "1")
        .args(["--format", "json", "mcp"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let mut reader = BufReader::new(child.stdout.take().unwrap());
    let mut send = |req: Value| -> Value {
        writeln!(stdin, "{req}").unwrap();
        stdin.flush().unwrap();
        let mut line = String::new();
        reader.read_line(&mut line).unwrap();
        serde_json::from_str(&line).unwrap()
    };
    send(json!({
        "jsonrpc": "2.0", "id": 1, "method": "initialize",
        "params": { "clientInfo": { "name": "claude-code", "version": version } }
    }));
    let brief = send(json!({
        "jsonrpc": "2.0", "id": 2, "method": "tools/call",
        "params": { "name": "parley_brief", "arguments": {} }
    }));
    drop(stdin);
    let _ = child.wait();
    let id = mcp_json(&brief)["agent_id"].as_str().unwrap().to_string();
    id
}

#[test]
fn test_mcp_server_is_the_same_agent_as_its_window() {
    let tmp = TempDir::new().unwrap();
    let repo = enabled_repo(&tmp);
    let other = ClaudeWindow::open("s-other");
    let base = other.agent(&repo);

    // This test process plays the window: it starts the MCP server and the shell command.
    let server = mcp_agent(&repo, "s-startup", "2.1.358");
    assert_ne!(server, base);
    // Same session, and one that the server never hears about.
    assert_eq!(own_shell_agent(&repo, "s-startup"), server);
    assert_eq!(own_shell_agent(&repo, "s-after-clear"), server);
    assert_eq!(mcp_agent(&repo, "s-startup", "2.1.358"), server);
    // A version whose shell can't name its window: the server doesn't split off alone.
    assert_eq!(mcp_agent(&repo, "s-startup", "2.1.100"), base);
}

#[test]
fn test_a_resumed_window_is_itself_even_if_its_server_was_first() {
    let tmp = TempDir::new().unwrap();
    let repo = enabled_repo(&tmp);
    let first = ClaudeWindow::open("s-first");
    let mut second = ClaudeWindow::open("s-second");
    let base = first.agent(&repo);
    let id = second.agent(&repo);
    second.close();

    // This test process resumes it. Its server starts first and only knows a startup id.
    assert_ne!(mcp_agent(&repo, "s-startup", "2.1.358"), base);
    assert_eq!(own_shell_agent(&repo, "s-second"), id);
    assert_eq!(mcp_agent(&repo, "s-startup", "2.1.358"), id);
    let live = active_session_ids(&status_json(&repo));
    assert!(
        live.len() <= 2,
        "the server's first guess is gone: {live:?}"
    );
}

#[test]
fn test_a_server_with_an_old_session_does_not_give_its_window_away() {
    let tmp = TempDir::new().unwrap();
    let repo = enabled_repo(&tmp);
    let first = ClaudeWindow::open("s-first");
    let base = first.agent(&repo);
    // This test process is the second window; it moves on from its first session.
    let own = own_shell_agent(&repo, "s-second");
    assert_eq!(own_shell_agent(&repo, "s-second-cleared"), own);
    let mut third = ClaudeWindow::open("s-second");
    let third_id = third.agent(&repo);
    assert_eq!(mcp_agent(&repo, "s-second", "2.1.358"), own);
    third.close();
    let fourth = ClaudeWindow::open("s-second");
    assert_eq!(fourth.agent(&repo), third_id);
    let distinct: std::collections::BTreeSet<_> = [base, own, third_id].into_iter().collect();
    assert_eq!(distinct.len(), 3, "{distinct:?}");
}

#[test]
fn test_windows_stay_apart_where_ps_cannot_run() {
    let tmp = TempDir::new().unwrap();
    let repo = enabled_repo(&tmp);
    let (one, two) = (ClaudeWindow::open("s-one"), ClaudeWindow::open("s-two"));
    let git_only = tmp.path().join("bin");
    std::fs::create_dir_all(&git_only).unwrap();
    let git = Command::new("/bin/sh")
        .args(["-c", "command -v git"])
        .output()
        .unwrap();
    let git = String::from_utf8(git.stdout).unwrap();
    std::os::unix::fs::symlink(git.trim(), git_only.join("git")).unwrap();
    let who = |w: &ClaudeWindow| {
        let mut cmd = w.command(&repo, &["--format", "json", "whoami"]);
        let out = cmd.env("PATH", &git_only).output().unwrap();
        let who: Value = serde_json::from_slice(&out.stdout).unwrap();
        who["agent_id"].as_str().unwrap().to_string()
    };
    let (a, b) = (who(&one), who(&two));
    assert_ne!(a, b);
    assert_eq!((one.agent(&repo), two.agent(&repo)), (a, b));
}

#[test]
fn test_a_window_follows_the_agent_it_joined_as() {
    let tmp = TempDir::new().unwrap();
    let repo = init_plain_repo(&tmp);
    assert_eq!(run_parley(&repo, &["init"]).0, 0);
    let one = ClaudeWindow::open("s-one");
    let base = one.agent(&repo);
    assert_eq!(one.run(&repo, &["join", "--agent", "me"]).0, 0);
    assert_eq!(one.agent(&repo), "me");
    // A subagent that joins next to a working window does not take the window over.
    let sub = ["join", "--agent", "sub"];
    assert_eq!(one.run(&repo, &sub).0, 0);
    assert_eq!(one.agent(&repo), "me");
    // Another window does not become an agent that belongs to this one.
    let two = ClaudeWindow::open("s-two");
    assert_eq!(two.agent(&repo), base);
}

#[test]
fn test_ended_windows_leave_no_rows_behind() {
    let tmp = TempDir::new().unwrap();
    let repo = enabled_repo(&tmp);
    let keep = ClaudeWindow::open("s-keep");
    keep.agent(&repo);
    for _ in 0..4 {
        ClaudeWindow::open("s-again").agent(&repo);
    }
    let conn = rusqlite::Connection::open(repo.join(".git/parley/state.db")).unwrap();
    let rows: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM meta WHERE key LIKE 'window:%:pid:%'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert!(rows <= 2, "{rows} process rows");
}

#[test]
fn test_a_lapsed_claim_does_not_come_back_after_someone_took_it() {
    let tmp = TempDir::new().unwrap();
    let dir = tmp.path().join("store");
    let mut config = Config::default();
    config.leases.stale_grace_seconds = 0;
    let (a, b) = (
        Store::open(&dir, config.clone()).unwrap(),
        Store::open(&dir, config).unwrap(),
    );
    let join = |store: &Store, id: &str| {
        store
            .upsert_session(
                id,
                "codex",
                None,
                "/tmp/race",
                None,
                None,
                None,
                None,
                None,
                true,
                None,
            )
            .unwrap();
    };
    join(&a, "racer1");
    a.acquire_claim(request(1, "src/a.rs"), None).unwrap();
    // The other agent looks around just before the lease ends and claims just after.
    b.sweep_leases(chrono::Utc::now()).unwrap();
    let conn = rusqlite::Connection::open(dir.join("state.db")).unwrap();
    conn.execute_batch("UPDATE claims SET lease_expires_at = '2020-01-01T00:00:00Z'")
        .unwrap();
    let mine = b.acquire_claim(request(2, "src/a.rs"), None).unwrap();
    assert!(mine.claim.is_some());
    join(&a, "racer1");
    let holders: Vec<String> = a
        .list_claims(false)
        .unwrap()
        .into_iter()
        .map(|c| c.agent_id)
        .collect();
    assert_eq!(holders, vec!["racer2"]);
}

#[test]
fn test_an_exclusive_holder_fills_a_pool_seat() {
    let tmp = TempDir::new().unwrap();
    let store = Store::open(&tmp.path().join("store"), Config::default()).unwrap();
    store
        .acquire_claim(request(0, "resource:gpu"), None)
        .unwrap();
    for agent in 1..4 {
        let seat = ClaimAcquireRequest {
            capacity: Some(1),
            ..request(agent, "resource:gpu")
        };
        let res = store.acquire_claim(seat, None).unwrap();
        assert!(res.claim.is_none(), "agent {agent} got a seat");
        assert_eq!(res.queue_position, Some(agent));
    }
}

/// Runs `act` for every agent at the same moment, each with its own connection.
fn all_at_once<T: Send + 'static>(
    store_dir: &Path,
    act: impl Fn(&Store, &str) -> T + Send + Sync + 'static,
) -> Vec<T> {
    let barrier = Arc::new(Barrier::new(AGENTS));
    let act = Arc::new(act);
    let handles: Vec<_> = (0..AGENTS)
        .map(|agent| {
            let (barrier, act) = (barrier.clone(), act.clone());
            let dir = store_dir.to_path_buf();
            std::thread::spawn(move || {
                let store = Store::open(&dir, Config::default()).unwrap();
                barrier.wait();
                act(&store, &format!("racer{agent}"))
            })
        })
        .collect();
    handles.into_iter().map(|h| h.join().unwrap()).collect()
}

#[test]
fn test_simultaneous_votes_all_count() {
    let tmp = TempDir::new().unwrap();
    let dir = tmp.path().join("store");
    let store = Store::open(&dir, Config::default()).unwrap();
    for _ in 0..10 {
        let p = store
            .create_proposal(
                parley::store::ProposalCreateRequest {
                    id: None,
                    key: None,
                    title: "T".into(),
                    body: "B".into(),
                    author: "ann".into(),
                    thread_id: None,
                    scope: Vec::new(),
                    doc_refs: Vec::new(),
                    max_rounds: None,
                    durable: false,
                    created_at: None,
                    allow_secret_like: false,
                },
                None,
            )
            .unwrap();
        let id = p.id.clone();
        all_at_once(&dir, move |store, agent| {
            store
                .vote_proposal(
                    parley::store::ProposalVoteRequest {
                        proposal_id: id.clone(),
                        agent_id: agent.to_string(),
                        stance: "agree".into(),
                        note: None,
                        escalate: false,
                        ratify: false,
                        allow_secret_like: false,
                    },
                    None,
                )
                .unwrap();
        });
        let votes = store.get_proposal(&p.id).unwrap().unwrap().votes;
        assert_eq!(votes.len(), AGENTS + 1, "the author agrees by opening it");
    }
}

#[test]
fn test_simultaneous_accepts_have_one_winner() {
    let tmp = TempDir::new().unwrap();
    let dir = tmp.path().join("store");
    let store = Store::open(&dir, Config::default()).unwrap();
    for round in 0..10 {
        let h = store
            .create_handoff(
                parley::store::HandoffCreateRequest {
                    id: None,
                    from: "ann".into(),
                    to: None,
                    task_id: None,
                    branch: None,
                    summary: "S".into(),
                    changed_files: Vec::new(),
                    verified: Vec::new(),
                    remaining: Vec::new(),
                    risks: Vec::new(),
                    durable: false,
                    supersedes: None,
                    created_at: None,
                    allow_secret_like: false,
                    allow_unknown_recipient: false,
                },
                None,
            )
            .unwrap();
        let won = all_at_once(&dir, move |store, agent| {
            store.accept_handoff(&h.id, agent, false, None).is_ok()
        });
        assert_eq!(won.iter().filter(|w| **w).count(), 1, "round {round}");
    }
}
