mod common;
#[allow(unused_imports)]
use common::*;

#[test]
fn test_git_reality_warnings_and_worktree_scaling_safety() {
    let (tmp, main_repo, wt_auth) = setup_repo_with_worktree();
    // Add a second historical/inactive worktree that has dirty files but NO active session.
    let wt_idle = tmp.path().join("wt-idle");
    git(
        &main_repo,
        &[
            "worktree",
            "add",
            "-b",
            "old/slice",
            wt_idle.to_str().unwrap(),
        ],
    );
    std::fs::write(wt_idle.join("README.md"), "# Old dirty idle worktree\n").unwrap();

    let head_sha = {
        let out = Command::new("git")
            .arg("-C")
            .arg(&main_repo)
            .args(["rev-parse", "--short", "HEAD"])
            .output()
            .unwrap();
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    };

    // Codex starts an active session in wt_auth and leaves README dirty without claiming it.
    let (code, _, _) = run_parley(&wt_auth, &["--agent", "codex-wt", "join"]);
    assert_eq!(code, 0);
    std::fs::write(wt_auth.join("README.md"), "# Active peer dirty edit\n").unwrap();

    // Agy records a commit-backed fact and dirties src/auth/jwt.rs without claiming it.
    let (code, _, _) = run_parley(
        &main_repo,
        &[
            "--agent",
            "agy-main",
            "fact",
            "auth.tests",
            "Auth unit tests pass",
            "--scope",
            "src/auth/**",
            "--commit",
            &head_sha,
            "--passed",
            "true",
        ],
    );
    assert_eq!(code, 0);
    std::fs::write(main_repo.join("src/auth/jwt.rs"), "pub fn sign_v2() {}\n").unwrap();

    let (code, out, _) = run_parley(
        &main_repo,
        &["--format", "json", "--agent", "agy-main", "brief"],
    );
    assert_eq!(code, 0);
    let brief: Value = serde_json::from_str(&out).unwrap();
    let warnings = brief["reality_warnings"].as_array().unwrap();
    let kinds: Vec<&str> = warnings.iter().filter_map(|w| w["kind"].as_str()).collect();
    assert!(kinds.contains(&"unclaimed_dirty"), "warnings: {warnings:?}");
    assert!(kinds.contains(&"foreign_dirty"), "warnings: {warnings:?}");
    assert!(kinds.contains(&"stale_evidence"), "warnings: {warnings:?}");

    // Ensure wt-idle (no active/stale session) was NOT scanned!
    let wt_idle_canon = std::fs::canonicalize(&wt_idle).unwrap();
    assert!(
        !warnings.iter().any(|w| {
            w["worktree"]
                .as_str()
                .is_some_and(|p| p.contains(wt_idle_canon.to_str().unwrap()))
        }),
        "inactive worktree should not be scanned: {warnings:?}"
    );
}

#[test]
fn test_secret_scanner_rejects_with_exit_4() {
    let (_tmp, main_repo, _wt_auth) = setup_repo_with_worktree();

    let (code, out, _) = run_parley(
        &main_repo,
        &[
            "--format",
            "json",
            "--agent",
            "agy",
            "fact",
            "aws.key",
            "Found AKIAIOSFODNN7EXAMPLE in env",
        ],
    );
    assert_eq!(code, 4, "expected exit code 4, got {code}, out={out}");
}

#[test]
fn test_lease_expiry_and_stale_transition() {
    let tmp = TempDir::new().unwrap();
    let store_dir = tmp.path().join("store");
    let mut cfg = Config::default();
    cfg.leases.session_ttl_seconds = 1;
    cfg.leases.claim_ttl_seconds = 1;
    cfg.leases.stale_grace_seconds = 1;

    let store = Store::open(&store_dir, cfg).unwrap();
    store
        .upsert_session(
            "agent-short",
            "codex",
            None,
            tmp.path().to_str().unwrap(),
            None,
            None,
            None,
            None,
            Some(1),
            false,
            None,
        )
        .unwrap();

    std::thread::sleep(std::time::Duration::from_millis(2200));
    let active = store.list_sessions(false).unwrap();
    assert!(active.is_empty(), "expected expired session to be swept");
    let all = store.list_sessions(true).unwrap();
    assert_eq!(all[0].status, "expired");
}

#[test]
fn test_init_idempotency_and_uninstall() {
    let (_tmp, main_repo, _wt_auth) = setup_repo_with_worktree();
    std::fs::write(main_repo.join("AGENTS.md"), "# Existing Project Rules\n").unwrap();
    std::fs::write(
        main_repo.join(".mcp.json"),
        r#"{"mcpServers":{"other":{"command":"echo"}}}"#,
    )
    .unwrap();

    let (code, _, stderr) = run_parley(&main_repo, &["init", "--durable", "--hooks", "--skill"]);
    assert_eq!(code, 0, "stderr: {stderr}");
    assert!(main_repo.join(".parley/config.toml").is_file());
    assert!(main_repo.join(".agents/skills/parley/SKILL.md").is_file());
    assert!(main_repo.join(".claude/settings.json").is_file());
    assert!(main_repo.join(".git/hooks/pre-commit").is_file());

    let agents_content = std::fs::read_to_string(main_repo.join("AGENTS.md")).unwrap();
    assert!(agents_content.contains("# Existing Project Rules"));
    assert_eq!(agents_content.matches("<!-- parley:start -->").count(), 1);

    let mcp_val: Value =
        serde_json::from_str(&std::fs::read_to_string(main_repo.join(".mcp.json")).unwrap())
            .unwrap();
    assert!(mcp_val["mcpServers"]["other"].is_object());
    assert!(mcp_val["mcpServers"]["parley"].is_object());

    // Second run must be idempotent.
    let (code, _, _) = run_parley(&main_repo, &["init", "--durable", "--hooks", "--skill"]);
    assert_eq!(code, 0);
    let agents_content2 = std::fs::read_to_string(main_repo.join("AGENTS.md")).unwrap();
    assert_eq!(agents_content2.matches("<!-- parley:start -->").count(), 1);

    // Uninstall removes managed artifacts while preserving existing content and durable dir.
    let (code, _, _) = run_parley(&main_repo, &["init", "--uninstall"]);
    assert_eq!(code, 0);
    let agents_after = std::fs::read_to_string(main_repo.join("AGENTS.md")).unwrap();
    assert!(agents_after.contains("# Existing Project Rules"));
    assert!(!agents_after.contains("<!-- parley:start -->"));
    assert!(!main_repo.join(".agents/skills/parley/SKILL.md").exists());
    assert!(main_repo.join(".parley/config.toml").is_file());
}

#[test]
fn test_project_id_and_shared_sibling_clones() {
    let tmp = TempDir::new().unwrap();
    let fake_home = tmp.path().join("home");
    let clone_a = tmp.path().join("clone-https");
    let clone_b = tmp.path().join("clone-ssh");
    std::fs::create_dir_all(&fake_home).unwrap();
    std::fs::create_dir_all(&clone_a).unwrap();
    std::fs::create_dir_all(&clone_b).unwrap();

    // Clone A uses an HTTPS origin.
    git(&clone_a, &["init", "-b", "main"]);
    git(
        &clone_a,
        &[
            "remote",
            "add",
            "origin",
            "https://github.com/Acme/DemoRepo.git",
        ],
    );
    // Clone B uses an SSH origin (no shared .git dir!).
    git(&clone_b, &["init", "-b", "main"]);
    git(
        &clone_b,
        &[
            "remote",
            "add",
            "origin",
            "git@github.com:acme/demorepo.git",
        ],
    );

    // The user joins both clones to one store in their own config.
    std::fs::create_dir_all(fake_home.join(".parley")).unwrap();
    std::fs::write(
        fake_home.join(".parley/config.toml"),
        format!(
            "[shared_stores]\n{:?} = \"demorepo\"\n{:?} = \"demorepo\"\n",
            clone_a.to_str().unwrap(),
            clone_b.to_str().unwrap()
        ),
    )
    .unwrap();

    // Record a fact in clone_a using HOME=fake_home.
    let out_a = parley_command()
        .current_dir(&clone_a)
        .env("HOME", &fake_home)
        .env_remove("PARLEY_AGENT_ID")
        .env_remove("PARLEY_DIR")
        .args([
            "--format",
            "json",
            "--agent",
            "codex-a",
            "fact",
            "shared.rule",
            "Both clones share this live fact",
        ])
        .output()
        .unwrap();
    assert!(
        out_a.status.success(),
        "stderr={}",
        String::from_utf8_lossy(&out_a.stderr)
    );

    // Brief from clone_b sees the exact same project_id and the fact from clone_a.
    let out_b = parley_command()
        .current_dir(&clone_b)
        .env("HOME", &fake_home)
        .env_remove("PARLEY_AGENT_ID")
        .env_remove("PARLEY_DIR")
        .args(["--format", "json", "--agent", "claude-b", "brief"])
        .output()
        .unwrap();
    assert!(
        out_b.status.success(),
        "stderr={}",
        String::from_utf8_lossy(&out_b.stderr)
    );
    let brief_b: Value = serde_json::from_slice(&out_b.stdout).unwrap();
    let proj_id = brief_b["project_id"].as_str().unwrap();
    assert_eq!(proj_id, "demorepo");
    assert_eq!(brief_b["facts"][0]["key"], "shared.rule");
    assert!(fake_home
        .join(format!(".local/share/parley/projects/{proj_id}/state.db"))
        .is_file());
}

