mod common;
#[allow(unused_imports)]
use common::*;

#[test]
fn test_multi_agent_worktree_lifecycle_and_force_steal() {
    let (_tmp, main_repo, wt_auth) = setup_repo_with_worktree();

    // 1. Antigravity joins main worktree, creates task & durable fact.
    let (code, _, stderr) = run_parley(
        &main_repo,
        &[
            "--format",
            "json",
            "--agent",
            "agy-main",
            "--harness",
            "antigravity",
            "brief",
            "--task",
            "T-014",
            "--summary",
            "Planning auth module",
        ],
    );
    assert_eq!(code, 0, "stderr: {stderr}");

    let (code, _, _) = run_parley(
        &main_repo,
        &[
            "--agent",
            "agy-main",
            "task",
            "add",
            "--id",
            "T-014",
            "--title",
            "Implement JWT refresh",
            "--status",
            "in_progress",
            "--owner",
            "codex-wt",
        ],
    );
    assert_eq!(code, 0);

    let (code, _, _) = run_parley(
        &main_repo,
        &[
            "--agent",
            "agy-main",
            "fact",
            "auth.ttl",
            "Access tokens expire in 15m",
            "--scope",
            "src/auth/**",
            "--durable",
        ],
    );
    assert_eq!(code, 0);
    assert!(main_repo.join(".parley/decisions/auth-ttl.md").is_file());

    // 2. Codex in linked worktree gets full brief and claims src/auth/**.
    let (code, out, _) = run_parley(
        &wt_auth,
        &[
            "--format",
            "json",
            "--agent",
            "codex-wt",
            "--harness",
            "codex",
            "brief",
        ],
    );
    assert_eq!(code, 0);
    let brief: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(brief["facts"][0]["key"], "auth.ttl");
    assert_eq!(brief["tasks"][0]["id"], "T-014");

    let (code, _, _) = run_parley(
        &wt_auth,
        &[
            "--agent",
            "codex-wt",
            "claim",
            "src/auth/**",
            "--intent",
            "Implement JWT",
        ],
    );
    assert_eq!(code, 0);

    // 3. Claude checks claim strictly -> exit code 3.
    let (code, out, _) = run_parley(
        &main_repo,
        &[
            "--format",
            "json",
            "--agent",
            "claude-rev",
            "--harness",
            "claude-code",
            "claim",
            "src/auth/jwt.rs",
            "--check-only",
            "--strict",
        ],
    );
    assert_eq!(code, 3, "expected exit code 3, got {code}, out={out}");

    // 4. Claude force-steals claim; active owner requires --reason, then Codex receives warning.
    let (code_no_reason, _, err_no_reason) = run_parley(
        &main_repo,
        &[
            "--agent",
            "claude-rev",
            "--harness",
            "claude-code",
            "claim",
            "src/auth/jwt.rs",
            "--force",
            "--intent",
            "Emergency hotfix",
        ],
    );
    assert_ne!(
        code_no_reason, 0,
        "expected --force without --reason to fail against active claim"
    );
    assert!(err_no_reason.contains("--reason"), "err={err_no_reason}");

    let (code, out, _) = run_parley(
        &main_repo,
        &[
            "--format",
            "json",
            "--agent",
            "claude-rev",
            "--harness",
            "claude-code",
            "claim",
            "src/auth/jwt.rs",
            "--force",
            "--reason",
            "Emergency hotfix",
            "--intent",
            "Emergency hotfix",
        ],
    );
    assert_eq!(code, 0, "out={out}");
    let claim_res: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(claim_res["stolen_ids"].as_array().unwrap().len(), 1);

    let (code, out, _) = run_parley(
        &wt_auth,
        &[
            "--format", "json", "--agent", "codex-wt", "brief", "--mode", "delta",
        ],
    );
    assert_eq!(code, 0);
    let delta: Value = serde_json::from_str(&out).unwrap();
    let msgs = delta["unread_messages"].as_array().unwrap();
    assert!(
        msgs.iter()
            .any(|m| m["kind"] == "warning" && m["body"].as_str().unwrap().contains("force-taken")),
        "expected force-taken warning message, got: {delta}"
    );

    // 5. Claude creates handoff -> Codex accepts -> Claude leaves.
    let (code, out, _) = run_parley(
        &main_repo,
        &[
            "--format",
            "json",
            "--agent",
            "claude-rev",
            "handoff",
            "create",
            "--to",
            "@codex-wt",
            "--task",
            "T-014",
            "--summary",
            "Hotfix applied",
            "--remaining",
            "Run integration tests",
        ],
    );
    assert_eq!(code, 0);
    let handoff: Value = serde_json::from_str(&out).unwrap();
    let hid = handoff["id"].as_str().unwrap();

    let (code, out, _) = run_parley(
        &wt_auth,
        &[
            "--format", "json", "--agent", "codex-wt", "handoff", "accept", hid,
        ],
    );
    assert_eq!(code, 0);
    let accepted: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(accepted["status"], "accepted");
    assert_eq!(accepted["accepted_by"], "codex-wt");

    let (code, _, _) = run_parley(&main_repo, &["--agent", "claude-rev", "leave"]);
    assert_eq!(code, 0);
}

#[test]
fn test_virtual_resources_lanes_and_protected_paths() {
    let (_tmp, main_repo, _wt_auth) = setup_repo_with_worktree();
    std::fs::create_dir_all(main_repo.join(".parley")).unwrap();
    std::fs::write(
        main_repo.join(".parley/config.toml"),
        r#"
schema_version = 2

[lanes]
quest-data = ["src/rpg/data/**"]

[protected]
globs = ["src/render/voxel.gdshader", "project.godot"]
note = "Orchestrator hotspot; coordinate before editing"
"#,
    )
    .unwrap();

    // Agent A claims virtual resource:full-gate.
    let (code, _, stderr) = run_parley(
        &main_repo,
        &[
            "--agent",
            "claude-gate",
            "claim",
            "resource:full-gate",
            "--intent",
            "Running serial gate",
        ],
    );
    assert_eq!(code, 0, "stderr={stderr}");

    // Agent B strict check on resource:full-gate fails with exit 3.
    let (code, _, _) = run_parley(
        &main_repo,
        &[
            "--agent",
            "codex-gate",
            "claim",
            "resource:full-gate",
            "--check-only",
            "--strict",
        ],
    );
    assert_eq!(code, 3);

    // Agent A claims lane:quest-data -> expands to src/rpg/data/**.
    let (code, _, _) = run_parley(
        &main_repo,
        &["--agent", "claude-quest", "claim", "lane:quest-data"],
    );
    assert_eq!(code, 0);

    // Agent B strict check on a file inside the lane fails with exit 3.
    let (code, _, _) = run_parley(
        &main_repo,
        &[
            "--agent",
            "codex-quest",
            "claim",
            "src/rpg/data/quests.gd",
            "--check-only",
            "--strict",
        ],
    );
    assert_eq!(code, 3);

    // Claiming a protected file emits protected_warnings.
    let (code, out, _) = run_parley(
        &main_repo,
        &[
            "--format",
            "json",
            "--agent",
            "agy-shader",
            "claim",
            "src/render/voxel.gdshader",
        ],
    );
    assert_eq!(code, 0);
    let res: Value = serde_json::from_str(&out).unwrap();
    let pw = res["protected_warnings"].as_array().unwrap();
    assert!(!pw.is_empty(), "expected protected warning: {res}");
}

#[test]
fn test_global_setup_doctor_and_uninstall() {
    let tmp = TempDir::new().unwrap();
    let fake_home = tmp.path().join("home");
    std::fs::create_dir_all(fake_home.join(".codex")).unwrap();
    std::fs::create_dir_all(fake_home.join(".gemini/config")).unwrap();
    std::fs::create_dir_all(fake_home.join(".cursor")).unwrap();

    // Pre-populate Codex config with comments + existing server, and Claude/Gemini with other servers.
    let codex_cfg = "# User Codex preferences\nmodel = \"gpt-5-codex\"\n\n[mcp_servers.existing]\ncommand = \"echo\"\n";
    std::fs::write(fake_home.join(".codex/config.toml"), codex_cfg).unwrap();
    std::fs::write(
        fake_home.join(".claude.json"),
        r#"{"numStartups": 12, "mcpServers": {"other": {"command": "echo"}}}"#,
    )
    .unwrap();
    std::fs::write(
        fake_home.join(".gemini/config/mcp_config.json"),
        r#"{"mcpServers": {"other": {"command": "echo"}}}"#,
    )
    .unwrap();

    let home_str = fake_home.to_string_lossy().into_owned();

    // Run global setup across all 4 harnesses.
    let (code, _, stderr) = run_parley(
        tmp.path(),
        &[
            "setup",
            "--claude",
            "--codex",
            "--antigravity",
            "--cursor",
            "--home",
            &home_str,
            "--no-install-bin",
            "--bin-path",
            "/usr/local/bin/parley",
        ],
    );
    assert_eq!(code, 0, "stderr={stderr}");

    // Verify lossless Codex TOML edit preserved comment & existing server.
    let codex_after = std::fs::read_to_string(fake_home.join(".codex/config.toml")).unwrap();
    assert!(codex_after.contains("# User Codex preferences"));
    assert!(codex_after.contains("[mcp_servers.existing]"));
    assert!(codex_after.contains("[mcp_servers.parley]"));
    assert!(codex_after.contains("/usr/local/bin/parley"));

    // Verify Claude & Gemini JSON preserved existing keys.
    let claude_val: Value =
        serde_json::from_str(&std::fs::read_to_string(fake_home.join(".claude.json")).unwrap())
            .unwrap();
    assert_eq!(claude_val["numStartups"], 12);
    assert!(claude_val["mcpServers"]["other"].is_object());
    assert_eq!(
        claude_val["mcpServers"]["parley"]["command"],
        "/usr/local/bin/parley"
    );

    // Verify global skills installed.
    assert!(fake_home
        .join(".gemini/config/skills/parley/SKILL.md")
        .is_file());
    assert!(fake_home.join(".agents/skills/parley/SKILL.md").is_file());
    assert!(fake_home.join(".claude/skills/parley/SKILL.md").is_file());

    // Verify `parley doctor --global` reports all 4 harnesses configured.
    let (code, out, _) = run_parley(
        tmp.path(),
        &[
            "--format", "json", "doctor", "--global", "--home", &home_str,
        ],
    );
    assert_eq!(code, 0);
    let doc: Value = serde_json::from_str(&out).unwrap();
    let harnesses = doc["harnesses"].as_array().unwrap();
    assert!(harnesses.iter().all(|h| h["mcp_configured"] == true));

    // Uninstall cleanly removes parley while keeping user config intact.
    let (code, _, _) = run_parley(
        tmp.path(),
        &[
            "setup",
            "--claude",
            "--codex",
            "--antigravity",
            "--cursor",
            "--uninstall",
            "--home",
            &home_str,
            "--no-install-bin",
        ],
    );
    assert_eq!(code, 0);

    let codex_uninstalled = std::fs::read_to_string(fake_home.join(".codex/config.toml")).unwrap();
    assert!(codex_uninstalled.contains("# User Codex preferences"));
    assert!(codex_uninstalled.contains("[mcp_servers.existing]"));
    assert!(!codex_uninstalled.contains("parley"));
    assert!(!fake_home.join(".claude/skills/parley/SKILL.md").exists());
}

