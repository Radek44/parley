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