#[test]
fn test_rejoin_clears_stale_summary() {
    let tmp = TempDir::new().unwrap();
    let repo = tmp.path().join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    git(&repo, &["init", "-b", "main"]);
    git(&repo, &["config", "user.email", "test@example.com"]);
    git(&repo, &["config", "user.name", "Test User"]);
    std::fs::write(repo.join("README.md"), "# Test\n").unwrap();
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "-m", "init"]);

    assert_eq!(
        run_parley(
            &repo,
            &["--agent", "rejoin-peer", "brief", "--summary", "Sprint 1"]
        )
        .0,
        0
    );
    assert_eq!(
        run_parley(
            &repo,
            &[
                "--agent",
                "rejoin-peer",
                "leave",
                "--summary",
                "Done Sprint 1"
            ]
        )
        .0,
        0
    );

    // Rejoining without --summary must NOT inherit the old exit summary.
    assert_eq!(run_parley(&repo, &["--agent", "rejoin-peer", "brief"]).0, 0);
    let (code, status_out, _) = run_parley(&repo, &["--format", "json", "status"]);
    assert_eq!(code, 0);
    let st: Value = serde_json::from_str(&status_out).unwrap();
    let sess = st["sessions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["agent_id"] == "rejoin-peer")
        .unwrap();
    assert_eq!(sess["status"], "active");
    assert!(
        sess["summary"].is_null(),
        "expected cleared summary, got {sess}"
    );
}

#[test]
fn test_write_only_agent_registers_session() {
    let tmp = TempDir::new().unwrap();
    let repo = init_plain_repo(&tmp);

    // An agent that only records a fact (never briefs/joins) must still be visible.
    let (code, _, err) = run_parley(
        &repo,
        &[
            "--harness",
            "antigravity",
            "fact",
            "build.cmd",
            "cargo build",
        ],
    );
    assert_eq!(code, 0, "stderr={err}");
    let st = status_json(&repo);
    let ids = active_session_ids(&st);
    assert_eq!(ids.len(), 1, "sessions={ids:?}");
    assert!(ids[0].starts_with("antigravity-"), "sessions={ids:?}");
}

#[test]
fn test_cli_reuses_agent_identity_instead_of_ghost() {
    let tmp = TempDir::new().unwrap();
    let repo = init_plain_repo(&tmp);

    // The agent joins through its own channel (MCP / explicit harness).
    let (code, _, err) = run_parley(&repo, &["--harness", "claude-code", "join"]);
    assert_eq!(code, 0, "stderr={err}");
    let agent = active_session_ids(&status_json(&repo)).pop().unwrap();

    // Its shell runs `parley with-lock` without --harness, with CLAUDECODE=1 set.
    let snap = tmp.path().join("inside.json");
    let inner = format!("{} --format json status > {}", bin(), snap.display());
    let (code, _, err) = run_parley_env(
        &repo,
        &["with-lock", "resource:cargo-test", "--", "sh", "-c", &inner],
        &[("CLAUDECODE", "1")],
    );
    assert_eq!(code, 0, "stderr={err}");
    let inside: Value = serde_json::from_str(&std::fs::read_to_string(&snap).unwrap()).unwrap();
    let lock_owner = inside["claims"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["globs"][0] == "resource:cargo-test")
        .map(|c| c["agent_id"].as_str().unwrap().to_string());
    assert_eq!(lock_owner.as_deref(), Some(agent.as_str()));

    // Undetectable harness, single agent session in the worktree: still reused.
    let (code, _, err) = run_parley(&repo, &["with-lock", "resource:x", "--", "true"]);
    assert_eq!(code, 0, "stderr={err}");

    let ids = active_session_ids(&status_json(&repo));
    assert_eq!(ids, vec![agent.clone()], "no other-* ghost expected");

    // Explicit --harness is never overridden.
    let (code, _, _) = run_parley(&repo, &["--harness", "codex", "join"]);
    assert_eq!(code, 0);
    assert_eq!(active_session_ids(&status_json(&repo)).len(), 2);
}

#[test]
fn test_branch_switch_and_shared_worktree_warnings() {
    let tmp = TempDir::new().unwrap();
    let repo = init_plain_repo(&tmp);
    assert_eq!(run_parley(&repo, &["init"]).0, 0);

    let brief = |agent: &str| -> Value {
        let (code, out, err) = run_parley(
            &repo,
            &[
                "--format",
                "json",
                "--agent",
                agent,
                "--harness",
                "codex",
                "brief",
            ],
        );
        assert_eq!(code, 0, "stderr={err}");
        serde_json::from_str(&out).unwrap()
    };

    // Solo agent on its own checkout: no workspace warnings.
    let b = brief("alpha");
    let kinds = reality_kinds(&b);
    assert!(!kinds.contains(&"shared_worktree".to_string()), "{kinds:?}");
    assert!(!kinds.contains(&"branch_changed".to_string()), "{kinds:?}");

    // A second agent joins the same checkout and switches the branch.
    brief("beta");
    git(&repo, &["checkout", "-b", "feature/beta"]);

    let b = brief("alpha");
    let kinds = reality_kinds(&b);
    assert!(kinds.contains(&"shared_worktree".to_string()), "{kinds:?}");
    assert!(kinds.contains(&"branch_changed".to_string()), "{kinds:?}");
    let changed = b["reality_warnings"]
        .as_array()
        .unwrap()
        .iter()
        .find(|w| w["kind"] == "branch_changed")
        .unwrap();
    let detail = changed["detail"].as_str().unwrap();
    assert!(
        detail.contains("`main`") && detail.contains("`feature/beta`"),
        "{detail}"
    );

    let (_, md, _) = run_parley(&repo, &["--agent", "alpha", "--harness", "codex", "brief"]);
    assert!(md.contains("shared_worktree"), "{md}");
}

#[test]
fn test_registry_and_discover_child_repos() {
    let tmp = TempDir::new().unwrap();
    let parent = tmp.path().join("workspace");
    let fake_home = tmp.path().join("parley-home");
    std::fs::create_dir_all(&parent).unwrap();
    std::fs::create_dir_all(&fake_home).unwrap();
    let home_str = fake_home.to_string_lossy().into_owned();

    let repo_a = parent.join("repo-a");
    let repo_b = parent.join("repo-b");
    for repo in [&repo_a, &repo_b] {
        std::fs::create_dir_all(repo).unwrap();
        git(repo, &["init", "-b", "main"]);
        git(repo, &["config", "user.email", "test@example.com"]);
        git(repo, &["config", "user.name", "Tester"]);
        std::fs::write(repo.join("README.md"), "# hi\n").unwrap();
        git(repo, &["add", "."]);
        git(repo, &["commit", "-m", "init"]);
    }

    // Enable repo-a and register an active peer in its store with PARLEY_HOME isolated.
    assert_eq!(
        run_parley_env(&repo_a, &["enable"], &[("PARLEY_HOME", &home_str)]).0,
        0
    );
    assert_eq!(
        run_parley_env(
            &repo_a,
            &["--agent", "codex-a", "--harness", "codex", "join"],
            &[("PARLEY_HOME", &home_str)],
        )
        .0,
        0
    );

    // Discover from parent folder without creating parent/.parley.
    let (code, out, err) = run_parley_env(
        &parent,
        &["--format", "json", "discover"],
        &[("PARLEY_HOME", &home_str)],
    );
    assert_eq!(code, 0, "stderr={err}");
    assert!(!parent.join(".parley").exists());

    let discovered: Value = serde_json::from_str(&out).unwrap();
    let projects = discovered.as_array().unwrap();
    let canon_a = std::fs::canonicalize(&repo_a)
        .unwrap()
        .to_string_lossy()
        .into_owned();
    let entry_a = projects
        .iter()
        .find(|p| p["repo_root"] == canon_a)
        .expect("repo-a discovered");
    assert_eq!(entry_a["relation"], "child");
    assert!(entry_a["active_peers"].as_u64().unwrap() >= 1);
    let canon_b = std::fs::canonicalize(&repo_b)
        .unwrap()
        .to_string_lossy()
        .into_owned();
    assert!(!projects.iter().any(|p| p["repo_root"] == canon_b));

    // Spawn MCP server at parent (outside any git repo) with isolated PARLEY_HOME.
    let mut child = parley_command()
        .current_dir(&parent)
        .env_remove("PARLEY_AGENT_ID")
        .env_remove("PARLEY_DIR")
        .env_remove("PARLEY_HARNESS")
        .env("PARLEY_HOME", &home_str)
        .args(["--format", "json", "mcp"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn parley mcp");

    let mut stdin = child.stdin.take().unwrap();
    let stdout = child.stdout.take().unwrap();
    let mut reader = BufReader::new(stdout);

    let init_req = json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "initialize",
        "params": {
            "protocolVersion": "2024-11-05",
            "capabilities": {},
            "clientInfo": { "name": "claude-code", "version": "1.0.0" }
        }
    });
    writeln!(stdin, "{}", serde_json::to_string(&init_req).unwrap()).unwrap();
    stdin.flush().unwrap();
    let mut line = String::new();
    reader.read_line(&mut line).unwrap();
    let init_resp: Value = serde_json::from_str(&line).unwrap();
    let instructions = init_resp["result"]["instructions"]
        .as_str()
        .expect("orchestrator instructions should announce active child repo");
    assert!(instructions.contains("repo-a"), "{instructions}");
    assert!(instructions.contains("parley_discover"), "{instructions}");

    let disc_req = json!({
        "jsonrpc": "2.0",
        "id": 2,
        "method": "tools/call",
        "params": { "name": "parley_discover", "arguments": {} }
    });
    writeln!(stdin, "{}", serde_json::to_string(&disc_req).unwrap()).unwrap();
    stdin.flush().unwrap();
    line.clear();
    reader.read_line(&mut line).unwrap();
    let disc_resp: Value = serde_json::from_str(&line).unwrap();
    let disc_json = mcp_json(&disc_resp);
    let mcp_projects = disc_json["projects"].as_array().unwrap();
    assert!(mcp_projects.iter().any(|p| p["repo_root"] == canon_a));
    assert!(!parent.join(".parley").exists());

    drop(stdin);
    let _ = child.wait();
}