#[test]
fn test_glob_segment_prefix_no_false_positive() {
    let tmp = TempDir::new().unwrap();
    let repo = tmp.path().join("repo");
    std::fs::create_dir_all(repo.join("tests")).unwrap();
    git(&repo, &["init", "-b", "main"]);
    git(&repo, &["config", "user.email", "test@example.com"]);
    git(&repo, &["config", "user.name", "Test User"]);
    std::fs::write(repo.join("tests/maps.test.js"), "").unwrap();
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "-m", "init"]);

    let (code, out, stderr) = run_parley(
        &repo,
        &[
            "--format",
            "json",
            "--agent",
            "agent-a",
            "--harness",
            "codex",
            "claim",
            "tests/maps*.test.js",
        ],
    );
    assert_eq!(code, 0, "stderr={stderr}");
    let v: Value = serde_json::from_str(&out).unwrap();
    assert!(v["conflicts"].as_array().unwrap().is_empty());

    // Sibling prefix within the same directory must NOT false-positive.
    let (code, out, stderr) = run_parley(
        &repo,
        &[
            "--format",
            "json",
            "--agent",
            "agent-b",
            "--harness",
            "claude",
            "claim",
            "tests/engine*.test.js",
            "--strict",
        ],
    );
    assert_eq!(code, 0, "unexpected conflict stderr={stderr}");
    let v: Value = serde_json::from_str(&out).unwrap();
    assert!(v["conflicts"].as_array().unwrap().is_empty());

    // Overlapping prefix MUST still trigger conflict.
    let (code, out, stderr) = run_parley(
        &repo,
        &[
            "--format",
            "json",
            "--agent",
            "agent-c",
            "--harness",
            "gemini",
            "claim",
            "tests/maps_edge*.test.js",
            "--strict",
        ],
    );
    assert_eq!(
        code, 3,
        "expected strict conflict, got out={out} stderr={stderr}"
    );
    let v: Value = serde_json::from_str(&out).unwrap();
    assert!(!v["conflicts"].as_array().unwrap().is_empty());
}

#[test]
fn test_claim_lane_owner_warning_and_inbox_hint() {
    let tmp = TempDir::new().unwrap();
    let repo = tmp.path().join("repo");
    std::fs::create_dir_all(repo.join(".parley")).unwrap();
    std::fs::create_dir_all(repo.join("src/render")).unwrap();
    git(&repo, &["init", "-b", "main"]);
    git(&repo, &["config", "user.email", "test@example.com"]);
    git(&repo, &["config", "user.name", "Test User"]);
    std::fs::write(
        repo.join(".parley/config.toml"),
        "[lanes]\nrender = [\"src/render/**\"]\n",
    )
    .unwrap();
    std::fs::write(repo.join("src/render/view.js"), "").unwrap();
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "-m", "init"]);

    assert_eq!(
        run_parley(
            &repo,
            &[
                "--agent",
                "render-lead",
                "task",
                "add",
                "--id",
                "T-RENDER",
                "--title",
                "Own render lane",
                "--owner",
                "render-lead",
                "--scope",
                "lane:render"
            ]
        )
        .0,
        0
    );

    // Direct message to mcp-agent creates unread inbox item.
    assert_eq!(
        run_parley(
            &repo,
            &[
                "--agent",
                "render-lead",
                "msg",
                "--allow-unknown-recipient",
                "--to",
                "@mcp-agent",
                "Please check before touching render!"
            ]
        )
        .0,
        0
    );

    // Claiming src/render/view.js warns that open task T-RENDER is owned by render-lead.
    let (code, claim_json, stderr) = run_parley(
        &repo,
        &[
            "--format",
            "json",
            "--agent",
            "other-dev",
            "claim",
            "src/render/view.js",
        ],
    );
    assert_eq!(code, 0, "stderr={stderr}");
    let claim_val: Value = serde_json::from_str(&claim_json).unwrap();
    let lw = claim_val["lane_warnings"].as_array().unwrap();
    assert!(!lw.is_empty());
    assert!(lw[0].as_str().unwrap().contains("T-RENDER"));

    // MCP mutating call as mcp-agent surfaces `inbox_hint` for the unread @mcp-agent message.
    let mut child = parley_command()
        .current_dir(&repo)
        .env_remove("PARLEY_AGENT_ID")
        .env_remove("PARLEY_DIR")
        .args([
            "--format",
            "json",
            "mcp",
            "--agent",
            "mcp-agent",
            "--harness",
            "codex",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let mut reader = BufReader::new(child.stdout.take().unwrap());

    writeln!(
        stdin,
        "{}",
        json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {}})
    )
    .unwrap();
    stdin.flush().unwrap();
    let mut line = String::new();
    reader.read_line(&mut line).unwrap();

    writeln!(
        stdin,
        "{}",
        json!({"jsonrpc":"2.0","method":"notifications/initialized"})
    )
    .unwrap();
    stdin.flush().unwrap();

    writeln!(
        stdin,
        "{}",
        json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "tools/call",
            "params": {
                "name": "parley_claim",
                "arguments": { "action": "acquire", "globs": ["src/other/**"] }
            }
        })
    )
    .unwrap();
    stdin.flush().unwrap();
    line.clear();
    reader.read_line(&mut line).unwrap();
    let mcp_claim: Value = serde_json::from_str(line.trim()).unwrap();
    let mcp_claim_json = mcp_json(&mcp_claim);
    let hint = mcp_claim_json["inbox_hint"].as_str().unwrap();
    assert!(hint.contains("unread @you"));

    drop(stdin);
    let _ = child.wait();
}

#[test]
fn test_wait_on_claim_release_and_handoff() {
    let tmp = TempDir::new().unwrap();
    let repo = tmp.path().join("repo");
    std::fs::create_dir_all(repo.join("src/render")).unwrap();
    git(&repo, &["init", "-b", "main"]);
    git(&repo, &["config", "user.email", "test@example.com"]);
    git(&repo, &["config", "user.name", "Test User"]);
    std::fs::write(repo.join("src/render/ui.js"), "").unwrap();
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "-m", "init"]);

    assert_eq!(
        run_parley(&repo, &["--agent", "holder", "claim", "src/render/**"]).0,
        0
    );

    let repo_clone = repo.clone();
    let releaser = std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(250));
        assert_eq!(
            run_parley(
                &repo_clone,
                &["--agent", "holder", "release", "src/render/**"]
            )
            .0,
            0
        );
    });

    let (code, wait_out, stderr) = run_parley(
        &repo,
        &[
            "--format",
            "json",
            "--agent",
            "waiter",
            "wait",
            "--watch-glob",
            "src/render/**",
            "--timeout",
            "5",
        ],
    );
    releaser.join().unwrap();
    assert_eq!(code, 0, "stderr={stderr}");
    let wait_val: Value = serde_json::from_str(&wait_out).unwrap();
    assert_eq!(wait_val["woke_up"], true);
    assert!(wait_val["released_claims"]
        .as_array()
        .unwrap()
        .iter()
        .any(|g| g == "src/render/**"));

    let repo_clone2 = repo.clone();
    let handoffer = std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(250));
        assert_eq!(
            run_parley(
                &repo_clone2,
                &[
                    "--agent",
                    "holder",
                    "handoff",
                    "create",
                    "--allow-unknown-recipient",
                    "--to",
                    "waiter",
                    "--summary",
                    "Render tree is clear"
                ]
            )
            .0,
            0
        );
    });

    let (code, wait_out2, stderr) = run_parley(
        &repo,
        &[
            "--format",
            "json",
            "--agent",
            "waiter",
            "wait",
            "--on-handoff",
            "--timeout",
            "5",
        ],
    );
    handoffer.join().unwrap();
    assert_eq!(code, 0, "stderr={stderr}");
    let wait_val2: Value = serde_json::from_str(&wait_out2).unwrap();
    assert_eq!(wait_val2["woke_up"], true);
    assert_eq!(wait_val2["handoffs"][0]["summary"], "Render tree is clear");
}

#[test]
fn test_with_lock_releases_on_success_and_failure() {
    let tmp = TempDir::new().unwrap();
    let repo = tmp.path().join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    git(&repo, &["init", "-b", "main"]);
    git(&repo, &["config", "user.email", "test@example.com"]);
    git(&repo, &["config", "user.name", "Test User"]);
    std::fs::write(repo.join("README.md"), "# Lock\n").unwrap();
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "-m", "init"]);

    let (code, _, stderr) = run_parley(
        &repo,
        &[
            "--agent",
            "lock-runner",
            "with-lock",
            "resource:node-test",
            "--",
            "sh",
            "-c",
            "exit 0",
        ],
    );
    assert_eq!(code, 0, "stderr={stderr}");

    // Even when the wrapped command fails with exit 7, the lock MUST be released.
    let (code, _, _) = run_parley(
        &repo,
        &[
            "--agent",
            "lock-runner",
            "with-lock",
            "resource:node-test",
            "--",
            "sh",
            "-c",
            "exit 7",
        ],
    );
    assert_eq!(code, 7);

    let (code, status_out, _) = run_parley(&repo, &["--format", "json", "status"]);
    assert_eq!(code, 0);
    let st: Value = serde_json::from_str(&status_out).unwrap();
    let active_locks: Vec<&Value> = st["claims"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|c| c["status"] == "active" || c["status"] == "stale")
        .collect();
    assert!(active_locks.is_empty(), "lock leaked: {active_locks:?}");
}

#[test]
fn test_claim_ttl_preserved_renewed_by_writes_and_outlives_short_session() {
    let tmp = TempDir::new().unwrap();
    let repo = init_plain_repo(&tmp);
    let mut cfg = Config::default();
    cfg.leases.session_ttl_seconds = 1;
    cfg.leases.claim_ttl_seconds = 1;
    cfg.leases.stale_grace_seconds = 1;
    std::fs::create_dir_all(repo.join(".parley")).unwrap();
    std::fs::write(
        repo.join(".parley/config.toml"),
        toml::to_string_pretty(&cfg).unwrap(),
    )
    .unwrap();

    // Long claim with --ttl 7200 must keep ~2h expiry across `brief` and `msg`,
    // and survive past a 1s session expiry!
    let (code, claim_out, err) = run_parley(
        &repo,
        &[
            "--format",
            "json",
            "--agent",
            "long-holder",
            "--harness",
            "codex",
            "claim",
            "src/**",
            "--ttl",
            "7200",
        ],
    );
    assert_eq!(code, 0, "stderr={err}");
    let claim_val: Value = serde_json::from_str(&claim_out).unwrap();
    let initial_exp = chrono::DateTime::parse_from_rfc3339(
        claim_val["claim"]["lease_expires_at"].as_str().unwrap(),
    )
    .unwrap();
    assert_eq!(claim_val["claim"]["ttl_seconds"], 7200);

    // Running `brief --mode delta` must NOT shorten the 7200s claim to claim_ttl_seconds (1s).
    assert_eq!(
        run_parley(
            &repo,
            &[
                "--agent",
                "long-holder",
                "--harness",
                "codex",
                "brief",
                "--mode",
                "delta"
            ]
        )
        .0,
        0
    );
    let (_, st1, _) = run_parley(&repo, &["--format", "json", "status"]);
    let st1_val: Value = serde_json::from_str(&st1).unwrap();
    let c1 = st1_val["claims"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["agent_id"] == "long-holder")
        .unwrap();
    let exp_after_brief =
        chrono::DateTime::parse_from_rfc3339(c1["lease_expires_at"].as_str().unwrap()).unwrap();
    assert!(
        exp_after_brief >= initial_exp,
        "brief shortened claim lease: initial={initial_exp}, after={exp_after_brief}"
    );

    // Wait >1s so the session lease + grace expire, then confirm the 7200s claim is still active.
    std::thread::sleep(std::time::Duration::from_millis(2200));
    let (_, st2, _) = run_parley(&repo, &["--format", "json", "status"]);
    let st2_val: Value = serde_json::from_str(&st2).unwrap();
    let sess = st2_val["sessions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["agent_id"] == "long-holder")
        .unwrap();
    let c2 = st2_val["claims"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["agent_id"] == "long-holder")
        .unwrap();
    assert_eq!(sess["status"], "expired");
    assert_eq!(
        c2["status"], "active",
        "7200s claim should outlive session: {c2}"
    );

    // Another agent with a 3s claim keeps its claim alive by sending `msg` across 1.2s intervals
    // (total >3.6s > 3s TTL, avoiding whole-second RFC3339 truncation races on busy CI runners).
    assert_eq!(
        run_parley(
            &repo,
            &[
                "--agent",
                "writer-a",
                "--harness",
                "claude",
                "claim",
                "docs/**",
                "--ttl",
                "3"
            ]
        )
        .0,
        0
    );
    for _ in 0..3 {
        std::thread::sleep(std::time::Duration::from_millis(1200));
        assert_eq!(
            run_parley(
                &repo,
                &[
                    "--agent",
                    "writer-a",
                    "--harness",
                    "claude",
                    "msg",
                    "heartbeat"
                ]
            )
            .0,
            0
        );
    }
    let (_, st3, _) = run_parley(&repo, &["--format", "json", "status"]);
    let st3_val: Value = serde_json::from_str(&st3).unwrap();
    let cw = st3_val["claims"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["agent_id"] == "writer-a")
        .unwrap();
    assert_eq!(cw["status"], "active", "msg should keep claim alive: {cw}");
}

#[test]
fn test_claim_renews_session_quietly_without_renewal_event_spam() {
    let tmp = TempDir::new().unwrap();
    let repo = tmp.path().join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    git(&repo, &["init", "-b", "main"]);
    git(&repo, &["config", "user.email", "test@example.com"]);
    git(&repo, &["config", "user.name", "Test User"]);
    std::fs::write(repo.join("README.md"), "# Quiet Claims\n").unwrap();
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "-m", "init"]);

    assert_eq!(run_parley(&repo, &["init"]).0, 0);
    assert_eq!(run_parley(&repo, &["--agent", "coder-1", "join"]).0, 0);

    for f in ["src/a.rs", "src/b.rs", "src/c.rs"] {
        assert_eq!(run_parley(&repo, &["--agent", "coder-1", "claim", f]).0, 0);
    }

    let (code, watch_json, err) = run_parley(&repo, &["--format", "json", "watch", "--once"]);
    assert_eq!(code, 0, "stderr={err}");
    let val: Value = serde_json::from_str(&watch_json).unwrap();
    let events = val["recent_events"].as_array().unwrap();
    let claim_events = events
        .iter()
        .filter(|e| e["type"] == "claim.acquired")
        .count();
    let renewal_events = events
        .iter()
        .filter(|e| e["type"] == "session.renewed")
        .count();
    assert_eq!(claim_events, 3, "events={events:?}");
    assert_eq!(
        renewal_events, 0,
        "claim should renew session quietly without emitting session.renewed: {events:?}"
    );
}