#[test]
fn test_token_telemetry_spend_savings_and_stats_all() {
    let tmp = TempDir::new().unwrap();
    let repo = init_plain_repo(&tmp);
    let fake_home = tmp.path().join("parley-home");
    std::fs::create_dir_all(&fake_home).unwrap();
    let home_str = fake_home.to_string_lossy().into_owned();
    let repo_canon = std::fs::canonicalize(&repo)
        .unwrap()
        .to_string_lossy()
        .into_owned();

    // Configure durable docs so scope filtering saves measurable tokens on brief.
    std::fs::create_dir_all(repo.join(".parley")).unwrap();
    std::fs::write(
        repo.join(".parley/config.toml"),
        r#"schema_version = 2

[[docs]]
path = "docs/GLOBAL.md"
section = "Overview"
summary = "Shared repo guidelines"
scope = []

[[docs]]
path = "docs/OTHER_LANE.md"
section = "Details"
summary = "Large unrelated lane guide that should be filtered out for other callers"
scope = ["src/other/**"]
"#,
    )
    .unwrap();
    git(&repo, &["add", ".parley/config.toml"]);
    git(&repo, &["commit", "-m", "add parley config"]);
    let wt_peer = tmp.path().join("wt-peer");
    git(
        &repo,
        &[
            "worktree",
            "add",
            "-b",
            "peer-branch",
            wt_peer.to_str().unwrap(),
        ],
    );

    assert_eq!(
        run_parley_env(&repo, &["enable"], &[("PARLEY_HOME", &home_str)]).0,
        0
    );

    // Peer records a pinned fact, claims src/hot.rs, and creates a handoff from separate worktree.
    assert_eq!(
        run_parley_env(
            &wt_peer,
            &[
                "--agent",
                "codex-peer",
                "--harness",
                "codex",
                "fact",
                "build.rule",
                "Always run tests before merging",
                "--pinned",
            ],
            &[("PARLEY_HOME", &home_str)],
        )
        .0,
        0
    );
    assert_eq!(
        run_parley_env(
            &wt_peer,
            &[
                "--agent",
                "codex-peer",
                "--harness",
                "codex",
                "claim",
                "src/hot.rs",
                "--intent",
                "Editing hotspot",
            ],
            &[("PARLEY_HOME", &home_str)],
        )
        .0,
        0
    );
    let (_, h_out, _) = run_parley_env(
        &wt_peer,
        &[
            "--format",
            "json",
            "--agent",
            "codex-peer",
            "--harness",
            "codex",
            "handoff",
            "create",
            "--summary",
            "Ready for review",
        ],
        &[("PARLEY_HOME", &home_str)],
    );
    let h_val: Value = serde_json::from_str(&h_out).unwrap();
    let handoff_id = h_val["id"].as_str().unwrap().to_string();

    // Drive Claude Code MCP session: initialize, tools/list, full brief, empty delta brief,
    // conflicting claim, 1s wait timeout, and handoff accept.
    let mut child = parley_command()
        .current_dir(&repo)
        .env_remove("PARLEY_AGENT_ID")
        .env_remove("PARLEY_DIR")
        .env_remove("PARLEY_HARNESS")
        .env("PARLEY_HOME", &home_str)
        .args(["--agent", "claude-me", "mcp"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();

    let mut stdin = child.stdin.take().unwrap();
    let mut reader = BufReader::new(child.stdout.take().unwrap());
    let mut send = |req: Value| -> Value {
        writeln!(stdin, "{}", serde_json::to_string(&req).unwrap()).unwrap();
        stdin.flush().unwrap();
        let mut line = String::new();
        reader.read_line(&mut line).unwrap();
        serde_json::from_str(&line).unwrap()
    };

    let _ = send(json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "initialize",
        "params": { "clientInfo": { "name": "claude-code", "version": "1.0.0" } }
    }));
    let _ = send(json!({
        "jsonrpc": "2.0",
        "id": 2,
        "method": "tools/list",
        "params": {}
    }));
    let _ = send(json!({
        "jsonrpc": "2.0",
        "id": 3,
        "method": "tools/call",
        "params": {
            "name": "parley_brief",
            "arguments": { "mode": "full", "scope": ["src/mine.rs"] }
        }
    }));
    let _ = send(json!({
        "jsonrpc": "2.0",
        "id": 4,
        "method": "tools/call",
        "params": {
            "name": "parley_handoff",
            "arguments": { "action": "accept", "handoff_id": handoff_id }
        }
    }));
    // Delta brief once handoff is cleared and no new events/conflicts exist triggers empty_brief accounting.
    let _ = send(json!({
        "jsonrpc": "2.0",
        "id": 5,
        "method": "tools/call",
        "params": { "name": "parley_brief", "arguments": { "mode": "delta" } }
    }));
    let _ = send(json!({
        "jsonrpc": "2.0",
        "id": 6,
        "method": "tools/call",
        "params": {
            "name": "parley_claim",
            "arguments": { "globs": ["src/hot.rs"], "intent": "Check overlap" }
        }
    }));
    let _ = send(json!({
        "jsonrpc": "2.0",
        "id": 7,
        "method": "tools/call",
        "params": { "name": "parley_wait", "arguments": { "timeout_seconds": 1 } }
    }));
    drop(stdin);
    let _ = child.wait();

    // Hook silent check + hook conflict check.
    assert_eq!(
        run_parley_env(
            &repo,
            &[
                "--agent",
                "claude-me",
                "--harness",
                "claude-code",
                "hook",
                "pre-edit",
                "--file",
                "src/clean.rs"
            ],
            &[("PARLEY_HOME", &home_str)],
        )
        .0,
        0
    );
    assert_eq!(
        run_parley_env(
            &repo,
            &[
                "--agent",
                "claude-me",
                "--harness",
                "claude-code",
                "hook",
                "pre-edit",
                "--file",
                "src/hot.rs"
            ],
            &[("PARLEY_HOME", &home_str)],
        )
        .0,
        0
    );

    let (code, stats_out, err) = run_parley_env(
        &repo,
        &["--format", "json", "stats"],
        &[("PARLEY_HOME", &home_str)],
    );
    assert_eq!(code, 0, "stderr={err}");
    let stats: Value = serde_json::from_str(&stats_out).unwrap();
    // "mixed" when the clock ticked between the first event and the first record.
    let source = stats["source"].as_str().unwrap();
    assert!(["live_telemetry", "mixed"].contains(&source), "{stats}");
    assert!(
        stats["spend"]["mcp_schema_tokens"].as_u64().unwrap() > 0,
        "{stats}"
    );
    assert!(
        stats["spend"]["mcp_init_tokens"].as_u64().unwrap() > 0,
        "{stats}"
    );
    assert!(
        stats["spend"]["brief_tokens"].as_u64().unwrap() > 0,
        "{stats}"
    );
    assert!(
        stats["spend"]["empty_briefs"].as_u64().unwrap() >= 1,
        "{stats}"
    );
    assert!(
        stats["spend"]["wait_timeouts"].as_u64().unwrap() >= 1,
        "{stats}"
    );
    assert!(
        stats["impact"]["brief_compression_saved_tokens"]
            .as_u64()
            .unwrap()
            > 0,
        "{stats}"
    );
    assert!(
        stats["impact"]["docs_filtered_out"].as_u64().unwrap() >= 1,
        "{stats}"
    );
    assert!(
        stats["impact"]["conflicts_prevented"].as_u64().unwrap() >= 1,
        "{stats}"
    );
    assert!(
        stats["impact"]["handoffs_accepted"].as_u64().unwrap() >= 1,
        "{stats}"
    );
    assert!(
        stats["impact"]["silent_hook_checks"].as_u64().unwrap() >= 1,
        "{stats}"
    );
    assert!(
        stats["impact"]["cross_peer_facts_delivered"]
            .as_u64()
            .unwrap()
            >= 1,
        "{stats}"
    );

    let (code, all_out, err) = run_parley_env(
        &repo,
        &["--format", "json", "stats", "--all", "--home", &home_str],
        &[("PARLEY_HOME", &home_str)],
    );
    assert_eq!(code, 0, "stderr={err}");
    let all_val: Value = serde_json::from_str(&all_out).unwrap();
    assert!(all_val["repos"]
        .as_array()
        .unwrap()
        .iter()
        .any(|r| r["repo_root"] == repo_canon));
    assert!(
        all_val["totals"]["spend"]["total_tokens"].as_u64().unwrap()
            >= stats["spend"]["total_tokens"].as_u64().unwrap()
    );
}

#[test]
fn test_stats_backfills_legacy_db_without_telemetry_table() {
    let tmp = TempDir::new().unwrap();
    let repo = init_plain_repo(&tmp);
    let fake_home = tmp.path().join("parley-home");
    std::fs::create_dir_all(&fake_home).unwrap();
    let home_str = fake_home.to_string_lossy().into_owned();
    let repo_canon = std::fs::canonicalize(&repo)
        .unwrap()
        .to_string_lossy()
        .into_owned();

    assert_eq!(
        run_parley_env(&repo, &["enable"], &[("PARLEY_HOME", &home_str)]).0,
        0
    );
    assert_eq!(
        run_parley_env(
            &repo,
            &[
                "--agent",
                "codex-a",
                "--harness",
                "codex",
                "fact",
                "k1",
                "legacy fact",
                "--pinned"
            ],
            &[("PARLEY_HOME", &home_str)],
        )
        .0,
        0
    );
    assert_eq!(
        run_parley_env(
            &repo,
            &[
                "--agent",
                "codex-a",
                "--harness",
                "codex",
                "msg",
                "--allow-unknown-recipient",
                "--to",
                "@claude-b",
                "hello"
            ],
            &[("PARLEY_HOME", &home_str)],
        )
        .0,
        0
    );
    let (_, h_out, _) = run_parley_env(
        &repo,
        &[
            "--format",
            "json",
            "--agent",
            "codex-a",
            "--harness",
            "codex",
            "handoff",
            "create",
            "--summary",
            "legacy handoff",
        ],
        &[("PARLEY_HOME", &home_str)],
    );
    let handoff_id = serde_json::from_str::<Value>(&h_out).unwrap()["id"]
        .as_str()
        .unwrap()
        .to_string();
    assert_eq!(
        run_parley_env(
            &repo,
            &[
                "--agent",
                "claude-b",
                "--harness",
                "claude-code",
                "handoff",
                "accept",
                &handoff_id
            ],
            &[("PARLEY_HOME", &home_str)],
        )
        .0,
        0
    );
    let (_, p_out, _) = run_parley_env(
        &repo,
        &[
            "--format",
            "json",
            "--agent",
            "codex-a",
            "--harness",
            "codex",
            "propose",
            "create",
            "--key",
            "legacy.prop",
            "--title",
            "Use X",
            "--body",
            "Details",
        ],
        &[("PARLEY_HOME", &home_str)],
    );
    let prop_id = serde_json::from_str::<Value>(&p_out).unwrap()["id"]
        .as_str()
        .unwrap()
        .to_string();
    assert_eq!(
        run_parley_env(
            &repo,
            &[
                "--agent",
                "claude-b",
                "--harness",
                "claude-code",
                "propose",
                "vote",
                &prop_id,
                "--stance",
                "agree",
                "--ratify"
            ],
            &[("PARLEY_HOME", &home_str)],
        )
        .0,
        0
    );

    // Simulate a pre-0.5.1 DB by removing the telemetry table completely.
    let db_path = repo.join(".git/parley/state.db");
    {
        let conn = rusqlite::Connection::open(&db_path).unwrap();
        conn.execute("DROP TABLE IF EXISTS telemetry", []).unwrap();
    }

    // Read-only `stats --all` works without opening/migrating the DB.
    let (code, all_out, err) = run_parley_env(
        &repo,
        &["--format", "json", "stats", "--all", "--home", &home_str],
        &[("PARLEY_HOME", &home_str)],
    );
    assert_eq!(code, 0, "stderr={err}");
    let all_val: Value = serde_json::from_str(&all_out).unwrap();
    let entry = all_val["repos"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["repo_root"] == repo_canon)
        .expect("repo in stats --all");
    assert_eq!(entry["source"], "event_backfill");
    assert!(entry["backfilled_events"].as_u64().unwrap() > 0, "{entry}");
    assert!(
        entry["spend"]["total_tokens"].as_u64().unwrap() > 0,
        "{entry}"
    );
    assert!(
        entry["impact"]["handoffs_accepted"].as_u64().unwrap() >= 1,
        "{entry}"
    );
    assert!(
        entry["impact"]["proposals_ratified"].as_u64().unwrap() >= 1,
        "{entry}"
    );

    // Single-repo `stats` matches as well.
    let (code, one_out, err) = run_parley_env(
        &repo,
        &["--format", "json", "stats"],
        &[("PARLEY_HOME", &home_str)],
    );
    assert_eq!(code, 0, "stderr={err}");
    let one_val: Value = serde_json::from_str(&one_out).unwrap();
    assert_eq!(one_val["source"], "event_backfill");
    assert!(one_val["impact"]["proposals_ratified"].as_u64().unwrap() >= 1);
}

#[test]
fn test_harness_coalesced_when_omitted_on_later_calls() {
    let tmp = TempDir::new().unwrap();
    let repo = init_plain_repo(&tmp);

    let (code, join_out, err) = run_parley(
        &repo,
        &[
            "--format",
            "json",
            "--agent",
            "codex-coord",
            "--harness",
            "codex",
            "join",
        ],
    );
    assert_eq!(code, 0, "stderr={err}");
    assert_eq!(
        serde_json::from_str::<Value>(&join_out).unwrap()["harness"],
        "codex"
    );

    // Subsequent calls with --agent codex-coord and NO --harness keep `codex`.
    assert_eq!(
        run_parley(
            &repo,
            &["--agent", "codex-coord", "msg", "Checking harness"]
        )
        .0,
        0
    );
    assert_eq!(
        run_parley(
            &repo,
            &["--agent", "codex-coord", "brief", "--mode", "delta"]
        )
        .0,
        0
    );
    assert_eq!(run_parley(&repo, &["--agent", "codex-coord", "leave"]).0, 0);
    assert_eq!(run_parley(&repo, &["--agent", "codex-coord", "join"]).0, 0);

    let (code, st_out, err) = run_parley(&repo, &["--format", "json", "status"]);
    assert_eq!(code, 0, "stderr={err}");
    let st: Value = serde_json::from_str(&st_out).unwrap();
    let sess = st["sessions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["agent_id"] == "codex-coord")
        .unwrap();
    assert_eq!(sess["harness"], "codex", "session={sess}");
}

#[test]
fn test_shared_worktree_skipped_outside_git_and_respects_budget() {
    let tmp = TempDir::new().unwrap();
    let coord_dir = tmp.path().join("coord-only");
    std::fs::create_dir_all(&coord_dir).unwrap();

    assert_eq!(run_parley(&coord_dir, &["--agent", "peer-a", "brief"]).0, 0);
    let (code, b_out, err) = run_parley(
        &coord_dir,
        &["--format", "json", "--agent", "peer-b", "brief"],
    );
    assert_eq!(code, 0, "stderr={err}");
    let brief_val: Value = serde_json::from_str(&b_out).unwrap();
    let kinds = reality_kinds(&brief_val);
    assert!(
        !kinds.contains(&"shared_worktree".to_string()),
        "non-git coord dir should not emit shared_worktree warning: {kinds:?}"
    );

    // Inside a git repo, tiny max_tokens counts shared_worktree against budget.
    let git_repo = init_plain_repo(&tmp);
    assert_eq!(run_parley(&git_repo, &["--agent", "git-a", "brief"]).0, 0);
    let (code, tiny_out, err) = run_parley(
        &git_repo,
        &[
            "--format",
            "json",
            "--agent",
            "git-b",
            "brief",
            "--max-tokens",
            "45",
        ],
    );
    assert_eq!(code, 0, "stderr={err}");
    let tiny_val: Value = serde_json::from_str(&tiny_out).unwrap();
    assert_eq!(tiny_val["omitted"]["reality_warnings"], 1, "{tiny_val}");
}

#[test]
fn test_build_version_stamp_schema_version_and_mixed_build_warnings() {
    let tmp = TempDir::new().unwrap();
    let repo = tmp.path().join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    git(&repo, &["init", "-b", "main"]);
    git(&repo, &["config", "user.email", "test@example.com"]);
    git(&repo, &["config", "user.name", "Test User"]);
    std::fs::write(repo.join("README.md"), "# Build ID\n").unwrap();
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "-m", "init"]);

    // 1. `parley --version` includes pkg version and embedded commit/build stamp.
    let (code, ver_out, err) = run_parley(&repo, &["--version"]);
    assert_eq!(code, 0, "stderr={err}");
    assert!(
        ver_out.contains(&format!("{} (", env!("CARGO_PKG_VERSION"))) && ver_out.contains(')'),
        "expected git-stamped version, got: {ver_out}"
    );

    assert_eq!(run_parley(&repo, &["init"]).0, 0);

    // 2. MCP `initialize` `serverInfo.version` uses build_version() / PARLEY_BUILD_ID.
    let mut child = parley_command()
        .current_dir(&repo)
        .env_remove("PARLEY_AGENT_ID")
        .env_remove("PARLEY_DIR")
        .env("PARLEY_BUILD_ID", "0.5.2 (mcp12345)")
        .args([
            "--agent",
            "mcp-build-peer",
            "--harness",
            "claude-code",
            "mcp",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let mut reader = BufReader::new(child.stdout.take().unwrap());
    writeln!(
        stdin,
        "{}",
        json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {}
        })
    )
    .unwrap();
    stdin.flush().unwrap();
    let mut line = String::new();
    reader.read_line(&mut line).unwrap();
    let init_val: Value = serde_json::from_str(&line).unwrap();
    assert_eq!(
        init_val["result"]["serverInfo"]["version"],
        "0.5.2 (mcp12345)"
    );
    drop(stdin);
    let _ = child.wait();

    // 3. Join peers across two different build IDs -> status, watch --once, and doctor report schema v2 + mixed-build warning.
    assert_eq!(
        run_parley_env(
            &repo,
            &["--agent", "peer-old", "join"],
            &[("PARLEY_BUILD_ID", "0.5.1 (old11111)")]
        )
        .0,
        0
    );
    assert_eq!(
        run_parley_env(
            &repo,
            &["--agent", "peer-new", "join"],
            &[("PARLEY_BUILD_ID", "0.5.2 (new22222)")]
        )
        .0,
        0
    );

    let (code, status_json, err) = run_parley_env(
        &repo,
        &["--format", "json", "status"],
        &[("PARLEY_BUILD_ID", "0.5.2 (new22222)")],
    );
    assert_eq!(code, 0, "stderr={err}");
    let status_val: Value = serde_json::from_str(&status_json).unwrap();
    assert_eq!(status_val["schema_version"], "2");
    assert_eq!(status_val["build_version"], "0.5.2 (new22222)");
    assert!(
        status_val["mixed_builds_warning"]
            .as_str()
            .is_some_and(|w| w.contains("0.5.1 (old11111)") && w.contains("0.5.2 (new22222)")),
        "expected mixed_builds_warning in status: {status_val}"
    );
    let old_sess = status_val["sessions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["agent_id"] == "peer-old")
        .unwrap();
    assert_eq!(old_sess["build_id"], "0.5.1 (old11111)");

    let (code, watch_md, err) = run_parley_env(
        &repo,
        &["watch", "--once"],
        &[("PARLEY_BUILD_ID", "0.5.2 (new22222)")],
    );
    assert_eq!(code, 0, "stderr={err}");
    assert!(watch_md.contains("WARNING: mixed parley builds"));
    assert!(watch_md.contains("build: `0.5.1 (old11111)`"));

    let (code, doc_json, err) = run_parley_env(
        &repo,
        &["--format", "json", "doctor"],
        &[("PARLEY_BUILD_ID", "0.5.2 (new22222)")],
    );
    assert_eq!(code, 0, "stderr={err}");
    let doc_val: Value = serde_json::from_str(&doc_json).unwrap();
    assert_eq!(doc_val["schema_version"], "2");
    assert_eq!(doc_val["session_builds"]["0.5.1 (old11111)"][0], "peer-old");
    assert!(doc_val["mixed_builds_warning"].is_string());
}