#[test]
fn test_away_pause_leave_keep_claims_held_by_and_msg_warnings() {
    let dir = TempDir::new().unwrap();
    let repo = init_plain_repo(&dir);

    let parley_dir = repo.join(".parley");
    std::fs::create_dir_all(&parley_dir).unwrap();
    std::fs::write(
        parley_dir.join("config.toml"),
        "[leases]\nsession_ttl_seconds = 1\nclaim_ttl_seconds = 1\nstale_grace_seconds = 1\n",
    )
    .unwrap();

    // 1. Acquire one normal claim and one `--held-by` claim, then leave normally.
    let (c, _, err) = run_parley(&repo, &["--agent", "coord", "--harness", "codex", "join"]);
    assert_eq!(c, 0, "coord join failed: {err}");
    let (c, _, err) = run_parley(&repo, &["--agent", "coord", "claim", "src/local.rs"]);
    assert_eq!(c, 0, "local claim failed: {err}");
    let (c, held_s, err) = run_parley(
        &repo,
        &[
            "--format",
            "json",
            "--agent",
            "coord",
            "claim",
            "src/remote.rs",
            "--held-by",
            "cloud-writer-1",
        ],
    );
    assert_eq!(c, 0, "held-by claim failed: {err}");
    let held_json: Value = serde_json::from_str(&held_s).unwrap();
    assert_eq!(held_json["claim"]["held_by"], "cloud-writer-1");

    let (c, leave_s, err) = run_parley(&repo, &["--format", "json", "--agent", "coord", "leave"]);
    assert_eq!(c, 0, "normal leave failed: {err}");
    let leave_json: Value = serde_json::from_str(&leave_s).unwrap();
    // Only the non-held-by claim is released; remote claim stays active.
    assert_eq!(leave_json["released_claims"], 1);

    // 2. Rejoin, take a normal claim, and leave with `--keep-claims`.
    let (c, _, err) = run_parley(&repo, &["--agent", "coord", "--harness", "codex", "join"]);
    assert_eq!(c, 0, "rejoin failed: {err}");
    let (c, _, err) = run_parley(&repo, &["--agent", "coord", "claim", "src/turn.rs"]);
    assert_eq!(c, 0, "turn claim failed: {err}");
    let (c, keep_s, err) = run_parley(
        &repo,
        &[
            "--format",
            "json",
            "--agent",
            "coord",
            "leave",
            "--keep-claims",
        ],
    );
    assert_eq!(c, 0, "leave --keep-claims failed: {err}");
    let keep_json: Value = serde_json::from_str(&keep_s).unwrap();
    assert_eq!(keep_json["released_claims"], 0);
    assert_eq!(keep_json["keep_claims"], true);

    // 3. `parley pause` marks session `away`, keeps session + claims alive across TTL, and warns `msg` senders.
    let (c, pause_md, err) = run_parley(
        &repo,
        &[
            "--agent",
            "coord",
            "--harness",
            "codex",
            "pause",
            "--reason",
            "waiting on human review",
        ],
    );
    assert_eq!(c, 0, "pause failed: {err}");
    assert!(pause_md.contains("marked away (waiting on human review)"));

    std::thread::sleep(std::time::Duration::from_millis(2300));

    let (c, status_s, err) = run_parley(&repo, &["--format", "json", "status"]);
    assert_eq!(c, 0, "status failed: {err}");
    let status: Value = serde_json::from_str(&status_s).unwrap();
    let coord_sess = status["sessions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["agent_id"] == "coord")
        .unwrap();
    assert_eq!(coord_sess["status"], "away");
    let turn_claim = status["claims"]
        .as_array()
        .unwrap()
        .iter()
        .find(|cl| cl["globs"][0] == "src/turn.rs")
        .unwrap();
    assert_eq!(turn_claim["status"], "active");

    let (c, msg_s, err) = run_parley(
        &repo,
        &[
            "--format",
            "json",
            "--agent",
            "peer",
            "msg",
            "--to",
            "@coord",
            "checking status while you are away",
        ],
    );
    assert_eq!(c, 0, "msg to away peer failed: {err}");
    let msg_json: Value = serde_json::from_str(&msg_s).unwrap();
    let warnings = msg_json["warnings"].as_array().unwrap();
    assert!(
        warnings
            .iter()
            .any(|w| w.as_str().unwrap_or("").contains("currently `away`")
                && w.as_str().unwrap_or("").contains("waiting on human review")),
        "expected away warning, got: {warnings:?}"
    );
}

#[test]
fn test_partial_force_steal_reason_and_release_request_flow() {
    let dir = tempfile::tempdir().unwrap();
    let repo = init_plain_repo(&dir);
    let repo = repo.as_path();

    let (c, _, err) = run_parley(repo, &["init", "--agent", "owner", "--harness", "codex"]);
    assert_eq!(c, 0, "init failed: {err}");

    // 1. Owner claims `work/trial/**`.
    let (c, out, err) = run_parley(
        repo,
        &[
            "--format",
            "json",
            "--agent",
            "owner",
            "claim",
            "work/trial/**",
            "--intent",
            "Trial suite",
        ],
    );
    assert_eq!(c, 0, "owner claim failed: {err}");
    let owner_claim: Value = serde_json::from_str(&out).unwrap();
    let owner_claim_id = owner_claim["claim"]["id"].as_str().unwrap().to_string();

    // 2. Peer force-steals `work/trial/a.py` with `--reason`: owner's claim stays active with exclusion!
    let (c, _, err) = run_parley(
        repo,
        &["--agent", "peer-b", "claim", "work/trial/a.py", "--force"],
    );
    assert_ne!(
        c, 0,
        "expected --force against active claim without --reason to fail"
    );
    assert!(err.contains("--reason"), "err={err}");

    let (c, steal_out, err) = run_parley(
        repo,
        &[
            "--format",
            "json",
            "--agent",
            "peer-b",
            "claim",
            "work/trial/a.py",
            "--force",
            "--reason",
            "Need a.py for urgent fix",
        ],
    );
    assert_eq!(c, 0, "partial force-steal failed: {err}");
    let steal_val: Value = serde_json::from_str(&steal_out).unwrap();
    assert_eq!(steal_val["partially_stolen_ids"][0], owner_claim_id);

    // Owner's status shows claim still active over `work/trial/**` with exclusion `work/trial/a.py`,
    // and `work/trial/b.py` still conflicts strictly while `work/trial/a.py` (after B releases) does not.
    let (c, st_out, _) = run_parley(repo, &["--format", "json", "status"]);
    assert_eq!(c, 0);
    let st: Value = serde_json::from_str(&st_out).unwrap();
    let owner_claims: Vec<&Value> = st["claims"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|cl| cl["id"] == owner_claim_id)
        .collect();
    assert_eq!(owner_claims[0]["status"], "active");
    assert_eq!(owner_claims[0]["exclusions"][0], "work/trial/a.py");

    let (c, _, _) = run_parley(
        repo,
        &[
            "--agent",
            "peer-c",
            "claim",
            "work/trial/b.py",
            "--strict",
            "--check",
        ],
    );
    assert_eq!(
        c, 3,
        "work/trial/b.py should still be blocked by owner claim"
    );

    let (c, _, err) = run_parley(repo, &["--agent", "peer-b", "release", "work/trial/a.py"]);
    assert_eq!(c, 0, "release failed: {err}");
    let (c, _, err) = run_parley(
        repo,
        &[
            "--agent",
            "peer-c",
            "claim",
            "work/trial/a.py",
            "--strict",
            "--check",
        ],
    );
    assert_eq!(
        c, 0,
        "excluded work/trial/a.py should no longer conflict: {err}"
    );

    // 3. Polite release request: peer-c asks for `work/trial/c.py`; owner sees it in brief and accepts.
    let (c, req_out, err) = run_parley(
        repo,
        &[
            "--format",
            "json",
            "--agent",
            "peer-c",
            "claim",
            "--request-release",
            &owner_claim_id,
            "--reason",
            "Adding unit test for c.py",
            "--timeout",
            "1",
            "work/trial/c.py",
        ],
    );
    assert_eq!(c, 0, "request-release failed: {err}");
    let req_val: Value = serde_json::from_str(&req_out).unwrap();
    let req_id = req_val["id"].as_str().unwrap().to_string();

    let (c, owner_brief_s, _) =
        run_parley(repo, &["--format", "json", "--agent", "owner", "brief"]);
    assert_eq!(c, 0);
    let owner_brief: Value = serde_json::from_str(&owner_brief_s).unwrap();
    assert_eq!(owner_brief["release_requests"][0]["id"], req_id);

    let (c, acc_out, err) = run_parley(
        repo,
        &[
            "--format",
            "json",
            "--agent",
            "owner",
            "claim",
            "--accept-release",
            &req_id,
        ],
    );
    assert_eq!(c, 0, "accept-release failed: {err}");
    let acc_val: Value = serde_json::from_str(&acc_out).unwrap();
    assert_eq!(acc_val["request"]["status"], "accepted");
    let excls = acc_val["claim"]["exclusions"].as_array().unwrap();
    assert!(excls.iter().any(|e| e == "work/trial/c.py"));

    // 4. Timeout safety: active owner NEVER auto-promoted; expired/idle owner IS auto-promoted.
    let (c, req2_out, err) = run_parley(
        repo,
        &[
            "--format",
            "json",
            "--agent",
            "peer-c",
            "claim",
            "--request-release",
            &owner_claim_id,
            "--reason",
            "Taking d.py if idle",
            "--timeout",
            "1",
            "work/trial/d.py",
        ],
    );
    assert_eq!(c, 0, "second request-release failed: {err}");
    let _req2: Value = serde_json::from_str(&req2_out).unwrap();

    // Sleep past 1s request timeout, then keep owner active -> must NOT promote.
    std::thread::sleep(std::time::Duration::from_millis(2100));
    let (c, _, _) = run_parley(repo, &["--agent", "owner", "join", "--ttl", "300"]);
    assert_eq!(c, 0);
    let (chk_d_while_active, _, _) = run_parley(
        repo,
        &[
            "--agent",
            "peer-c",
            "claim",
            "work/trial/d.py",
            "--strict",
            "--check",
        ],
    );
    assert_eq!(
        chk_d_while_active, 3,
        "timed-out request must NOT auto-promote while owner session is active"
    );

    // Once owner leaves (or expires) and a fresh request times out, sweep promotes it.
    let (c, _, _) = run_parley(repo, &["--agent", "owner", "leave", "--keep-claims"]);
    assert_eq!(c, 0);
    let (chk_d_after_leave, _, err) = run_parley(
        repo,
        &[
            "--agent",
            "peer-c",
            "claim",
            "work/trial/d.py",
            "--strict",
            "--check",
        ],
    );
    assert_eq!(
        chk_d_after_leave, 0,
        "expected timed-out release request to auto-promote after owner left: {err}"
    );
}

#[test]
fn test_counted_resource_claims_capacity_queue_and_slot_notification() {
    let dir = tempfile::tempdir().unwrap();
    let repo = init_plain_repo(&dir);
    let repo = repo.as_path();

    let (c, _, err) = run_parley(repo, &["init", "--agent", "w1", "--harness", "codex"]);
    assert_eq!(c, 0, "init failed: {err}");

    // `--capacity` rejected on non-resource paths.
    let (c, _, err) = run_parley(
        repo,
        &["--agent", "w1", "claim", "src/lib.rs", "--capacity", "2"],
    );
    assert_ne!(c, 0, "expected --capacity on file path to fail");
    assert!(err.contains("resource:<slug>"), "err={err}");

    // Two agents acquire shared seats on `resource:gpu-worker --capacity 2`.
    let (c, w1_s, err) = run_parley(
        repo,
        &[
            "--format",
            "json",
            "--agent",
            "w1",
            "claim",
            "resource:gpu-worker",
            "--capacity",
            "2",
            "--intent",
            "eval run 1",
        ],
    );
    assert_eq!(c, 0, "w1 claim failed: {err}");
    let w1_v: Value = serde_json::from_str(&w1_s).unwrap();
    assert_eq!(w1_v["claim"]["mode"], "shared");
    assert_eq!(w1_v["claim"]["capacity"], 2);

    let (c, w2_s, err) = run_parley(
        repo,
        &[
            "--format",
            "json",
            "--agent",
            "w2",
            "claim",
            "resource:gpu-worker",
            "--capacity",
            "2",
            "--intent",
            "eval run 2",
        ],
    );
    assert_eq!(c, 0, "w2 claim failed: {err}");
    let w2_v: Value = serde_json::from_str(&w2_s).unwrap();
    assert_eq!(w2_v["claim"]["capacity"], 2);

    // 3rd and 4th callers enter FIFO queue cleanly without ghost claims.
    let (c, w3_s, err) = run_parley(
        repo,
        &[
            "--format",
            "json",
            "--agent",
            "w3",
            "claim",
            "resource:gpu-worker",
            "--capacity",
            "2",
        ],
    );
    assert_eq!(c, 5, "w3 is queued, not refused: {err}");
    let w3_v: Value = serde_json::from_str(&w3_s).unwrap();
    assert!(w3_v["claim"].is_null());
    assert_eq!(w3_v["queue_position"], 1);
    assert_eq!(w3_v["queued"]["status"], "waiting");

    let (c, w4_s, err) = run_parley(
        repo,
        &[
            "--format",
            "json",
            "--agent",
            "w4",
            "claim",
            "resource:gpu-worker",
            "--capacity",
            "2",
        ],
    );
    assert_eq!(c, 5, "w4 is queued, not refused: {err}");
    let w4_v: Value = serde_json::from_str(&w4_s).unwrap();
    assert_eq!(w4_v["queue_position"], 2);

    let (c, watch_md, _) = run_parley(repo, &["watch", "--once"]);
    assert_eq!(c, 0);
    assert!(watch_md.contains("cap=2"), "watch_md={watch_md}");
    assert!(
        watch_md.contains("Resource Queues") && watch_md.contains("w3"),
        "watch_md={watch_md}"
    );

    // Capture seq, start wait --watch-glob for w3, then have w1 release seat.
    let (c, brief3_s, _) = run_parley(repo, &["--format", "json", "--agent", "w3", "brief"]);
    assert_eq!(c, 0);
    let brief3: Value = serde_json::from_str(&brief3_s).unwrap();
    let seq_before = brief3["next_cursor"].as_i64().unwrap();
    assert_eq!(brief3["conflicts"].as_array().unwrap().len(), 0);
    assert_eq!(brief3["resource_queues"].as_array().unwrap().len(), 2);

    let repo_owned = repo.to_path_buf();
    let seq_str = seq_before.to_string();
    let waiter = std::thread::spawn(move || {
        run_parley(
            &repo_owned,
            &[
                "--format",
                "json",
                "--agent",
                "w3",
                "wait",
                "--watch-glob",
                "resource:gpu-worker",
                "--since-seq",
                &seq_str,
                "--timeout",
                "10",
            ],
        )
    });

    std::thread::sleep(std::time::Duration::from_millis(250));
    let (c, _, err) = run_parley(repo, &["--agent", "w1", "release", "resource:gpu-worker"]);
    assert_eq!(c, 0, "w1 release failed: {err}");

    let (wc, w_out, w_err) = waiter.join().unwrap();
    assert_eq!(wc, 0, "waiter failed: {w_err}");
    let w_json: Value = serde_json::from_str(&w_out).unwrap();
    assert_eq!(w_json["woke_up"], true, "w_json={w_json}");
    assert!(
        w_json["released_claims"]
            .as_array()
            .unwrap()
            .iter()
            .any(|g| g == "resource:gpu-worker"),
        "w_json={w_json}"
    );

    // Waiter received both the release event and the slot-available notification.
    assert!(
        w_json["messages"]
            .as_array()
            .unwrap()
            .iter()
            .any(|m| m["body"].as_str().unwrap().contains("Slot available")),
        "expected waiter messages to include Slot available: {w_json}"
    );

    let (c, w3_acq_s, err) = run_parley(
        repo,
        &[
            "--format",
            "json",
            "--agent",
            "w3",
            "claim",
            "resource:gpu-worker",
            "--capacity",
            "2",
        ],
    );
    assert_eq!(c, 0, "w3 acquire after slot freed failed: {err}");
    let w3_acq: Value = serde_json::from_str(&w3_acq_s).unwrap();
    assert_eq!(w3_acq["claim"]["capacity"], 2);

    // Sync w4's brief cursor, then have w2 leave -> w4 becomes #1 in queue and gets notified in delta brief.
    let (c, _, _) = run_parley(repo, &["--agent", "w4", "brief"]);
    assert_eq!(c, 0);
    let (c, _, err) = run_parley(repo, &["--agent", "w2", "leave"]);
    assert_eq!(c, 0, "w2 leave failed: {err}");

    let (c, delta4_s, _) = run_parley(
        repo,
        &[
            "--format", "json", "--agent", "w4", "brief", "--mode", "delta",
        ],
    );
    assert_eq!(c, 0);
    let delta4: Value = serde_json::from_str(&delta4_s).unwrap();
    assert!(
        delta4["unread_messages"]
            .as_array()
            .unwrap()
            .iter()
            .any(|m| m["body"].as_str().unwrap().contains("Slot available")),
        "expected w4 delta brief to receive Slot available after w2 left: {delta4}"
    );
    assert_eq!(c, 0, "w3 acquire after slot freed failed: {err}");
    let w3_acq: Value = serde_json::from_str(&w3_acq_s).unwrap();
    assert_eq!(w3_acq["claim"]["capacity"], 2);
}

#[test]
fn test_state_based_lost_claim_warnings_and_previous_holder_notice() {
    use rusqlite::Connection;

    let dir = TempDir::new().unwrap();
    let repo = dir.path();

    // 1. Agent A joins and takes a 4h lane claim.
    let (c, _, err) = run_parley(repo, &["--agent", "agent-a", "brief"]);
    assert_eq!(c, 0, "agent-a brief failed: {err}");
    let (c, _, err) = run_parley(
        repo,
        &[
            "--agent",
            "agent-a",
            "claim",
            "lane:pr-42",
            "--ttl",
            "14400",
            "--intent",
            "Initial review",
        ],
    );
    assert_eq!(c, 0, "agent-a claim failed: {err}");

    // 2. Simulate an old server silently expiring the claim row with NO `claim.expired` event.
    let db_path = repo.join(".parley").join("local").join("state.db");
    {
        let conn = Connection::open(&db_path).unwrap();
        conn.execute(
            "UPDATE claims SET status = 'expired' WHERE agent_id = 'agent-a'",
            [],
        )
        .unwrap();
    }

    // 3. Agent B claims the freed lane -> previous holder Agent A gets notified directly.
    let (c, _, err) = run_parley(
        repo,
        &[
            "--agent",
            "agent-b",
            "claim",
            "lane:pr-42",
            "--intent",
            "Take over lane",
        ],
    );
    assert_eq!(c, 0, "agent-b claim failed: {err}");

    // 4. Agent A rejoins via brief and sees BOTH the state-based `claim_expired` warning
    //    naming the current holder + intent AND the direct takeover message from Agent B.
    let (c, brief1_s, err) = run_parley(repo, &["--format", "json", "--agent", "agent-a", "brief"]);
    assert_eq!(c, 0, "agent-a rejoin brief failed: {err}");
    let brief1: Value = serde_json::from_str(&brief1_s).unwrap();
    assert!(
        brief1["reality_warnings"]
            .as_array()
            .unwrap()
            .iter()
            .any(|w| {
                w["kind"] == "claim_expired"
                    && w["detail"]
                        .as_str()
                        .is_some_and(|d| d.contains("agent-b") && d.contains("Take over lane"))
            }),
        "expected state-based claim_expired warning naming new holder & intent: {brief1}"
    );
    assert!(
        brief1["unread_messages"]
            .as_array()
            .unwrap()
            .iter()
            .any(|m| {
                m["kind"] == "warning"
                    && m["to"].as_array().unwrap().iter().any(|t| t == "@agent-a")
                    && m["body"]
                        .as_str()
                        .is_some_and(|b| b.contains("agent-b") && b.contains("Take over lane"))
            }),
        "expected direct @agent-a takeover notification: {brief1}"
    );

    // 5. Second delta brief does NOT repeat the same lost-claim warning.
    let (c, brief2_s, err) = run_parley(
        repo,
        &[
            "--format", "json", "--agent", "agent-a", "brief", "--mode", "delta",
        ],
    );
    assert_eq!(c, 0, "agent-a second delta brief failed: {err}");
    let brief2: Value = serde_json::from_str(&brief2_s).unwrap();
    assert_eq!(brief2["no_change"], true, "expected no_change: {brief2}");
    assert!(
        !brief2["reality_warnings"]
            .as_array()
            .unwrap()
            .iter()
            .any(|w| w["kind"] == "claim_expired"),
        "lost-claim warning should not repeat after ack: {brief2}"
    );
}

#[test]
fn test_claim_list_guard_and_warnings() {
    let dir = TempDir::new().unwrap();
    let repo_pb = init_plain_repo(&dir);
    let repo = repo_pb.as_path();
    std::fs::create_dir_all(repo.join("src")).unwrap();
    std::fs::write(repo.join("src").join("real.rs"), "pub fn ok() {}\n").unwrap();

    // 1. Subcommand-like bare words are rejected and acquire 0 claims.
    for word in ["list", "ls", "show", "status", "mine"] {
        let (c, _, err) = run_parley(repo, &["--agent", "alice", "claim", word]);
        assert_ne!(c, 0, "expected `{word}` to be rejected");
        assert!(
            err.contains("parley status") && err.contains("parley claim --list"),
            "missing hint for `{word}`: {err}"
        );
    }
    let st0 = status_json(repo);
    assert!(
        st0["claims"].as_array().is_none_or(|a| a.is_empty()),
        "rejected bare words must create 0 claims: {st0}"
    );

    // 2. Acquire real claims for alice and bob; inspect with `claim --list` and `claim --list --mine`.
    let (c, _, err) = run_parley(
        repo,
        &[
            "--agent",
            "alice",
            "claim",
            "src/real.rs",
            "--intent",
            "Edit real file",
        ],
    );
    assert_eq!(c, 0, "alice claim failed: {err}");
    let (c, _, err) = run_parley(
        repo,
        &[
            "--agent",
            "bob",
            "claim",
            "lane:docs",
            "--intent",
            "Write docs",
        ],
    );
    assert_eq!(c, 0, "bob claim failed: {err}");

    let (c, list_all_s, err) = run_parley(repo, &["--format", "json", "claim", "--list"]);
    assert_eq!(c, 0, "claim --list failed: {err}");
    let list_all: Value = serde_json::from_str(&list_all_s).unwrap();
    assert_eq!(list_all["claims"].as_array().unwrap().len(), 2);

    let (c, list_mine_s, err) = run_parley(
        repo,
        &[
            "--format", "json", "--agent", "alice", "claim", "--list", "--mine",
        ],
    );
    assert_eq!(c, 0, "claim --list --mine failed: {err}");
    let list_mine: Value = serde_json::from_str(&list_mine_s).unwrap();
    assert_eq!(list_mine["claims"].as_array().unwrap().len(), 1);
    assert_eq!(list_mine["claims"][0]["agent_id"], "alice");

    let (c, list_md, err) = run_parley(repo, &["claim", "--list"]);
    assert_eq!(c, 0, "claim --list md failed: {err}");
    assert!(list_md.contains("Active Claims (2)"));
    assert!(list_md.contains("src/real.rs"));

    // 3. Exclusive glob matching no path in worktree emits non-blocking warning.
    let (c, missing_s, err) = run_parley(
        repo,
        &[
            "--format",
            "json",
            "--agent",
            "alice",
            "claim",
            "nonexistent/file.rs",
        ],
    );
    assert_eq!(c, 0, "claim missing path should remain non-blocking: {err}");
    let missing: Value = serde_json::from_str(&missing_s).unwrap();
    assert!(
        missing["warnings"].as_array().unwrap().iter().any(|w| w
            .as_str()
            .is_some_and(|s| s.contains("matched no existing path"))),
        "expected unmatched path warning: {missing}"
    );

    // 4. `lane:` claim without --intent warns (non-blocking); with --intent does not warn.
    let (c, no_intent_md, err) = run_parley(repo, &["--agent", "carol", "claim", "lane:pr-42"]);
    assert_eq!(c, 0, "lane claim without --intent failed: {err}");
    assert!(
        no_intent_md.contains("WARNING:") && no_intent_md.contains("--intent"),
        "expected --intent warning in md: {no_intent_md}"
    );

    let (c, with_intent_s, err) = run_parley(
        repo,
        &[
            "--format",
            "json",
            "--agent",
            "carol",
            "claim",
            "lane:pr-43",
            "--intent",
            "Review PR 43",
        ],
    );
    assert_eq!(c, 0, "lane claim with --intent failed: {err}");
    let with_intent: Value = serde_json::from_str(&with_intent_s).unwrap();
    assert!(
        with_intent.get("warnings").is_none(),
        "expected no warnings when --intent is provided: {with_intent}"
    );
}

/// A second exclusive claim over a live one is granted (advisory model), but it must be
/// loud on both sides: the first owner hears about it once, in plain words.
#[test]
fn test_contested_claim_warns_the_first_owner_once() {
    let tmp = TempDir::new().unwrap();
    let repo = init_plain_repo(&tmp);
    let (code, _, err) = run_parley(&repo, &["enable"]);
    assert_eq!(code, 0, "enable: {err}");
    let run = |agent: &str, rest: &[&str]| {
        let mut args = vec!["--agent", agent];
        args.extend_from_slice(rest);
        let (code, out, err) = run_parley(&repo, &args);
        assert_eq!(code, 0, "{agent} {rest:?}: {err}");
        out
    };

    // `first` held the file earlier, let it go, and holds it again now.
    run("first", &["claim", "docs/plan.md"]);
    run("first", &["release", "docs/plan.md"]);
    run(
        "first",
        &["claim", "docs/plan.md", "--intent", "rewrite plan"],
    );
    run("second", &["claim", "docs/plan.md", "--intent", "fix typo"]);
    // Renewing the contested claim must not send the warning again.
    run("second", &["claim", "docs/plan.md", "--intent", "fix typo"]);

    let brief = run("first", &["brief"]);
    assert_eq!(
        brief.matches("while you hold [docs/plan.md]").count(),
        1,
        "one warning for the live overlap:\n{brief}"
    );
    assert!(
        brief.contains("`second` claimed [docs/plan.md]") && brief.contains("fix typo"),
        "{brief}"
    );
    assert!(
        !brief.contains("your ended claim"),
        "the released claim is history while the owner holds the path again:\n{brief}"
    );
}

/// The warning to the first owner names what the other agent claimed and which of the
/// owner's own claims that touches, not the owner's claim twice.
#[test]
fn test_contested_claim_warning_names_both_sides() {
    // (owner's claims, carved out by a third agent, second agent's claim, warning)
    type Case<'a> = (&'a [&'a [&'a str]], Option<&'a str>, &'a [&'a str], &'a str);
    let cases: [Case; 4] = [
        (
            &[&["src/auth/**"]],
            None,
            &["src/auth/jwt.rs"],
            "`ben` claimed [src/auth/jwt.rs] while you hold [src/auth/**] (their intent: fix).",
        ),
        (
            &[&["src/auth/jwt.rs"]],
            None,
            &["src/auth/**"],
            "`ben` claimed [src/auth/**] while you hold [src/auth/jwt.rs] (their intent: fix).",
        ),
        // Only the paths that meet are named, over several claims of the owner.
        (
            &[&["src/auth/**", "web/**"], &["docs/API.md"]],
            None,
            &["src/auth/jwt.rs", "docs/API.md", "tests/a.rs"],
            "`ben` claimed [docs/API.md, src/auth/jwt.rs] while you hold [docs/API.md, src/auth/**] (their intent: fix).",
        ),
        // `src/b.rs` no longer belongs to the owner, so it is not part of the overlap.
        (
            &[&["src/**"]],
            Some("src/b.rs"),
            &["src/a.rs", "src/b.rs"],
            "`ben` claimed [src/a.rs] while you hold [src/**] (their intent: fix).",
        ),
    ];
    for (owned, carved, claimed, expected) in cases {
        let tmp = TempDir::new().unwrap();
        let repo = init_plain_repo(&tmp);
        let run = |agent: &str, rest: &[&str]| {
            let mut args = vec!["--agent", agent];
            args.extend_from_slice(rest);
            let (code, out, err) = run_parley(&repo, &args);
            assert_eq!(code, 0, "{agent} {rest:?}: {err}");
            out
        };
        run("ann", &["enable"]);
        for globs in owned {
            run("ann", &[&["claim"], *globs].concat());
        }
        if let Some(path) = carved {
            run(
                "cat",
                &["claim", path, "--force", "--reason", "agreed with ann"],
            );
            run("cat", &["release", path]);
        }
        run("ben", &[&["claim"], claimed, &["--intent", "fix"]].concat());

        let st = status_json(&repo);
        let warnings: Vec<&str> = st["recent_messages"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|m| m["from"] == "ben")
            .map(|m| m["body"].as_str().unwrap())
            .collect();
        assert_eq!(warnings.len(), 1, "{warnings:?}");
        assert!(warnings[0].starts_with(expected), "{warnings:?}");
        // The hook before a tool call cuts messages off. Both paths have to come before that.
        if owned == [["src/auth/**"]] {
            let (paths, _) = expected.split_once(" (").unwrap();
            let alert = run("ann", &["hook", "pre-tool"]);
            assert!(alert.contains(paths), "{alert}");
        }
        assert!(run("ann", &["brief"]).contains(expected));
    }
}

/// Other notes about overlapping claims name the path that the agent in question holds.
#[test]
fn test_notes_about_ended_claims_name_the_right_path() {
    let tmp = TempDir::new().unwrap();
    let repo = init_plain_repo(&tmp);
    let run = |agent: &str, rest: &[&str]| {
        let mut args = vec!["--agent", agent];
        args.extend_from_slice(rest);
        let (code, out, err) = run_parley(&repo, &args);
        assert_eq!(code, 0, "{agent} {rest:?}: {err}");
        out
    };
    run("ann", &["enable"]);
    run("ann", &["claim", "src/auth/**"]);
    run("runner", &["claim", "web/form.js", "--held-by", "job-1"]);
    rusqlite::Connection::open(repo.join(".git/parley/state.db"))
        .unwrap()
        .execute(
            "UPDATE claims SET lease_expires_at = '2020-01-01T00:00:00Z'",
            [],
        )
        .unwrap();

    // A writer outside parley that held one file, asked about by someone who wants the folder.
    let advisory = run("ben", &["claim", "web/**", "--check"]);
    // Ann's claim ran out, and Ben took one file of it.
    run("ben", &["claim", "src/auth/jwt.rs", "--intent", "fix"]);
    let brief = run("ann", &["brief"]);
    // Ann is gone. Whoever writes to her hears what Ben holds now.
    run("ann", &["leave", "--final"]);
    let sent = run("cat", &["msg", "@ann done with it?"]);

    assert_eq!(
        [
            advisory.contains("(claimed by `@runner`) held [web/form.js]"),
            brief.contains("`ben` claimed [src/auth/jwt.rs], which overlaps your ended claim on [src/auth/**] (their intent: fix)."),
            sent.contains("@ben (now holds overlapping claim `src/auth/jwt.rs`)"),
        ],
        [true; 3],
        "{advisory}\n{brief}\n{sent}"
    );
}