#[test]
fn test_readonly_log_and_observer_session() {
    let dir = TempDir::new().unwrap();
    let repo = init_plain_repo(&dir);

    // 1. Running `parley log` in an uninitialized repo succeeds and creates nothing.
    let (c, out, err) = run_parley(&repo, &["log"]);
    assert_eq!(c, 0, "log on uninitialized repo failed: {err}");
    assert_eq!(out.trim(), "No events.");
    assert!(!repo.join(".git").join("parley").exists());
    assert!(!repo.join(".parley").exists());

    let (c, out_json, err) = run_parley(&repo, &["--format", "json", "log"]);
    assert_eq!(c, 0, "json log on uninitialized repo failed: {err}");
    let parsed: Value = serde_json::from_str(&out_json).unwrap();
    assert_eq!(parsed.as_array().unwrap().len(), 0);
    assert!(!repo.join(".git").join("parley").exists());

    // 2. Initialize store via alice & bob and exchange a message.
    let (c, _, err) = run_parley(&repo, &["--agent", "alice", "--harness", "codex", "join"]);
    assert_eq!(c, 0, "alice join failed: {err}");
    let (c, _, err) = run_parley(
        &repo,
        &[
            "--agent",
            "alice",
            "msg",
            "--allow-unknown-recipient",
            "--to",
            "bob",
            "hello from alice",
        ],
    );
    assert_eq!(c, 0, "alice msg failed: {err}");

    let (c, status_before_s, err) = run_parley(&repo, &["--format", "json", "status"]);
    assert_eq!(c, 0, "status before failed: {err}");
    let status_before: Value = serde_json::from_str(&status_before_s).unwrap();
    let seq_before = status_before["latest_seq"].as_i64().unwrap();
    let sessions_before = status_before["sessions"].as_array().unwrap().len();

    // Wait-free read-only `parley log` by a third identity neither joins nor bumps seq/telemetry.
    let (c, log_out, err) = run_parley(
        &repo,
        &[
            "--format",
            "json",
            "--agent",
            "tailer",
            "log",
            "--since",
            "0",
            "--type",
            "message.*",
        ],
    );
    assert_eq!(c, 0, "filtered log failed: {err}");
    let events: Value = serde_json::from_str(&log_out).unwrap();
    let ev_arr = events.as_array().unwrap();
    assert_eq!(ev_arr.len(), 1);
    assert_eq!(ev_arr[0]["type"], "message.sent");
    assert_eq!(ev_arr[0]["actor"], "alice");

    let (c, status_after_s, err) = run_parley(&repo, &["--format", "json", "status"]);
    assert_eq!(c, 0, "status after failed: {err}");
    let status_after: Value = serde_json::from_str(&status_after_s).unwrap();
    assert_eq!(status_after["latest_seq"].as_i64().unwrap(), seq_before);
    assert_eq!(
        status_after["sessions"].as_array().unwrap().len(),
        sessions_before
    );

    // 3. Observer session marks observer=true, blocks claim, preserves on brief, clears on rejoin.
    let (c, join_obs_md, err) = run_parley(
        &repo,
        &[
            "--agent",
            "obs",
            "--harness",
            "claude",
            "join",
            "--observer",
        ],
    );
    assert_eq!(c, 0, "observer join failed: {err}");
    assert!(join_obs_md.contains("[observer]"), "got: {join_obs_md}");

    let (c, status_obs_md, err) = run_parley(&repo, &["status"]);
    assert_eq!(c, 0, "status md failed: {err}");
    assert!(status_obs_md.contains("[observer]"), "got: {status_obs_md}");

    let (c, brief_obs_md, err) = run_parley(&repo, &["--agent", "obs", "brief"]);
    assert_eq!(c, 0, "observer brief failed: {err}");
    assert!(
        brief_obs_md.contains("Observer session: read-only mode"),
        "expected observer notice in brief:\n{brief_obs_md}"
    );

    let (c, _claim_out, claim_err) = run_parley(&repo, &["--agent", "obs", "claim", "src/lib.rs"]);
    assert_ne!(c, 0, "observer claim must fail");
    assert!(
        claim_err.contains("observer mode"),
        "expected observer rejection message, got: {claim_err}"
    );

    // Rejoining without --observer restores write/claim capability.
    let (c, rejoin_md, err) = run_parley(&repo, &["--agent", "obs", "join"]);
    assert_eq!(c, 0, "rejoin failed: {err}");
    assert!(!rejoin_md.contains("[observer]"), "got: {rejoin_md}");

    let (c, claim_ok_out, claim_ok_err) =
        run_parley(&repo, &["--agent", "obs", "claim", "src/lib.rs"]);
    assert_eq!(c, 0, "claim after clearing observer failed: {claim_ok_err}");
    assert!(claim_ok_out.contains("src/lib.rs"));
}