/// A release request is shown once while pending, and accepting it leaves neither a
/// stale open question nor a conflict with the path the owner just gave away.
#[test]
fn test_release_request_is_listed_once_and_accepting_it_leaves_no_residue() {
    let tmp = TempDir::new().unwrap();
    let repo = init_plain_repo(&tmp);
    let (code, _, err) = run_parley(&repo, &["enable"]);
    assert_eq!(code, 0, "enable: {err}");
    let run = |agent: &str, rest: &[&str]| {
        let mut args = vec!["--agent", agent];
        args.extend_from_slice(rest);
        let (code, out, err) = run_parley(&repo, &args);
        assert_eq!(code, 0, "{agent} {rest:?}: {err}");
        out
    };
    run("owner", &["claim", "src/**", "--intent", "refactor"]);
    let claim_id = status_json(&repo)["claims"][0]["id"]
        .as_str()
        .unwrap()
        .to_string();
    run(
        "asker",
        &[
            "claim",
            "--request-release",
            &claim_id,
            "--reason",
            "one-line fix",
            "src/a.rs",
        ],
    );

    let pending = run("owner", &["brief"]);
    assert!(
        pending.contains("Pending Claim Release Requests"),
        "{pending}"
    );
    assert_eq!(
        pending.matches("one-line fix").count(),
        1,
        "the request is shown once:\n{pending}"
    );
    let req_id = pending
        .split("--accept-release ")
        .nth(1)
        .and_then(|rest| rest.split('`').next())
        .expect("accept hint names the request id")
        .to_string();

    run("owner", &["claim", "--accept-release", &req_id]);
    run("asker", &["claim", "src/a.rs", "--intent", "one-line fix"]);

    let after = run("owner", &["brief"]);
    assert!(
        !after.contains("### Conflicts"),
        "a carved-out path is not a conflict:\n{after}"
    );
    assert!(
        !after.contains("Open Questions") && !after.contains("Release request `"),
        "an answered release request asks nothing more:\n{after}"
    );
}