#[test]
fn test_upgrade_notify_reaches_left_and_expired_sessions_directly() {
    let dir = tempfile::tempdir().unwrap();
    let repo = init_plain_repo(&dir);
    let repo = repo.as_path();

    let (c, _, err) = run_parley_env(
        repo,
        &["init", "--agent", "coord-init", "--harness", "codex"],
        &[
            ("PARLEY_BUILD_ID", "0.5.1 (old11111)"),
            ("PARLEY_BUILD_RANK", "0001"),
        ],
    );
    assert_eq!(c, 0, "init failed: {err}");

    // Short session TTL + zero stale grace so agent-b expires deterministically.
    std::fs::create_dir_all(repo.join(".parley")).unwrap();
    std::fs::write(
        repo.join(".parley").join("config.toml"),
        "[leases]\nsession_ttl_seconds = 1\nstale_grace_seconds = 0\nclaim_ttl_seconds = 1\n",
    )
    .unwrap();

    // 1. Agent A joins on old build 0.5.1 and leaves (typical end-of-turn MCP coordinator).
    let (c, _, err) = run_parley_env(
        repo,
        &["--agent", "agent-a", "--harness", "codex", "join"],
        &[
            ("PARLEY_BUILD_ID", "0.5.1 (old11111)"),
            ("PARLEY_BUILD_RANK", "0001"),
        ],
    );
    assert_eq!(c, 0, "agent-a join failed: {err}");
    let (c, _, err) = run_parley_env(
        repo,
        &["--agent", "agent-a", "leave"],
        &[
            ("PARLEY_BUILD_ID", "0.5.1 (old11111)"),
            ("PARLEY_BUILD_RANK", "0001"),
        ],
    );
    assert_eq!(c, 0, "agent-a leave failed: {err}");

    // 2. Agent B joins with 1s TTL on old build 0.5.1, then let lease expire.
    let (c, _, err) = run_parley_env(
        repo,
        &[
            "--agent",
            "agent-b",
            "--harness",
            "claude-code",
            "join",
            "--ttl",
            "1",
        ],
        &[
            ("PARLEY_BUILD_ID", "0.5.1 (old11111)"),
            ("PARLEY_BUILD_RANK", "0001"),
        ],
    );
    assert_eq!(c, 0, "agent-b join failed: {err}");
    std::thread::sleep(std::time::Duration::from_millis(2100));

    // 3. Spawn a long-lived stdio MCP server on old build 0.5.1 and keep it alive during `upgrade`.
    let mut mcp_child = parley_command()
        .current_dir(repo)
        .args(["--agent", "mcp-old", "mcp", "--no-auto-upgrade"])
        .env("PARLEY_BUILD_ID", "0.5.1 (old11111)")
        .env("PARLEY_BUILD_RANK", "0001")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .expect("spawn old mcp server");
    {
        let stdin = mcp_child.stdin.as_mut().unwrap();
        let stdout = mcp_child.stdout.as_mut().unwrap();
        let mut reader = BufReader::new(stdout);
        writeln!(
            stdin,
            r#"{{"jsonrpc":"2.0","id":1,"method":"initialize","params":{{"protocolVersion":"2024-11-05"}}}}"#
        )
        .unwrap();
        stdin.flush().unwrap();
        let mut resp = String::new();
        reader.read_line(&mut resp).unwrap();
        writeln!(
            stdin,
            r#"{{"jsonrpc":"2.0","id":2,"method":"tools/list","params":{{}}}}"#
        )
        .unwrap();
        stdin.flush().unwrap();
        resp.clear();
        reader.read_line(&mut resp).unwrap();
        writeln!(
            stdin,
            r#"{{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{{"name":"parley_brief","arguments":{{"agent_id":"mcp-old","harness":"codex"}}}}}}"#
        )
        .unwrap();
        stdin.flush().unwrap();
        resp.clear();
        reader.read_line(&mut resp).unwrap();
    }

    // 4. On new build 0.5.2, run `parley upgrade --notify`.
    let (c, upg_s, err) = run_parley_env(
        repo,
        &["--format", "json", "upgrade", "--notify"],
        &[
            ("PARLEY_BUILD_ID", "0.5.2 (new22222)"),
            ("PARLEY_BUILD_RANK", "0002"),
        ],
    );
    assert_eq!(c, 0, "upgrade --notify failed: {err}");
    let upg: Value = serde_json::from_str(&upg_s).unwrap();
    let outdated = upg["outdated_sessions"].as_array().unwrap();
    assert!(
        outdated.iter().any(|s| s["agent_id"] == "agent-a"
            && s["state"] == "finished"
            && s["notify_eligible"] == false),
        "expected left agent-a labelled finished and ineligible for notify: {upg}"
    );
    assert!(
        outdated.iter().any(|s| s["agent_id"] == "agent-b"
            && s["state"] == "expired"
            && s["notify_eligible"] == false),
        "expected expired agent-b without live server in outdated_sessions: {upg}"
    );
    let notified_agents = upg["notified_agents"].as_array().unwrap();
    assert!(!notified_agents.iter().any(|a| a == "agent-a"));
    assert!(!notified_agents.iter().any(|a| a == "agent-b"));
    assert!(notified_agents.iter().any(|a| a == "mcp-old"));
    assert!(
        upg["mcp_servers"]
            .as_array()
            .unwrap()
            .iter()
            .any(|srv| srv["build_id"] == "0.5.1 (old11111)" && srv["up_to_date"] == false),
        "expected outdated MCP server PID in upgrade report: {upg}"
    );

    // Markdown output shows MCP Server Processes and labels finished sessions clearly.
    let (c, upg_md, _) = run_parley_env(
        repo,
        &["upgrade"],
        &[
            ("PARLEY_BUILD_ID", "0.5.2 (new22222)"),
            ("PARLEY_BUILD_RANK", "0002"),
        ],
    );
    assert_eq!(c, 0);
    assert!(upg_md.contains("MCP Server Processes"), "md={upg_md}");
    assert!(upg_md.contains("finished"), "md={upg_md}");
    assert!(upg_md.contains("expired"), "md={upg_md}");

    // 5. `mcp-old` comes back with a tightly budgeted delta brief and sees the direct warning!
    let (c, brief_m_s, err) = run_parley_env(
        repo,
        &[
            "--format",
            "json",
            "--agent",
            "mcp-old",
            "brief",
            "--mode",
            "delta",
            "--max-tokens",
            "400",
        ],
        &[
            ("PARLEY_BUILD_ID", "0.5.1 (old11111)"),
            ("PARLEY_BUILD_RANK", "0001"),
        ],
    );
    assert_eq!(c, 0, "mcp-old brief failed: {err}");
    let brief_m: Value = serde_json::from_str(&brief_m_s).unwrap();
    assert!(
        brief_m["unread_messages"]
            .as_array()
            .unwrap()
            .iter()
            .any(|m| {
                m["kind"] == "warning"
                    && m["to"].as_array().unwrap().iter().any(|t| t == "@mcp-old")
                    && m["body"].as_str().unwrap().contains("0.5.2 (new22222)")
            }),
        "expected direct @mcp-old upgrade warning in bounded delta brief: {brief_m}"
    );

    // Closing stdio removes the MCP server PID row cleanly.
    drop(mcp_child.stdin.take());
    let _ = mcp_child.wait();
    let (c, st_s, _) = run_parley(repo, &["--format", "json", "status"]);
    assert_eq!(c, 0);
    let st: Value = serde_json::from_str(&st_s).unwrap();
    assert!(
        st["mcp_servers"].as_array().is_none_or(|a| a.is_empty()),
        "expected stdio mcp_servers row cleaned up on EOF: {st}"
    );
}