/// Two owners of one file in two worktrees will meet in a git merge; both are told to
/// take turns. Owners sharing a worktree are not given that advice.
#[test]
fn test_contested_claim_across_worktrees_advises_taking_turns() {
    let tmp = TempDir::new().unwrap();
    let repo = init_plain_repo(&tmp);
    std::fs::write(repo.join("README.md"), "demo\n").unwrap();
    for args in [
        vec!["add", "-A"],
        vec![
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@example.invalid",
            "commit",
            "-q",
            "-m",
            "base",
        ],
        vec!["worktree", "add", "-q", "-b", "side", "../side"],
    ] {
        let out = Command::new("git")
            .current_dir(&repo)
            .args(&args)
            .output()
            .unwrap();
        assert!(out.status.success(), "git {args:?}: {out:?}");
    }
    let side = repo.parent().unwrap().join("side");
    let (code, _, err) = run_parley(&repo, &["enable"]);
    assert_eq!(code, 0, "enable: {err}");

    let (code, _, err) = run_parley(&repo, &["--agent", "first", "claim", "docs/API.md"]);
    assert_eq!(code, 0, "first claim: {err}");
    // Same worktree: contested, without the merge advice.
    let same = mcp_session(
        &repo,
        &["--agent", "second", "mcp"],
        &[mcp_call(
            1,
            "parley_claim",
            json!({ "globs": ["docs/API.md"] }),
        )],
    );
    let same_text = mcp_text(&same[0]);
    assert!(same_text.starts_with("CONTESTED claim"), "{same_text}");
    assert!(!same_text.contains("git merge"), "{same_text}");

    // Another worktree: both the claimer and the first owner are told to take turns.
    let other = mcp_session(
        &side,
        &["--agent", "third", "mcp"],
        &[mcp_call(
            1,
            "parley_claim",
            json!({ "globs": ["docs/API.md"] }),
        )],
    );
    let other_text = mcp_text(&other[0]);
    assert!(
        other_text.starts_with("CONTESTED claim") && other_text.contains("git merge"),
        "{other_text}"
    );
    let (code, brief, err) = run_parley(&repo, &["--agent", "first", "brief"]);
    assert_eq!(code, 0, "brief: {err}");
    assert_eq!(
        brief.matches("whoever edits second merges").count(),
        1,
        "only the claim from the other worktree carries the advice:\n{brief}"
    );
}