#[test]
fn test_upgrade_notify_20_finished_workers_single_live_server_dry_run_and_cap() {
    use std::io::{BufRead, BufReader, Write};
    use std::process::Stdio;

    let dir = TempDir::new().unwrap();
    let repo_pb = init_plain_repo(&dir);
    let repo = repo_pb.as_path();
    let old_env = [
        ("PARLEY_BUILD_ID", "0.5.2 (build-n)"),
        ("PARLEY_BUILD_RANK", "0001"),
    ];
    let new_env = [
        ("PARLEY_BUILD_ID", "0.5.3 (build-n1)"),
        ("PARLEY_BUILD_RANK", "0002"),
    ];

    // 1. 20 workers join and leave on build N.
    for i in 1..=20 {
        let aid = format!("worker-{i:02}");
        let (c, _, err) = run_parley_env(repo, &["--agent", &aid, "join"], &old_env);
        assert_eq!(c, 0, "worker join failed: {err}");
        let (c, _, err) = run_parley_env(repo, &["--agent", &aid, "leave"], &old_env);
        assert_eq!(c, 0, "worker leave failed: {err}");
    }

    // 2. Start MCP server before `parley enable` so `initialize` does not auto-join, then enable
    //    the repo and call `tools/list`: `mcp_servers` row must have `last_agent_id = null`.
    let mut mcp_child = parley_command()
        .current_dir(repo)
        .args(["mcp", "--no-auto-upgrade"])
        .env("PARLEY_BUILD_ID", "0.5.2 (build-n)")
        .env("PARLEY_BUILD_RANK", "0001")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .expect("spawn old mcp server");
    let mut stdin = mcp_child.stdin.take().unwrap();
    let mut reader = BufReader::new(mcp_child.stdout.take().unwrap());
    let mut line = String::new();

    writeln!(
        stdin,
        r#"{{"jsonrpc":"2.0","id":1,"method":"initialize","params":{{}}}}"#
    )
    .unwrap();
    stdin.flush().unwrap();
    reader.read_line(&mut line).unwrap();

    let (c, _, err) = run_parley_env(repo, &["enable"], &old_env);
    assert_eq!(c, 0, "enable failed: {err}");

    writeln!(
        stdin,
        r#"{{"jsonrpc":"2.0","id":2,"method":"tools/list","params":{{}}}}"#
    )
    .unwrap();
    stdin.flush().unwrap();
    line.clear();
    reader.read_line(&mut line).unwrap();

    let (c, st_before_s, _) = run_parley(repo, &["--format", "json", "status"]);
    assert_eq!(c, 0);
    let st_before: Value = serde_json::from_str(&st_before_s).unwrap();
    let srv_row = st_before["mcp_servers"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["pid"] == mcp_child.id())
        .unwrap();
    assert!(
        srv_row.get("last_agent_id").is_none() || srv_row["last_agent_id"].is_null(),
        "tools/list must not set last_agent_id: {srv_row}"
    );

    writeln!(
        stdin,
        r#"{{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{{"name":"parley_brief","arguments":{{"agent_id":"keeper","harness":"codex"}}}}}}"#
    )
    .unwrap();
    stdin.flush().unwrap();
    line.clear();
    reader.read_line(&mut line).unwrap();
    let rpc3: Value = serde_json::from_str(&line).unwrap();
    assert_ne!(
        rpc3["result"]["isError"],
        serde_json::json!(true),
        "parley_brief failed: {rpc3}"
    );

    let (c, _, err) = run_parley_env(repo, &["--agent", "keeper", "leave"], &old_env);
    assert_eq!(c, 0, "keeper leave failed: {err}");

    // 3. On build N+1, `upgrade --notify` messages ONLY `keeper`, while the 20 left workers
    //    stay in the report labelled `finished` and receive 0 notifications.
    let (c, upg_s, err) =
        run_parley_env(repo, &["--format", "json", "upgrade", "--notify"], &new_env);
    assert_eq!(c, 0, "upgrade --notify failed: {err}");
    let upg: Value = serde_json::from_str(&upg_s).unwrap();
    assert_eq!(upg["notified_agents"], serde_json::json!(["keeper"]));
    let outdated = upg["outdated_sessions"].as_array().unwrap();
    assert_eq!(
        outdated
            .iter()
            .filter(|s| s["state"] == "finished" && s["notify_eligible"] == false)
            .count(),
        20,
        "expected all 20 left workers labelled finished: {upg}"
    );

    // 4. Kill MCP server abruptly (SIGKILL) -> next `status` prunes dead mcp_servers row via PID/lstart check!
    drop(stdin);
    let _ = mcp_child.kill();
    let _ = mcp_child.wait();
    let (c, st_after_s, _) = run_parley(repo, &["--format", "json", "status"]);
    assert_eq!(c, 0);
    let st_after: Value = serde_json::from_str(&st_after_s).unwrap();
    assert!(
        st_after["mcp_servers"]
            .as_array()
            .is_none_or(|a| a.is_empty()),
        "expected killed MCP server row pruned automatically: {st_after}"
    );

    // 5. >5 live outdated sessions require `--yes` or `--limit N`, and `--dry-run` sends 0 messages.
    for i in 1..=6 {
        let aid = format!("live-old-{i:02}");
        let (c, _, err) = run_parley_env(repo, &["--agent", &aid, "join"], &old_env);
        assert_eq!(c, 0, "live-old join failed: {err}");
    }
    let (c, dry_s, err) = run_parley_env(
        repo,
        &["--format", "json", "upgrade", "--notify", "--dry-run"],
        &new_env,
    );
    assert_eq!(c, 0, "upgrade --notify --dry-run failed: {err}");
    let dry: Value = serde_json::from_str(&dry_s).unwrap();
    assert_eq!(dry["dry_run"], true);
    assert_eq!(dry["notified"], false);
    assert_eq!(dry["planned_notifications"].as_array().unwrap().len(), 6);

    let (c, _, cap_err) = run_parley_env(repo, &["upgrade", "--notify"], &new_env);
    assert_ne!(c, 0, "expected cap failure above 5 without --yes/--limit");
    assert!(cap_err.contains("--yes") && cap_err.contains("--limit"));

    let (c, lim_s, err) = run_parley_env(
        repo,
        &["--format", "json", "upgrade", "--notify", "--limit", "2"],
        &new_env,
    );
    assert_eq!(c, 0, "upgrade --notify --limit 2 failed: {err}");
    let lim: Value = serde_json::from_str(&lim_s).unwrap();
    assert_eq!(lim["notified"], true);
    assert_eq!(lim["notified_agents"].as_array().unwrap().len(), 2);

    let (c, yes_s, err) = run_parley_env(
        repo,
        &["--format", "json", "upgrade", "--notify", "--yes"],
        &new_env,
    );
    assert_eq!(c, 0, "upgrade --notify --yes failed: {err}");
    let yes: Value = serde_json::from_str(&yes_s).unwrap();
    assert_eq!(yes["notified"], true);
    assert_eq!(yes["notified_agents"].as_array().unwrap().len(), 6);
}

/// Leaving is final for the hooks: the leave result names what was left unread, the
/// Stop hook does not hold the turn open afterwards, and a path the agent released
/// itself does not come back as "your ended claim was claimed".
#[test]
fn test_leave_reports_unread_and_stays_quiet_afterwards() {
    let tmp = TempDir::new().unwrap();
    let repo = init_plain_repo(&tmp);
    let (code, _, err) = run_parley(&repo, &["enable"]);
    assert_eq!(code, 0, "enable: {err}");
    let run = |agent: &str, rest: &[&str]| {
        let mut args = vec!["--agent", agent, "--harness", "claude-code"];
        args.extend_from_slice(rest);
        let (code, out, err) = run_parley(&repo, &args);
        assert_eq!(code, 0, "{agent} {rest:?}: {err}");
        out
    };
    run("me", &["brief"]);
    run("me", &["claim", "docs/API.md", "--intent", "my section"]);
    run("peer", &["brief"]);
    run(
        "peer",
        &[
            "msg",
            "--to",
            "me",
            "--kind",
            "question",
            "which field name?",
        ],
    );

    // The Stop hook raises the unread question while the agent is in the project.
    let stop = json!({ "hook_event_name": "Stop", "stop_hook_active": false });
    let stop_args = ["--agent", "me", "--harness", "claude-code", "hook", "stop"];
    let (_, before, _) = run_hook_with_payload(&repo, &stop_args, &stop);
    assert!(
        before.contains("which field name?"),
        "live agent is told: {before}"
    );

    // A second question arrives; the agent leaves without reading it.
    run(
        "peer",
        &[
            "msg",
            "--to",
            "me",
            "--kind",
            "question",
            "and which format?",
        ],
    );
    let resps = mcp_session(
        &repo,
        &["--agent", "me", "--harness", "claude-code", "mcp"],
        &[mcp_call(1, "parley_leave", json!({ "summary": "done" }))],
    );
    let left = mcp_text(&resps[0]);
    assert!(
        left.starts_with("ok left") && left.contains("you left without reading"),
        "leave names what was not read: {left}"
    );

    // After leaving: a third message does not hold the turn open.
    run(
        "peer",
        &["msg", "--to", "me", "--kind", "question", "still there?"],
    );
    let (code, after, err) = run_hook_with_payload(&repo, &stop_args, &stop);
    assert_eq!(code, 0, "stop hook: {err}");
    assert!(
        after.trim().is_empty(),
        "left agent is not pulled back: {after}"
    );

    // The peer takes the path the agent released by leaving: no takeover warning.
    run("peer", &["claim", "docs/API.md", "--intent", "my turn"]);
    let st = status_json(&repo);
    let msgs = st["recent_messages"]
        .as_array()
        .expect("status lists recent messages");
    assert!(
        msgs.iter()
            .any(|m| m["body"].as_str().unwrap_or("").contains("still there?")),
        "the message list is the real one: {msgs:?}"
    );
    assert!(
        !msgs.iter().any(|m| m["body"]
            .as_str()
            .unwrap_or("")
            .contains("Your ended claim")),
        "a voluntary release is not reported as a loss: {msgs:?}"
    );
}

#[test]
fn test_stopped_sessions_successor_inference_replaces_orphans_and_stale_cursor() {
    let tmp = TempDir::new().unwrap();
    let repo = init_plain_repo(&tmp);
    let fake_home = tmp.path().join("parley-home");
    std::fs::create_dir_all(&fake_home).unwrap();
    let home_str = fake_home.to_string_lossy().into_owned();
    assert_eq!(
        run_parley_env(&repo, &["enable"], &[("PARLEY_HOME", &home_str)]).0,
        0
    );

    // 1. Stopped (`leave --final --reason`) vs turn-end `leave`, plus rejoin clearing `stopped`.
    assert_eq!(run_parley(&repo, &["--agent", "coord-old", "join"]).0, 0);
    assert_eq!(
        run_parley(&repo, &["--agent", "coord-old", "claim", "lane:pr-12"]).0,
        0
    );
    let (code, leave_out, err) = run_parley(
        &repo,
        &[
            "--format",
            "json",
            "--agent",
            "coord-old",
            "leave",
            "--final",
            "--reason",
            "budget stop",
        ],
    );
    assert_eq!(code, 0, "stderr={err}");
    let leave_val: Value = serde_json::from_str(&leave_out).unwrap();
    assert_eq!(leave_val["status"], "stopped");
    assert_eq!(leave_val["final"], true);
    assert_eq!(leave_val["returning"], false);
    assert_eq!(leave_val["stop_reason"], "budget stop");

    assert_eq!(run_parley(&repo, &["--agent", "coord-turn", "join"]).0, 0);
    let (code, turn_out, err) = run_parley(
        &repo,
        &[
            "--format",
            "json",
            "--agent",
            "coord-turn",
            "leave",
            "--summary",
            "turn done",
        ],
    );
    assert_eq!(code, 0, "stderr={err}");
    let turn_val: Value = serde_json::from_str(&turn_out).unwrap();
    assert_eq!(turn_val["status"], "left");
    assert_eq!(turn_val["returning"], true);

    let (code, obs_brief, err) = run_parley(
        &repo,
        &["--format", "json", "--agent", "observer-peer", "brief"],
    );
    assert_eq!(code, 0, "stderr={err}");
    let obs_val: Value = serde_json::from_str(&obs_brief).unwrap();
    let stopped_peers = obs_val["stopped_peers"].as_array().unwrap();
    assert!(
        stopped_peers
            .iter()
            .any(|p| p["agent_id"] == "coord-old" && p["reason"] == "budget stop"),
        "{obs_val}"
    );
    assert!(
        !stopped_peers.iter().any(|p| p["agent_id"] == "coord-turn"),
        "turn-end leave must not be listed as stopped: {obs_val}"
    );

    let (code, disc_md, err) = run_parley(&repo, &["discover", "--home", &home_str]);
    assert_eq!(code, 0, "stderr={err}");
    assert!(disc_md.contains("coord-old"), "{disc_md}");
    assert!(disc_md.contains("budget stop"), "{disc_md}");

    // Rejoining clears stopped status back to active.
    assert_eq!(run_parley(&repo, &["--agent", "coord-old", "join"]).0, 0);
    assert_eq!(
        run_parley(&repo, &["--agent", "coord-old", "claim", "lane:pr-12"]).0,
        0
    );
    let (code, brief_after_rejoin, err) = run_parley(
        &repo,
        &["--format", "json", "--agent", "observer-peer", "brief"],
    );
    assert_eq!(code, 0, "stderr={err}");
    let rejoined_val: Value = serde_json::from_str(&brief_after_rejoin).unwrap();
    assert!(
        rejoined_val.get("stopped_peers").is_none()
            || rejoined_val["stopped_peers"].as_array().unwrap().is_empty(),
        "{rejoined_val}"
    );

    // Final stop again for successor & orphan checks.
    assert_eq!(
        run_parley(
            &repo,
            &[
                "--agent",
                "coord-old",
                "leave",
                "--final",
                "--reason",
                "budget stop",
            ]
        )
        .0,
        0
    );

    // 2. Successor inference: `coord-new` takes `lane:pr-12`, and warnings to `@coord-old` name it.
    assert_eq!(run_parley(&repo, &["--agent", "coord-new", "join"]).0, 0);
    assert_eq!(
        run_parley(&repo, &["--agent", "coord-new", "claim", "lane:pr-12"]).0,
        0
    );

    let (code, q_out, err) = run_parley(
        &repo,
        &[
            "--format",
            "json",
            "--agent",
            "worker",
            "msg",
            "--to",
            "@coord-old",
            "--kind",
            "question",
            "Should pr-12 merge now?",
        ],
    );
    assert_eq!(code, 0, "stderr={err}");
    let q_val: Value = serde_json::from_str(&q_out).unwrap();
    let msg_warnings = q_val["warnings"].as_array().unwrap();
    assert!(
        msg_warnings.iter().any(|w| {
            let s = w.as_str().unwrap();
            s.contains("stopped") && s.contains("budget stop") && s.contains("@coord-new")
        }),
        "expected stopped + successor warning: {q_val}"
    );

    let (code, h_out, err) = run_parley(
        &repo,
        &[
            "--format",
            "json",
            "--agent",
            "worker",
            "handoff",
            "create",
            "--to",
            "@coord-old",
            "--summary",
            "PR 12 ready for coord-old",
        ],
    );
    assert_eq!(code, 0, "stderr={err}");
    let h_val: Value = serde_json::from_str(&h_out).unwrap();
    assert!(
        h_val["warnings"]
            .as_array()
            .unwrap()
            .iter()
            .any(|w| w.as_str().unwrap().contains("@coord-new")),
        "expected successor in handoff warning: {h_val}"
    );

    // 3. Another agent's full brief surfaces orphaned handoffs and unanswered requests for `coord-old`.
    let (code, b_md, err) = run_parley(&repo, &["--agent", "coord-new", "brief", "--mode", "full"]);
    assert_eq!(code, 0, "stderr={err}");
    assert!(b_md.contains("### Stopped Peers"), "{b_md}");
    assert!(b_md.contains("### Orphaned Handoffs"), "{b_md}");
    assert!(b_md.contains("PR 12 ready for coord-old"), "{b_md}");
    assert!(
        b_md.contains("### Unanswered Requests to Stopped/Expired Peers"),
        "{b_md}"
    );
    assert!(b_md.contains("Should pr-12 merge now?"), "{b_md}");

    // 4. `join --replaces` and `brief --replaces` reassign open tasks & pending handoffs.
    assert_eq!(
        run_parley(
            &repo,
            &[
                "--agent",
                "worker",
                "task",
                "add",
                "--id",
                "T-LEGACY",
                "--title",
                "Own legacy lane",
                "--owner",
                "coord-old",
            ]
        )
        .0,
        0
    );
    let (code, join_rep_out, err) = run_parley(
        &repo,
        &[
            "--agent",
            "coord-replacement",
            "join",
            "--replaces",
            "coord-old",
        ],
    );
    assert_eq!(code, 0, "stderr={err}");
    assert!(
        join_rep_out.contains("replaces `coord-old`"),
        "{join_rep_out}"
    );
    assert!(
        join_rep_out.contains("reassigned 1 task(s), 1 pending handoff(s)"),
        "{join_rep_out}"
    );

    let (code, rep_brief_out, err) = run_parley(
        &repo,
        &["--format", "json", "--agent", "coord-replacement", "brief"],
    );
    assert_eq!(code, 0, "stderr={err}");
    let rep_brief: Value = serde_json::from_str(&rep_brief_out).unwrap();
    assert!(
        rep_brief["pending_handoffs"]
            .as_array()
            .unwrap()
            .iter()
            .any(|h| h["summary"] == "PR 12 ready for coord-old"),
        "{rep_brief}"
    );
    assert!(
        rep_brief["tasks"]
            .as_array()
            .unwrap()
            .iter()
            .any(|t| t["id"] == "T-LEGACY" && t["owner"] == "coord-replacement"),
        "{rep_brief}"
    );

    // Verify `brief --replaces` also works via MCP `parley_brief`.
    assert_eq!(run_parley(&repo, &["--agent", "retired-peer", "join"]).0, 0);
    assert_eq!(
        run_parley(
            &repo,
            &[
                "--agent",
                "worker",
                "handoff",
                "create",
                "--to",
                "retired-peer",
                "--summary",
                "Handoff for retired-peer",
            ]
        )
        .0,
        0
    );
    let (code, _, err) = run_parley(
        &repo,
        &[
            "--agent",
            "retired-peer",
            "leave",
            "--final",
            "--reason",
            "done",
        ],
    );
    assert_eq!(code, 0, "stderr={err}");
    let resps = mcp_session(
        &repo,
        &["--agent", "fresh-mcp", "mcp"],
        &[mcp_call(
            1,
            "parley_brief",
            json!({ "replaces": "retired-peer", "format": "json" }),
        )],
    );
    let mcp_brief: Value = serde_json::from_str(mcp_text(&resps[0]).trim()).unwrap();
    assert!(
        mcp_brief["pending_handoffs"]
            .as_array()
            .unwrap()
            .iter()
            .any(|h| h["summary"] == "Handoff for retired-peer"),
        "{mcp_brief}"
    );

    // 5. Replying to a message past read cursor updates `message_reads` & triggers `stale_cursor`.
    assert_eq!(run_parley(&repo, &["--agent", "worker", "brief"]).0, 0);
    let (code, ask_out, err) = run_parley(
        &repo,
        &[
            "--format",
            "json",
            "--agent",
            "coord-replacement",
            "msg",
            "--to",
            "@worker",
            "--kind",
            "question",
            "Cursor check ping",
        ],
    );
    assert_eq!(code, 0, "stderr={err}");
    let ask_seq = serde_json::from_str::<Value>(&ask_out).unwrap()["seq"]
        .as_i64()
        .unwrap()
        .to_string();

    // Worker replies directly without running `brief --ack` first.
    let (code, reply_out, err) = run_parley(
        &repo,
        &[
            "--format",
            "json",
            "--agent",
            "worker",
            "msg",
            "--to",
            "@coord-replacement",
            "--reply-to",
            &ask_seq,
            "Acked via reply without advancing cursor",
        ],
    );
    assert_eq!(code, 0, "stderr={err}");
    let reply_val: Value = serde_json::from_str(&reply_out).unwrap();
    assert!(
        reply_val["warnings"]
            .as_array()
            .unwrap()
            .iter()
            .any(|w| w.as_str().unwrap().contains("read cursor is at seq")),
        "{reply_val}"
    );

    let (code, worker_brief_out, err) = run_parley(
        &repo,
        &["--format", "json", "--agent", "worker", "brief", "--no-ack"],
    );
    assert_eq!(code, 0, "stderr={err}");
    let worker_brief: Value = serde_json::from_str(&worker_brief_out).unwrap();
    assert!(
        worker_brief["reality_warnings"]
            .as_array()
            .unwrap()
            .iter()
            .any(|w| w["kind"] == "stale_cursor"),
        "expected stale_cursor reality warning: {worker_brief}"
    );
}

#[test]
fn test_suite_uses_a_scratch_home() {
    let tmp = TempDir::new().unwrap();
    let repo = init_plain_repo(&tmp);
    let (code, _, err) = run_parley(&repo, &["join"]);
    assert_eq!(code, 0, "stderr={err}");
    assert_ne!(
        Some(test_home().into_os_string()),
        std::env::var_os("HOME"),
        "tests must not run in the contributor's home"
    );
    assert!(
        test_home().join(".parley/registry.json").exists(),
        "the registry belongs in the scratch home of the test"
    );
}