#[test]
fn test_expired_external_writer_advisory_check_acquire_exclusions_release_and_ack() {
    let tmp = TempDir::new().unwrap();
    let repo = init_plain_repo(&tmp);
    let db_path = repo.join(".git/parley/state.db");

    // 1. Agent A claims `src/**` with `--held-by job-1`, carves out `src/docs/**`, and leaves.
    let (code, c_out, err) = run_parley(
        &repo,
        &[
            "--format",
            "json",
            "--agent",
            "agent-a",
            "claim",
            "src/**",
            "--held-by",
            "job-1",
            "--intent",
            "external runner job-1",
        ],
    );
    assert_eq!(code, 0, "stderr={err}");
    let ext_claim_id = serde_json::from_str::<Value>(&c_out).unwrap()["claim"]["id"]
        .as_str()
        .unwrap()
        .to_string();

    assert_eq!(
        run_parley(
            &repo,
            &[
                "--agent",
                "agent-a",
                "claim",
                "--release-part",
                &ext_claim_id,
                "src/docs/**",
            ]
        )
        .0,
        0
    );
    assert_eq!(run_parley(&repo, &["--agent", "agent-a", "leave"]).0, 0);

    // Normal local claim (no `--held-by`) and explicitly released external claim must NOT warn.
    let (code, _, err) = run_parley(&repo, &["--agent", "agent-local", "claim", "tests/**"]);
    assert_eq!(code, 0, "stderr={err}");
    assert_eq!(
        run_parley(&repo, &["--agent", "agent-local", "leave", "--keep-claims"]).0,
        0
    );

    let (code, _, err) = run_parley(
        &repo,
        &[
            "--agent",
            "agent-rel",
            "claim",
            "scripts/**",
            "--held-by",
            "job-rel",
        ],
    );
    assert_eq!(code, 0, "stderr={err}");
    assert_eq!(
        run_parley(&repo, &["--agent", "agent-rel", "release", "scripts/**"]).0,
        0
    );

    // Simulate expiry past lease + grace for ext_claim_id and agent-local's claim.
    {
        let conn = rusqlite::Connection::open(&db_path).unwrap();
        conn.execute(
            "UPDATE claims SET lease_expires_at = '2020-01-01T00:00:00Z' WHERE status = 'active'",
            [],
        )
        .unwrap();
    }

    // 2. Exclusions respected: checking `src/docs/readme.md` gets NO advisory.
    let (code, doc_check_out, err) = run_parley(
        &repo,
        &[
            "--format",
            "json",
            "--agent",
            "agent-b",
            "claim",
            "src/docs/readme.md",
            "--check",
        ],
    );
    assert_eq!(code, 0, "stderr={err}");
    let doc_check: Value = serde_json::from_str(&doc_check_out).unwrap();
    assert!(
        doc_check.get("expired_external_advisories").is_none()
            || doc_check["expired_external_advisories"]
                .as_array()
                .unwrap()
                .is_empty(),
        "{doc_check}"
    );

    // Unrelated lane, normal expired local claim (`tests/**`), and released (`scripts/**`) get NO advisory.
    for scope in ["lane:unrelated", "tests/unit.rs", "scripts/build.sh"] {
        let (code, out, err) = run_parley(
            &repo,
            &[
                "--format", "json", "--agent", "agent-b", "claim", scope, "--check",
            ],
        );
        assert_eq!(code, 0, "scope={scope} stderr={err}");
        let v: Value = serde_json::from_str(&out).unwrap();
        assert!(
            v.get("expired_external_advisories").is_none()
                || v["expired_external_advisories"]
                    .as_array()
                    .unwrap()
                    .is_empty(),
            "scope={scope}: {v}"
        );
    }

    // 3. Agent B checks & acquires `src/core/lib.rs`: receives bounded advisory on CLI & MCP.
    let (code, cli_check_md, err) = run_parley(
        &repo,
        &["--agent", "agent-b", "claim", "src/core/lib.rs", "--check"],
    );
    assert_eq!(code, 0, "stderr={err}");
    assert!(cli_check_md.contains("ADVISORY:"), "{cli_check_md}");
    assert!(cli_check_md.contains("job-1"), "{cli_check_md}");
    assert!(
        cli_check_md.contains("external process state is unknown"),
        "{cli_check_md}"
    );

    let resps = mcp_session(
        &repo,
        &["--agent", "agent-b", "mcp"],
        &[
            mcp_call(
                1,
                "parley_claim",
                json!({ "action": "check", "globs": ["src/core/lib.rs"] }),
            ),
            mcp_call(
                2,
                "parley_claim",
                json!({ "action": "acquire", "globs": ["src/core/lib.rs"] }),
            ),
        ],
    );
    let mcp_check_txt = mcp_text(&resps[0]);
    assert!(mcp_check_txt.contains("advisory:"), "{mcp_check_txt}");
    assert!(mcp_check_txt.contains("job-1"), "{mcp_check_txt}");
    assert!(
        mcp_check_txt.contains("external process state is unknown"),
        "{mcp_check_txt}"
    );
    let mcp_acq_txt = mcp_text(&resps[1]);
    assert!(mcp_acq_txt.contains("advisory:"), "{mcp_acq_txt}");
    assert!(mcp_acq_txt.contains("job-1"), "{mcp_acq_txt}");

    // 4. `--ack-expired` suppresses future advisories for that expired claim.
    let (code, ack_out, err) = run_parley(
        &repo,
        &[
            "--format",
            "json",
            "--agent",
            "agent-b",
            "claim",
            "src/core/lib.rs",
            "--check",
            "--ack-expired",
        ],
    );
    assert_eq!(code, 0, "stderr={err}");
    let ack_val: Value = serde_json::from_str(&ack_out).unwrap();
    assert!(
        ack_val.get("expired_external_advisories").is_none()
            || ack_val["expired_external_advisories"]
                .as_array()
                .unwrap()
                .is_empty(),
        "{ack_val}"
    );

    let (code, after_ack_out, err) = run_parley(
        &repo,
        &[
            "--format",
            "json",
            "--agent",
            "agent-c",
            "claim",
            "src/core/lib.rs",
            "--check",
        ],
    );
    assert_eq!(code, 0, "stderr={err}");
    let after_ack: Value = serde_json::from_str(&after_ack_out).unwrap();
    assert!(
        after_ack.get("expired_external_advisories").is_none()
            || after_ack["expired_external_advisories"]
                .as_array()
                .unwrap()
                .is_empty(),
        "{after_ack}"
    );

    // 5. Lifetime bound: an external claim expired older than `external_expiry_advisory_hours` (24h) produces no advisory.
    let (code, old_out, err) = run_parley(
        &repo,
        &[
            "--format",
            "json",
            "--agent",
            "agent-old",
            "claim",
            "old_lane/**",
            "--held-by",
            "job-old",
        ],
    );
    assert_eq!(code, 0, "stderr={err}");
    let old_id = serde_json::from_str::<Value>(&old_out).unwrap()["claim"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    {
        let conn = rusqlite::Connection::open(&db_path).unwrap();
        conn.execute(
            "UPDATE claims SET status = 'expired', lease_expires_at = '2020-01-01T00:00:00Z', ended_at = '2020-01-01T01:00:00Z' WHERE id = ?1",
            [old_id],
        )
        .unwrap();
    }
    let (code, expired_old_out, err) = run_parley(
        &repo,
        &[
            "--format",
            "json",
            "--agent",
            "agent-b",
            "claim",
            "old_lane/file.rs",
            "--check",
        ],
    );
    assert_eq!(code, 0, "stderr={err}");
    let expired_old: Value = serde_json::from_str(&expired_old_out).unwrap();
    assert!(
        expired_old.get("expired_external_advisories").is_none()
            || expired_old["expired_external_advisories"]
                .as_array()
                .unwrap()
                .is_empty(),
        "{expired_old}"
    );
}

#[test]
fn test_shared_resource_pool_cross_project_isolation_capacity_mismatch_and_errors() {
    // Each project runs with a home of its own, so each can have its own user config.
    fn home_for(root: &Path) -> std::path::PathBuf {
        root.with_extension("home")
    }
    fn run_parley(root: &Path, args: &[&str]) -> (i32, String, String) {
        let home = home_for(root);
        run_parley_env(root, args, &[("HOME", home.to_str().unwrap())])
    }

    let tmp = TempDir::new().unwrap();
    let root_a = tmp.path().join("project-a");
    let root_b = tmp.path().join("project-b");
    let root_c = tmp.path().join("project-c");
    let pool_db = tmp.path().join("shared-pools").join("gpu.sqlite");

    let init_repo = |dir: &Path, name: &str| {
        std::fs::create_dir_all(dir.join("src")).unwrap();
        std::fs::write(dir.join("README.md"), format!("# {name}\n")).unwrap();
        std::fs::write(dir.join("src/secret.rs"), "pub fn secret() {}\n").unwrap();
        git(dir, &["init", "-b", "main"]);
        git(dir, &["config", "user.email", "test@example.com"]);
        git(dir, &["config", "user.name", "Test"]);
        git(dir, &["add", "."]);
        git(dir, &["commit", "-m", "init"]);
        let (code, _, err) = run_parley(dir, &["init"]);
        assert_eq!(code, 0, "init {name} stderr={err}");
    };

    init_repo(&root_a, "project-a");
    init_repo(&root_b, "project-b");
    init_repo(&root_c, "project-c");

    let shared_toml = |cap: u32, store_path: &Path| {
        format!(
            "[shared_resources.\"resource:shared-gpu\"]\nstore = {:?}\ncapacity = {cap}\n",
            store_path.to_string_lossy().as_ref()
        )
    };
    for root in [&root_a, &root_b] {
        let user_dir = home_for(root).join(".parley");
        std::fs::create_dir_all(&user_dir).unwrap();
        std::fs::write(user_dir.join("config.toml"), shared_toml(1, &pool_db)).unwrap();
    }

    assert_eq!(run_parley(&root_a, &["--agent", "agent-a", "join"]).0, 0);
    assert_eq!(run_parley(&root_b, &["--agent", "agent-b", "join"]).0, 0);
    assert_eq!(run_parley(&root_a, &["--agent", "agent-d", "join"]).0, 0);

    // 1. Simultaneous cap=1 acquire across root_a and root_b admits 1 holder and queues 1 waiter.
    let (res_a, res_b) = std::thread::scope(|s| {
        let h_a = s.spawn(|| {
            run_parley(
                &root_a,
                &[
                    "--format",
                    "json",
                    "--agent",
                    "agent-a",
                    "claim",
                    "resource:shared-gpu",
                    "--intent",
                    "job-from-a",
                ],
            )
        });
        let h_b = s.spawn(|| {
            run_parley(
                &root_b,
                &[
                    "--format",
                    "json",
                    "--agent",
                    "agent-b",
                    "claim",
                    "resource:shared-gpu",
                    "--intent",
                    "job-from-b",
                ],
            )
        });
        (h_a.join().unwrap(), h_b.join().unwrap())
    });
    let mut codes = [res_a.0, res_b.0];
    codes.sort();
    assert_eq!(codes, [0, 5], "a={res_a:?} b={res_b:?}");
    let json_a: Value = serde_json::from_str(&res_a.1).unwrap();
    let json_b: Value = serde_json::from_str(&res_b.1).unwrap();

    let (holder_root, holder_agent, waiter_root, waiter_agent) = if json_a["claim"].is_object() {
        assert!(
            json_b["claim"].is_null(),
            "cap=1 must not admit both: {json_b}"
        );
        assert!(json_b["queued"].is_object(), "{json_b}");
        assert_eq!(json_b["queue_position"], json!(1));
        assert!(!json_b["conflicts"].as_array().unwrap().is_empty());
        (&root_a, "agent-a", &root_b, "agent-b")
    } else {
        assert!(
            json_b["claim"].is_object(),
            "exactly one must acquire: a={json_a}, b={json_b}"
        );
        assert!(json_a["queued"].is_object(), "{json_a}");
        assert_eq!(json_a["queue_position"], json!(1));
        assert!(!json_a["conflicts"].as_array().unwrap().is_empty());
        (&root_b, "agent-b", &root_a, "agent-a")
    };

    // Enqueue a second waiter `agent-d` behind the first waiter (`queue_position == 2`).
    let (code, d_q_out, d_q_err) = run_parley(
        &root_a,
        &[
            "--format",
            "json",
            "--agent",
            "agent-d",
            "claim",
            "resource:shared-gpu",
            "--intent",
            "second-waiter",
        ],
    );
    assert_eq!(code, 5, "stderr={d_q_err}");
    let d_q_json: Value = serde_json::from_str(&d_q_out).unwrap();
    assert!(d_q_json["claim"].is_null());
    assert_eq!(d_q_json["queue_position"], json!(2), "{d_q_json}");

    // 2. Cross-project isolation: private task, file claim, and message in root_a never leak to root_b.
    assert_eq!(
        run_parley(
            &root_a,
            &[
                "--agent",
                "agent-a",
                "task",
                "add",
                "--id",
                "T-SECRET-A",
                "--title",
                "Private task in project A"
            ]
        )
        .0,
        0
    );
    assert_eq!(
        run_parley(&root_a, &["--agent", "agent-a", "claim", "src/secret.rs"]).0,
        0
    );
    assert_eq!(
        run_parley(
            &root_a,
            &[
                "--agent",
                "agent-a",
                "msg",
                "--to",
                "#all",
                "top secret message in project A"
            ]
        )
        .0,
        0
    );

    let (code, b_status_out, b_status_err) = run_parley(
        &root_b,
        &["--format", "json", "--agent", "observer-b", "status"],
    );
    assert_eq!(code, 0, "stderr={b_status_err}");
    assert!(!b_status_out.contains("T-SECRET-A"), "{b_status_out}");
    assert!(!b_status_out.contains("src/secret.rs"), "{b_status_out}");
    assert!(
        !b_status_out.contains("top secret message in project A"),
        "{b_status_out}"
    );
    let b_status: Value = serde_json::from_str(&b_status_out).unwrap();
    assert_eq!(
        b_status["shared_resources"][0]["resource"],
        json!("resource:shared-gpu")
    );
    assert_eq!(
        b_status["shared_resources"][0]["holders"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert_eq!(
        b_status["shared_resources"][0]["queue"]
            .as_array()
            .unwrap()
            .len(),
        2
    );

    let (code, b_brief_out, b_brief_err) = run_parley(
        &root_b,
        &["--format", "json", "--agent", "observer-b", "brief"],
    );
    assert_eq!(code, 0, "stderr={b_brief_err}");
    assert!(!b_brief_out.contains("T-SECRET-A"), "{b_brief_out}");
    assert!(!b_brief_out.contains("src/secret.rs"), "{b_brief_out}");
    assert!(
        !b_brief_out.contains("top secret message in project A"),
        "{b_brief_out}"
    );
    let b_brief: Value = serde_json::from_str(&b_brief_out).unwrap();
    assert_eq!(
        b_brief["shared_resources"][0]["resource"],
        json!("resource:shared-gpu")
    );
    assert_eq!(
        b_brief["shared_resources"][0]["holders"]
            .as_array()
            .unwrap()
            .len(),
        1
    );

    // 3. A user without [shared_resources] uses a private local store and is unaffected.
    let (code, c_out, c_err) = run_parley(
        &root_c,
        &[
            "--format",
            "json",
            "--agent",
            "agent-c",
            "claim",
            "resource:shared-gpu",
            "--capacity",
            "1",
        ],
    );
    assert_eq!(code, 0, "stderr={c_err}");
    let c_json: Value = serde_json::from_str(&c_out).unwrap();
    assert!(
        c_json["claim"].is_object(),
        "unconfigured root must acquire locally: {c_json}"
    );
    let (code, c_status_out, _) = run_parley(
        &root_c,
        &["--format", "json", "--agent", "agent-c", "status"],
    );
    assert_eq!(code, 0);
    let c_status: Value = serde_json::from_str(&c_status_out).unwrap();
    assert!(c_status["shared_resources"].is_null());

    // 4. Release wakes next FIFO waiter (#1) ONCE, and does not wake waiter #2 prematurely.
    std::thread::scope(|s| {
        let wait_handle = s.spawn(|| {
            run_parley(
                waiter_root,
                &[
                    "--format",
                    "json",
                    "--agent",
                    waiter_agent,
                    "wait",
                    "--watch-glob",
                    "resource:shared-gpu",
                    "--timeout",
                    "10",
                ],
            )
        });
        std::thread::sleep(std::time::Duration::from_millis(200));
        let (rel_code, _, rel_err) = run_parley(
            holder_root,
            &["--agent", holder_agent, "release", "resource:shared-gpu"],
        );
        assert_eq!(rel_code, 0, "release stderr={rel_err}");
        let (w_code, w_out, w_err) = wait_handle.join().unwrap();
        assert_eq!(w_code, 0, "wait stderr={w_err}");
        let w_json: Value = serde_json::from_str(&w_out).unwrap();
        assert_eq!(w_json["woke_up"], json!(true), "{w_json}");
        assert_eq!(w_json["released_claims"], json!(["resource:shared-gpu"]));
    });

    // Second wait by the same waiter #1 without another release must time out (woke ONCE).
    let (code, w2_out, w2_err) = run_parley(
        waiter_root,
        &[
            "--format",
            "json",
            "--agent",
            waiter_agent,
            "wait",
            "--watch-glob",
            "resource:shared-gpu",
            "--timeout",
            "1",
        ],
    );
    assert_eq!(code, 0, "stderr={w2_err}");
    let w2_json: Value = serde_json::from_str(&w2_out).unwrap();
    assert_eq!(
        w2_json["timed_out"],
        json!(true),
        "must not wake twice: {w2_json}"
    );

    // Waiter #2 (`agent-d`) must also NOT have been woken prematurely while #1 holds the notification.
    let (code, d_early_out, _) = run_parley(
        &root_a,
        &[
            "--format",
            "json",
            "--agent",
            "agent-d",
            "wait",
            "--watch-glob",
            "resource:shared-gpu",
            "--timeout",
            "1",
        ],
    );
    assert_eq!(code, 0);
    let d_early: Value = serde_json::from_str(&d_early_out).unwrap();
    assert_eq!(d_early["timed_out"], json!(true), "{d_early}");

    // 5. Waiter #1 acquires with 1s TTL -> lease expiry wakes `agent-d` ONCE.
    let (code, acq_out, acq_err) = run_parley(
        waiter_root,
        &[
            "--format",
            "json",
            "--agent",
            waiter_agent,
            "claim",
            "resource:shared-gpu",
            "--ttl",
            "1",
        ],
    );
    assert_eq!(code, 0, "stderr={acq_err}");
    let acq_json: Value = serde_json::from_str(&acq_out).unwrap();
    assert!(acq_json["claim"].is_object(), "{acq_json}");

    let (code, d_wake_out, d_wake_err) = run_parley(
        &root_a,
        &[
            "--format",
            "json",
            "--agent",
            "agent-d",
            "wait",
            "--watch-glob",
            "resource:shared-gpu",
            "--timeout",
            "6",
        ],
    );
    assert_eq!(code, 0, "stderr={d_wake_err}");
    let d_wake: Value = serde_json::from_str(&d_wake_out).unwrap();
    assert_eq!(
        d_wake["woke_up"],
        json!(true),
        "expiry must wake next waiter: {d_wake}"
    );
    assert_eq!(d_wake["released_claims"], json!(["resource:shared-gpu"]));

    // Calling wait again for `agent-d` without another expiry/release times out (woke ONCE).
    let (code, d_wake2_out, _) = run_parley(
        &root_a,
        &[
            "--format",
            "json",
            "--agent",
            "agent-d",
            "wait",
            "--watch-glob",
            "resource:shared-gpu",
            "--timeout",
            "1",
        ],
    );
    assert_eq!(code, 0);
    let d_wake2: Value = serde_json::from_str(&d_wake2_out).unwrap();
    assert_eq!(
        d_wake2["timed_out"],
        json!(true),
        "expiry wake must happen once: {d_wake2}"
    );

    // Clear `agent-d` waiting row before testing error modes.
    assert_eq!(
        run_parley(
            &root_a,
            &["--agent", "agent-d", "release", "resource:shared-gpu"]
        )
        .0,
        0
    );

    // 6. Capacity mismatch fails closed on CLI `--capacity` override AND config mismatch, never falling back to local DB.
    let (code, _, cap_flag_err) = run_parley(
        &root_b,
        &[
            "--agent",
            "agent-b",
            "claim",
            "resource:shared-gpu",
            "--capacity",
            "2",
        ],
    );
    assert_eq!(
        code, 2,
        "expected capacity mismatch InvalidInput: {cap_flag_err}"
    );
    assert!(cap_flag_err.contains("capacity mismatch"), "{cap_flag_err}");

    let cfg_b_path = home_for(&root_b).join(".parley").join("config.toml");
    let orig_b_cfg = std::fs::read_to_string(&cfg_b_path).unwrap();
    std::fs::write(
        &cfg_b_path,
        orig_b_cfg.replace("capacity = 1", "capacity = 2"),
    )
    .unwrap();

    for cmd_args in [
        vec!["--agent", "agent-b", "claim", "resource:shared-gpu"],
        vec!["--agent", "agent-b", "status"],
        vec!["--agent", "agent-b", "brief"],
    ] {
        let (code, _, err) = run_parley(&root_b, &cmd_args);
        assert_ne!(
            code, 0,
            "{cmd_args:?} must fail closed on capacity mismatch"
        );
        assert!(err.contains("capacity mismatch"), "{cmd_args:?} -> {err}");
    }

    // Confirm no private local claim was created in root_b on failure.
    let local_b_store_dir = Path::new(b_status["store_dir"].as_str().unwrap());
    let local_b_store = Store::open(local_b_store_dir, Config::default()).unwrap();
    assert!(local_b_store
        .list_claims(false)
        .unwrap()
        .into_iter()
        .all(|c| !c.globs.iter().any(|g| g == "resource:shared-gpu")));

    // 7. Unavailable / unwritable shared store fails closed with a visible error (never silent private copy).
    let file_not_dir = tmp.path().join("not-a-directory");
    std::fs::write(&file_not_dir, "blocking regular file").unwrap();
    let impossible_store = file_not_dir.join("nested").join("pool.sqlite");
    std::fs::write(&cfg_b_path, shared_toml(1, &impossible_store)).unwrap();
    let (code, _, unavail_err) = run_parley(
        &root_b,
        &["--agent", "agent-b", "claim", "resource:shared-gpu"],
    );
    assert_ne!(code, 0, "unavailable store must fail closed");
    assert!(
        unavail_err.contains("unavailable") || unavail_err.contains("shared pool"),
        "{unavail_err}"
    );
    assert!(local_b_store
        .list_claims(false)
        .unwrap()
        .into_iter()
        .all(|c| !c.globs.iter().any(|g| g == "resource:shared-gpu")));
}

/// Runs parley and checks the exit code.
fn expect(repo: &Path, code: i32, args: &[&str]) -> String {
    let (c, out, err) = run_parley(repo, args);
    assert_eq!(c, code, "{args:?}\nstdout: {out}\nstderr: {err}");
    format!("{out}{err}")
}

#[test]
fn test_release_gives_up_the_target_and_nothing_else() {
    let dir = tempfile::tempdir().unwrap();
    let repo = &init_plain_repo(&dir);
    std::fs::create_dir_all(repo.join(".parley")).unwrap();
    std::fs::write(
        repo.join(".parley/config.toml"),
        "[lanes]\ncore = [\"src/core/**\"]\n",
    )
    .unwrap();

    // A wider claim stays, without the released file, also when its lease is renewed.
    expect(repo, 0, &["--agent", "ann", "claim", "src/**"]);
    let out = expect(repo, 0, &["--agent", "ann", "release", "src/a.rs"]);
    assert!(
        out.contains("you still hold `src/**` except `src/a.rs`"),
        "{out}"
    );
    expect(
        repo,
        0,
        &["--agent", "ann", "msg", "--to", "#all", "still here"],
    );
    expect(
        repo,
        0,
        &["--agent", "ben", "claim", "src/a.rs", "--strict"],
    );
    expect(
        repo,
        3,
        &["--agent", "ben", "claim", "src/b.rs", "--strict"],
    );
    let out = expect(repo, 0, &["--agent", "ann", "release", "src/a.rs"]);
    assert!(out.contains("Released 0"), "it was given up before: {out}");

    // A list keeps its other files, and a target that covers a claim ends it.
    expect(repo, 0, &["--agent", "cat", "claim", "x.md", "y.md"]);
    expect(repo, 0, &["--agent", "cat", "release", "x.md"]);
    expect(repo, 0, &["--agent", "ben", "claim", "x.md", "--strict"]);
    expect(repo, 3, &["--agent", "ben", "claim", "y.md", "--strict"]);
    let out = expect(repo, 0, &["--agent", "ann", "release", "src"]);
    assert!(out.contains("Released 1"), "{out}");
    expect(
        repo,
        0,
        &["--agent", "ben", "claim", "src/b.rs", "--strict"],
    );

    // A lane goes together with the files it stands for.
    expect(
        repo,
        0,
        &["--agent", "dan", "claim", "lane:core", "--intent", "x"],
    );
    expect(
        repo,
        3,
        &["--agent", "ann", "claim", "src/core/m.rs", "--strict"],
    );
    let out = expect(repo, 0, &["--agent", "dan", "release", "lane:core"]);
    assert!(out.contains("Released 1"), "{out}");
    expect(
        repo,
        0,
        &["--agent", "ann", "claim", "src/core/m.rs", "--strict"],
    );
    let out = expect(
        repo,
        0,
        &["--agent", "dan", "claim", "lane:cor", "--intent", "x"],
    );
    assert!(
        out.contains("not in `[lanes]`") && out.contains("core"),
        "{out}"
    );
    let out = expect(
        repo,
        0,
        &["--agent", "dan", "claim", "lane:core", "--intent", "x"],
    );
    assert!(!out.contains("not in `[lanes]`"), "{out}");
}

#[test]
fn test_release_takes_a_claim_id_and_needs_a_target() {
    let dir = tempfile::tempdir().unwrap();
    let repo = &init_plain_repo(&dir);
    let claim = |glob: &str| {
        let out = expect(
            repo,
            0,
            &["--format", "json", "--agent", "ann", "claim", glob],
        );
        let v: Value = serde_json::from_str(&out).unwrap();
        v["claim"]["id"].as_str().unwrap().to_string()
    };
    let (wide, narrow) = (claim("src/**"), claim("src/a.rs"));
    let out = expect(repo, 2, &["--agent", "ben", "release", &wide]);
    assert!(out.contains("not an active claim of yours"), "{out}");
    let out = expect(repo, 0, &["--agent", "ann", "release", &wide]);
    assert!(out.contains("Released 1"), "{out}");
    expect(
        repo,
        0,
        &["--agent", "ben", "claim", "src/b.rs", "--strict"],
    );
    expect(
        repo,
        3,
        &["--agent", "ben", "claim", "src/a.rs", "--strict"],
    );
    expect(repo, 2, &["--agent", "ann", "release", &wide]);

    let resps = mcp_session(
        repo,
        &["mcp", "--agent", "ann"],
        &[
            mcp_call(1, "parley_claim", json!({ "action": "release" })),
            mcp_call(
                2,
                "parley_claim",
                json!({ "globs": ["docs/**"], "intent": "x" }),
            ),
            mcp_call(
                3,
                "parley_claim",
                json!({ "action": "release", "globs": ["docs/a.md"] }),
            ),
            mcp_call(
                4,
                "parley_claim",
                json!({ "action": "release", "globs": [narrow] }),
            ),
        ],
    );
    assert_eq!(resps[0]["result"]["isError"], json!(true), "{}", resps[0]);
    assert!(mcp_text(&resps[0]).contains("release_all"), "{}", resps[0]);
    let part = mcp_text(&resps[2]);
    assert!(
        part.contains("you still hold docs/**") && part.contains("excl=[docs/a.md]"),
        "{part}"
    );
    assert!(!part.contains("no matching"), "{part}");
    assert!(
        mcp_text(&resps[3]).contains("ok released 1"),
        "{}",
        resps[3]
    );
}

#[test]
fn test_with_lock_leaves_earlier_claims_alone() {
    let dir = tempfile::tempdir().unwrap();
    let repo = &init_plain_repo(&dir);
    let pool = dir.path().join("pool.sqlite");
    write_user_config(&format!(
        "[shared_resources.\"resource:lab\"]\nstore = {:?}\ncapacity = 1\n",
        pool.to_string_lossy()
    ));

    expect(repo, 0, &["--agent", "ann", "claim", "src/**"]);
    expect(repo, 0, &["--agent", "ann", "claim", "resource:port"]);
    for target in ["src/a.rs", "resource:port", "resource:lab"] {
        expect(
            repo,
            0,
            &["--agent", "ann", "with-lock", target, "--", "true"],
        );
    }
    expect(
        repo,
        3,
        &["--agent", "ben", "claim", "src/a.rs", "--strict"],
    );
    expect(
        repo,
        3,
        &["--agent", "ben", "claim", "resource:port", "--strict"],
    );
    // The lock on the shared pool was its own, so it is free again.
    expect(
        repo,
        0,
        &["--agent", "ben", "claim", "resource:lab", "--strict"],
    );
}

/// A pool with one slot: strict claims don't queue, the free slot waits for the first in line,
/// and it is passed on when that agent doesn't take it. The same for both kinds of pool.
fn check_queue_order(repo: &Path, resource: &str, capacity: &[&str], db: &Path, table: &str) {
    let claim = |code: i32, agent: &str, extra: &[&str]| {
        let args = [&["--agent", agent, "claim", resource], capacity, extra].concat();
        expect(repo, code, &args)
    };
    let release = |agent: &str| {
        expect(repo, 0, &["--agent", agent, "release", resource]);
    };
    let too_late = |agent: &str| {
        let conn = rusqlite::Connection::open(db).unwrap();
        let sql = format!(
            "UPDATE {table} SET notified_at = '2020-01-01T00:00:00.000Z' \
             WHERE agent_id = ?1 AND status = 'waiting' AND notified_at IS NOT NULL"
        );
        assert_eq!(conn.execute(&sql, [agent]).unwrap(), 1, "{agent} was told");
    };

    claim(0, "one", &[]);
    assert!(claim(3, "strict", &["--strict"]).contains("at capacity"));
    let out = claim(5, "two", &[]);
    assert!(
        out.contains("position #1"),
        "a refused claim isn't queued: {out}"
    );
    assert!(claim(5, "three", &[]).contains("position #2"));
    claim(0, "one", &[]);

    release("one");
    let out = claim(5, "three", &[]);
    assert!(out.contains("held for `two`"), "{out}");
    assert!(claim(3, "strict", &["--strict"]).contains("held for `two`"));
    assert!(claim(0, "strict", &["--check"]).contains("held for `two`"));
    claim(5, "one", &[]);
    claim(0, "two", &[]);
    claim(0, "two", &[]);

    release("two");
    too_late("three");
    let out = claim(5, "four", &[]);
    assert!(out.contains("held for `one`"), "{out}");
    let out = claim(5, "three", &[]);
    assert!(out.contains("position #3"), "back to the end: {out}");
    let told = expect(repo, 0, &["--agent", "three", "brief"]) + &out;
    assert!(told.contains("lost your"), "{told}");
    claim(0, "one", &[]);

    // Giving up the place passes a held slot on at once.
    release("one");
    release("four");
    claim(0, "three", &[]);
    release("three");
    claim(0, "strict", &["--strict"]);
    release("strict");
}

#[test]
fn test_a_free_slot_is_held_for_the_first_in_line() {
    let dir = tempfile::tempdir().unwrap();
    let repo = &init_plain_repo(&dir);
    let db = repo.join(".git/parley/state.db");
    check_queue_order(
        repo,
        "resource:gpu",
        &["--capacity", "1"],
        &db,
        "resource_queues",
    );

    // A larger number doesn't get past the queue, and an expired agent is passed over.
    let claim = |code: i32, agent: &str, n: &str| {
        expect(
            repo,
            code,
            &["--agent", agent, "claim", "resource:gpu", "--capacity", n],
        )
    };
    claim(0, "one", "1");
    claim(5, "two", "1");
    claim(5, "three", "1");
    rusqlite::Connection::open(&db)
        .unwrap()
        .execute(
            "UPDATE sessions SET status = 'expired' WHERE agent_id = 'two'",
            [],
        )
        .unwrap();
    expect(repo, 0, &["--agent", "one", "release", "resource:gpu"]);
    assert!(claim(5, "four", "9").contains("held for `three`"));
    claim(0, "three", "1");
}

#[test]
fn test_a_free_slot_of_a_shared_pool_is_held_for_the_first_in_line() {
    let dir = tempfile::tempdir().unwrap();
    let repo = &init_plain_repo(&dir);
    let db = dir.path().join("pool.sqlite");
    write_user_config(&format!(
        "[shared_resources.\"resource:lab\"]\nstore = {:?}\ncapacity = 1\n",
        db.to_string_lossy()
    ));
    check_queue_order(repo, "resource:lab", &[], &db, "pool_queues");
}

#[test]
fn test_every_free_slot_is_offered_and_waiting_keeps_the_place() {
    let dir = tempfile::tempdir().unwrap();
    let repo = &init_plain_repo(&dir);
    let claim = |code: i32, agent: &str| {
        expect(
            repo,
            code,
            &["--agent", agent, "claim", "resource:gpu", "--capacity", "2"],
        )
    };
    let holder = ["--agent", "one", "claim", "resource:gpu", "--capacity", "2"];
    expect(repo, 0, &holder);
    claim(0, "two");
    for agent in ["three", "four", "five"] {
        claim(5, agent);
    }
    // Waiting is a sign of life: the session gets a new lease.
    let db = repo.join(".git/parley/state.db");
    let conn = rusqlite::Connection::open(&db).unwrap();
    conn.execute(
        "UPDATE sessions SET lease_expires_at = '2020-01-01T00:00:00.000Z' WHERE agent_id = 'three'",
        [],
    )
    .unwrap();
    expect(
        repo,
        0,
        &[
            "--agent",
            "three",
            "wait",
            "--watch-glob",
            "resource:gpu",
            "--timeout",
            "1",
        ],
    );
    expect(repo, 0, &["--agent", "one", "release", "--all"]);
    expect(repo, 0, &["--agent", "two", "leave"]);
    // Two places are free, and both of the first two are told.
    let told: Vec<String> = conn
        .prepare("SELECT agent_id FROM resource_queues WHERE notified_at IS NOT NULL AND status = 'waiting' ORDER BY rowid")
        .unwrap()
        .query_map([], |r| r.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    assert_eq!(told, ["three", "four"]);
    claim(5, "five");
    claim(0, "four");
    claim(0, "three");
}
