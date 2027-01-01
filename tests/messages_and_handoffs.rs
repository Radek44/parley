mod common;
#[allow(unused_imports)]
use common::*;

#[test]
fn test_pinned_facts_and_scoped_docs() {
    let (_tmp, main_repo, _wt_auth) = setup_repo_with_worktree();
    std::fs::create_dir_all(main_repo.join(".parley")).unwrap();
    std::fs::write(
        main_repo.join(".parley/config.toml"),
        r#"
schema_version = 2

[[docs]]
path = "docs/RENDER.md"
section = "Shaders"
summary = "Shader budget & instance uniform limits"
scope = ["src/render/**"]

[[docs]]
path = "docs/AUDIO.md"
summary = "Procedural SFX guidelines"
scope = ["src/audio/**"]

[[docs]]
path = "docs/DEV.md"
summary = "Test suites & gate commands"
scope = []
"#,
    )
    .unwrap();

    // Pinned safety invariant.
    let (code, _, _) = run_parley(
        &main_repo,
        &[
            "--agent",
            "agy",
            "fact",
            "save.live",
            "Never run plain godot --path .; pass --setup= or --smoke",
            "--pinned",
        ],
    );
    assert_eq!(code, 0);

    // Several normal facts.
    for i in 0..5 {
        let (code, _, _) = run_parley(
            &main_repo,
            &[
                "--agent",
                "agy",
                "fact",
                &format!("note.{i}"),
                "Routine implementation detail for background context testing",
            ],
        );
        assert_eq!(code, 0);
    }

    // Tight token budget still preserves pinned_facts and filters relevant_docs by scope.
    // (Budget leaves room for `agy`, which is now an active peer because writes register.)
    let (code, out, _) = run_parley(
        &main_repo,
        &[
            "--format",
            "json",
            "--agent",
            "codex",
            "brief",
            "--scope",
            "src/render/**",
            "--max-tokens",
            "420",
        ],
    );
    assert_eq!(code, 0);
    let brief: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(brief["pinned_facts"][0]["key"], "save.live");
    assert_eq!(brief["pinned_facts"][0]["pinned"], true);

    let docs = brief["relevant_docs"].as_array().unwrap();
    let doc_paths: Vec<&str> = docs.iter().filter_map(|d| d["path"].as_str()).collect();
    assert!(doc_paths.contains(&"docs/RENDER.md"), "docs={docs:?}");
    assert!(doc_paths.contains(&"docs/DEV.md"), "docs={docs:?}");
    assert!(!doc_paths.contains(&"docs/AUDIO.md"), "docs={docs:?}");
}

#[test]
fn test_threaded_chat_and_wait() {
    let (_tmp, main_repo, _wt_auth) = setup_repo_with_worktree();
    assert_eq!(run_parley(&main_repo, &["--agent", "codex", "join"]).0, 0);

    // Initial message from agy opening thread.
    let (code, out, _) = run_parley(
        &main_repo,
        &[
            "--format",
            "json",
            "--agent",
            "agy",
            "msg",
            "--to",
            "@codex",
            "--kind",
            "question",
            "--thread",
            "shader-split",
            "Split voxel_actor.gdshader or raise buffer_size?",
        ],
    );
    assert_eq!(code, 0);
    let sent: Value = serde_json::from_str(&out).unwrap();
    let seq = sent["seq"].as_i64().unwrap();

    // Background thread posts Codex's reply after 350ms.
    let repo_clone = main_repo.clone();
    let handle = std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(350));
        let (c, _, _) = run_parley(
            &repo_clone,
            &[
                "--agent",
                "codex",
                "msg",
                "--to",
                "@agy",
                "--kind",
                "info",
                "--thread",
                "shader-split",
                "Let us split voxel_actor.gdshader cleanly.",
            ],
        );
        assert_eq!(c, 0);
    });

    let (code, out, _) = run_parley(
        &main_repo,
        &[
            "--format",
            "json",
            "--agent",
            "agy",
            "wait",
            "--thread",
            "shader-split",
            "--since-seq",
            &seq.to_string(),
            "--timeout",
            "5",
        ],
    );
    handle.join().unwrap();
    assert_eq!(code, 0);
    let wait_res: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(wait_res["woke_up"], true);
    assert_eq!(wait_res["timed_out"], false);
    assert_eq!(wait_res["messages"][0]["from"], "codex");
    assert_eq!(wait_res["messages"][0]["thread_id"], "shader-split");
}

#[test]
fn test_proposal_escalation_and_ratification() {
    let (_tmp, main_repo, _wt_auth) = setup_repo_with_worktree();

    // 1. Disagreement reaching max_rounds=2 escalates to needs_human in Tier 1.
    let (code, out, _) = run_parley(
        &main_repo,
        &[
            "--format",
            "json",
            "--agent",
            "claude",
            "propose",
            "create",
            "--key",
            "render.fx_status",
            "--title",
            "Raise global shader uniform buffer_size",
            "--body",
            "Keep single voxel.gdshader and bump project.godot buffer_size=262144",
            "--max-rounds",
            "2",
            "--durable",
        ],
    );
    assert_eq!(code, 0);
    let p1: Value = serde_json::from_str(&out).unwrap();
    let p1_id = p1["id"].as_str().unwrap();
    assert!(main_repo
        .join(format!(".parley/proposals/{p1_id}.md"))
        .is_file());

    let (code, out, _) = run_parley(
        &main_repo,
        &[
            "--format",
            "json",
            "--agent",
            "codex",
            "propose",
            "vote",
            p1_id,
            "--stance",
            "counter",
            "--note",
            "Prefer splitting voxel_actor.gdshader so static scenery stays lean",
        ],
    );
    assert_eq!(code, 0);
    let v1: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(v1["proposal"]["status"], "needs_human");

    // Brief shows needs_human proposal even under tight token budget.
    let (code, out, _) = run_parley(
        &main_repo,
        &[
            "--format",
            "json",
            "--agent",
            "agy",
            "brief",
            "--max-tokens",
            "260",
        ],
    );
    assert_eq!(code, 0);
    let brief: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(brief["open_proposals"][0]["status"], "needs_human");

    // 2. Consensus with --ratify records the keyed Fact automatically.
    let (code, out, _) = run_parley(
        &main_repo,
        &[
            "--format",
            "json",
            "--agent",
            "agy",
            "propose",
            "create",
            "--key",
            "db.mode",
            "--title",
            "Use SQLite WAL mode",
            "--body",
            "WAL mode with DELETE fallback for strict sandboxes",
            "--durable",
        ],
    );
    assert_eq!(code, 0);
    let p2: Value = serde_json::from_str(&out).unwrap();
    let p2_id = p2["id"].as_str().unwrap();

    let (code, out, _) = run_parley(
        &main_repo,
        &[
            "--format", "json", "--agent", "codex", "propose", "vote", p2_id, "--stance", "agree",
            "--ratify",
        ],
    );
    assert_eq!(code, 0);
    let v2: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(v2["proposal"]["status"], "ratified");
    assert_eq!(v2["ratified_fact"]["key"], "db.mode");
    assert!(main_repo.join(".parley/decisions/db-mode.md").is_file());
}

#[test]
fn test_proposal_quorum_hint() {
    let tmp = TempDir::new().unwrap();
    let repo = tmp.path().join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    git(&repo, &["init", "-b", "main"]);
    git(&repo, &["config", "user.email", "test@example.com"]);
    git(&repo, &["config", "user.name", "Test User"]);
    std::fs::write(repo.join("README.md"), "# Test\n").unwrap();
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "-m", "init"]);

    for agent in ["peer-a", "peer-b"] {
        let (code, _, stderr) =
            run_parley(&repo, &["--agent", agent, "--harness", "codex", "brief"]);
        assert_eq!(code, 0, "stderr={stderr}");
    }

    let (code, out, stderr) = run_parley(
        &repo,
        &[
            "--format",
            "json",
            "--agent",
            "peer-a",
            "propose",
            "create",
            "--key",
            "api.mode",
            "--title",
            "Use async engine",
            "--body",
            "All public API methods return futures.",
        ],
    );
    assert_eq!(code, 0, "stderr={stderr}");
    let prop_id = serde_json::from_str::<Value>(&out).unwrap()["id"]
        .as_str()
        .unwrap()
        .to_string();

    // Second peer agrees without --ratify -> quorum_reached=true + hint populated.
    let (code, out, stderr) = run_parley(
        &repo,
        &[
            "--format", "json", "--agent", "peer-b", "propose", "vote", &prop_id, "--stance",
            "agree",
        ],
    );
    assert_eq!(code, 0, "stderr={stderr}");
    let vote_val: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(vote_val["proposal"]["status"], "open");
    assert_eq!(vote_val["quorum_reached"], true);
    let hint = vote_val["hint"].as_str().unwrap();
    assert!(hint.contains("ratify"));

    // Finalizing with --ratify succeeds and creates the active fact.
    let (code, out, stderr) = run_parley(
        &repo,
        &[
            "--format", "json", "--agent", "peer-a", "propose", "vote", &prop_id, "--stance",
            "agree", "--ratify",
        ],
    );
    assert_eq!(code, 0, "stderr={stderr}");
    let rat_val: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(rat_val["proposal"]["status"], "ratified");
    assert_eq!(rat_val["ratified_fact"]["key"], "api.mode");
    assert_eq!(rat_val["quorum_reached"], false);
}

#[test]
fn test_ratified_fact_preserves_proposal_body() {
    let tmp = TempDir::new().unwrap();
    let repo = tmp.path().join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    git(&repo, &["init", "-b", "main"]);
    git(&repo, &["config", "user.email", "test@example.com"]);
    git(&repo, &["config", "user.name", "Test User"]);
    std::fs::write(repo.join("README.md"), "# TLS\n").unwrap();
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "-m", "init"]);

    let (code, out, stderr) = run_parley(
        &repo,
        &[
            "--format",
            "json",
            "--agent",
            "author-a",
            "propose",
            "create",
            "--key",
            "net.tls",
            "--title",
            "Enforce TLS 1.3",
            "--body",
            "All HTTP clients must reject TLS 1.2.",
        ],
    );
    assert_eq!(code, 0, "stderr={stderr}");
    let prop_id = serde_json::from_str::<Value>(&out).unwrap()["id"]
        .as_str()
        .unwrap()
        .to_string();

    let (code, out, stderr) = run_parley(
        &repo,
        &[
            "--format",
            "json",
            "--agent",
            "voter-b",
            "propose",
            "vote",
            &prop_id,
            "--stance",
            "agree",
            "--note",
            "Looks great from voter B",
            "--ratify",
        ],
    );
    assert_eq!(code, 0, "stderr={stderr}");
    let v: Value = serde_json::from_str(&out).unwrap();
    let stmt = v["ratified_fact"]["statement"].as_str().unwrap();
    assert!(stmt.contains("Enforce TLS 1.3: All HTTP clients must reject TLS 1.2."));
    assert!(!stmt.contains("Looks great from voter B"));
}

#[test]
fn test_handoff_auto_supersede_and_dismiss() {
    let tmp = TempDir::new().unwrap();
    let repo = tmp.path().join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    git(&repo, &["init", "-b", "main"]);
    git(&repo, &["config", "user.email", "test@example.com"]);
    git(&repo, &["config", "user.name", "Test User"]);
    std::fs::write(repo.join("README.md"), "# Handoff\n").unwrap();
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "-m", "init"]);

    let (code, out1, stderr) = run_parley(
        &repo,
        &[
            "--format",
            "json",
            "--agent",
            "codex-a",
            "handoff",
            "create",
            "--summary",
            "First baton",
        ],
    );
    assert_eq!(code, 0, "stderr={stderr}");
    let h1 = serde_json::from_str::<Value>(&out1).unwrap()["id"]
        .as_str()
        .unwrap()
        .to_string();

    let (code, out2, stderr) = run_parley(
        &repo,
        &[
            "--format",
            "json",
            "--agent",
            "codex-a",
            "handoff",
            "create",
            "--summary",
            "Second baton",
        ],
    );
    assert_eq!(code, 0, "stderr={stderr}");
    let h2 = serde_json::from_str::<Value>(&out2).unwrap()["id"]
        .as_str()
        .unwrap()
        .to_string();

    let (_, list_all, _) = run_parley(&repo, &["--format", "json", "handoff", "list", "--all"]);
    let items = serde_json::from_str::<Value>(&list_all).unwrap();
    let h1_row = items
        .as_array()
        .unwrap()
        .iter()
        .find(|h| h["id"] == h1)
        .unwrap();
    let h2_row = items
        .as_array()
        .unwrap()
        .iter()
        .find(|h| h["id"] == h2)
        .unwrap();
    assert_eq!(h1_row["status"], "superseded");
    assert_eq!(h2_row["status"], "pending");

    let (code, dismiss_out, stderr) = run_parley(
        &repo,
        &[
            "--format", "json", "--agent", "codex-a", "handoff", "dismiss", &h2,
        ],
    );
    assert_eq!(code, 0, "stderr={stderr}");
    assert_eq!(
        serde_json::from_str::<Value>(&dismiss_out).unwrap()["status"],
        "superseded"
    );

    let (_, list_pending, _) = run_parley(&repo, &["--format", "json", "handoff", "list"]);
    assert!(serde_json::from_str::<Value>(&list_pending)
        .unwrap()
        .as_array()
        .unwrap()
        .is_empty());
}

#[test]
fn test_subagent_parent_and_distinct_harness_quorum() {
    let tmp = TempDir::new().unwrap();
    let repo = tmp.path().join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    git(&repo, &["init", "-b", "main"]);
    git(&repo, &["config", "user.email", "test@example.com"]);
    git(&repo, &["config", "user.name", "Test User"]);
    std::fs::write(repo.join("README.md"), "# Quorum\n").unwrap();
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "-m", "init"]);

    assert_eq!(
        run_parley(
            &repo,
            &["--agent", "lead-claude", "--harness", "claude", "brief"]
        )
        .0,
        0
    );
    assert_eq!(
        run_parley(
            &repo,
            &["--agent", "lead-codex", "--harness", "codex", "brief"]
        )
        .0,
        0
    );
    assert_eq!(
        run_parley(
            &repo,
            &[
                "--agent",
                "worker-codex",
                "--harness",
                "codex",
                "brief",
                "--parent",
                "lead-codex"
            ]
        )
        .0,
        0
    );

    let (code, prop_out, stderr) = run_parley(
        &repo,
        &[
            "--format",
            "json",
            "--agent",
            "lead-codex",
            "propose",
            "create",
            "--title",
            "Align scoring",
            "--body",
            "Canonical scoring spec",
        ],
    );
    assert_eq!(code, 0, "stderr={stderr}");
    let prop_id = serde_json::from_str::<Value>(&prop_out).unwrap()["id"]
        .as_str()
        .unwrap()
        .to_string();

    // Sub-agent vote must NOT trigger lead quorum while lead-claude hasn't voted.
    let (code, vote_worker, _) = run_parley(
        &repo,
        &[
            "--format",
            "json",
            "--agent",
            "worker-codex",
            "propose",
            "vote",
            &prop_id,
            "--stance",
            "agree",
        ],
    );
    assert_eq!(code, 0);
    assert_eq!(
        serde_json::from_str::<Value>(&vote_worker).unwrap()["quorum_reached"],
        false
    );

    // Once the other lead votes agree, quorum_reached flips to true.
    let (code, vote_lead, _) = run_parley(
        &repo,
        &[
            "--format",
            "json",
            "--agent",
            "lead-claude",
            "propose",
            "vote",
            &prop_id,
            "--stance",
            "agree",
        ],
    );
    assert_eq!(code, 0);
    assert_eq!(
        serde_json::from_str::<Value>(&vote_lead).unwrap()["quorum_reached"],
        true
    );

    // Watch snapshot exposes parent_agent_id and lag.
    let (code, snap_out, _) = run_parley(&repo, &["--format", "json", "watch", "--once"]);
    assert_eq!(code, 0);
    let snap: Value = serde_json::from_str(&snap_out).unwrap();
    let worker = snap["sessions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["agent_id"] == "worker-codex")
        .unwrap();
    assert_eq!(worker["parent_agent_id"], "lead-codex");
}

#[test]
fn test_msg_comma_recipients_split_and_warn_unknown() {
    let tmp = TempDir::new().unwrap();
    let repo = init_plain_repo(&tmp);

    assert_eq!(run_parley(&repo, &["--agent", "alice", "brief"]).0, 0);
    assert_eq!(run_parley(&repo, &["--agent", "bob", "brief"]).0, 0);

    // Without --allow-unknown-recipient, `@ghost` causes the call to fail with a suggestion.
    let (code, _, err) = run_parley(
        &repo,
        &[
            "--agent",
            "alice",
            "msg",
            "--to",
            "@bob,@ghost",
            "Rejected without escape hatch",
        ],
    );
    assert_ne!(code, 0);
    assert!(err.contains("unknown recipient `ghost`"), "err={err}");

    let (code, msg_out, err) = run_parley(
        &repo,
        &[
            "--format",
            "json",
            "--agent",
            "alice",
            "msg",
            "--allow-unknown-recipient",
            "--to",
            "@bob,@alice,@bob,@ghost",
            "Multi-target ping",
        ],
    );
    assert_eq!(code, 0, "stderr={err}");
    let msg_val: Value = serde_json::from_str(&msg_out).unwrap();
    assert_eq!(msg_val["to"], json!(["@bob", "@alice", "@ghost"]));
    let warnings = msg_val["warnings"].as_array().unwrap();
    assert!(
        warnings
            .iter()
            .any(|w| w.as_str().unwrap().contains("@ghost")),
        "expected warning for unknown recipient: {msg_val}"
    );
    assert!(
        !warnings
            .iter()
            .any(|w| w.as_str().unwrap().contains("@bob")),
        "did not expect warning for known @bob: {msg_val}"
    );

    let (code, bob_out, err) = run_parley(&repo, &["--format", "json", "--agent", "bob", "brief"]);
    assert_eq!(code, 0, "stderr={err}");
    let bob_brief: Value = serde_json::from_str(&bob_out).unwrap();
    assert!(
        bob_brief["unread_messages"]
            .as_array()
            .unwrap()
            .iter()
            .any(|m| m["body"] == "Multi-target ping"),
        "expected bob to receive direct message: {bob_brief}"
    );
}

#[test]
fn test_reply_to_inherits_thread_and_validates_parent() {
    let tmp = TempDir::new().unwrap();
    let repo = init_plain_repo(&tmp);
    assert_eq!(run_parley(&repo, &["--agent", "bob", "join"]).0, 0);

    let (code, q_out, err) = run_parley(
        &repo,
        &[
            "--format",
            "json",
            "--agent",
            "alice",
            "msg",
            "--to",
            "@bob",
            "--kind",
            "question",
            "--thread",
            "study",
            "Which runner config?",
        ],
    );
    assert_eq!(code, 0, "stderr={err}");
    let q_val: Value = serde_json::from_str(&q_out).unwrap();
    let q_seq = q_val["seq"].as_i64().unwrap().to_string();

    // Replying with --reply-to and no --thread inherits parent's `study` thread.
    let (code, r_out, err) = run_parley(
        &repo,
        &[
            "--format",
            "json",
            "--agent",
            "bob",
            "msg",
            "--to",
            "@alice",
            "--reply-to",
            &q_seq,
            "Use guarded runner.",
        ],
    );
    assert_eq!(code, 0, "stderr={err}");
    let r_val: Value = serde_json::from_str(&r_out).unwrap();
    assert_eq!(r_val["thread_id"], "study");
    assert_eq!(r_val["reply_to"], q_seq);

    // Explicit --thread overrides inheritance.
    let (code, r2_out, err) = run_parley(
        &repo,
        &[
            "--format",
            "json",
            "--agent",
            "bob",
            "msg",
            "--to",
            "@alice",
            "--reply-to",
            &q_seq,
            "--thread",
            "alignment",
            "Forking thread intentionally.",
        ],
    );
    assert_eq!(code, 0, "stderr={err}");
    assert_eq!(
        serde_json::from_str::<Value>(&r2_out).unwrap()["thread_id"],
        "alignment"
    );

    // Nonexistent reply_to is rejected cleanly.
    let (code, _, stderr) = run_parley(
        &repo,
        &[
            "--agent",
            "bob",
            "msg",
            "--reply-to",
            "999999",
            "Orphan reply",
        ],
    );
    assert_ne!(code, 0);
    assert!(stderr.contains("reply_to"), "stderr={stderr}");
}

#[test]
fn test_truncated_brief_and_wait_never_drop_unread_messages() {
    let tmp = TempDir::new().unwrap();
    let repo = init_plain_repo(&tmp);

    // Peer joins at cursor 0.
    assert_eq!(run_parley(&repo, &["--agent", "reader", "brief"]).0, 0);

    // Alice posts several direct and broadcast messages with long bodies so max_tokens truncates.
    for i in 1..=4 {
        let body = format!(
            "MSG_ITEM_{i}: {}",
            "detailed context payload for truncation test ".repeat(8)
        );
        assert_eq!(
            run_parley(
                &repo,
                &["--agent", "alice", "msg", "--to", "@reader", &body]
            )
            .0,
            0
        );
    }

    // First brief with small token budget returns only a subset and reports unread_remaining.
    let (code, b1_out, err) = run_parley(
        &repo,
        &[
            "--format",
            "json",
            "--agent",
            "reader",
            "brief",
            "--mode",
            "delta",
            "--max-tokens",
            "180",
        ],
    );
    assert_eq!(code, 0, "stderr={err}");
    let b1: Value = serde_json::from_str(&b1_out).unwrap();
    assert_eq!(b1["truncated"], true, "{b1}");
    assert!(b1["unread_remaining"].as_u64().unwrap() > 0, "{b1}");
    let mut seen: Vec<String> = b1["unread_messages"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| m["body"].as_str().unwrap().to_string())
        .collect();
    assert!(seen.len() < 4, "expected truncation: {b1}");

    // Also verify markdown header surfaces `unread remaining` (use --no-ack so JSON pass below still gets remaining items).
    let (code, md1, _) = run_parley(
        &repo,
        &[
            "--agent",
            "reader",
            "brief",
            "--mode",
            "delta",
            "--max-tokens",
            "180",
            "--no-ack",
        ],
    );
    assert_eq!(code, 0);
    assert!(md1.contains("unread remaining"), "{md1}");

    // Full-budget follow-up brief collects the rest with no loss and no duplicates.
    let (code, b2_out, err) = run_parley(
        &repo,
        &[
            "--format",
            "json",
            "--agent",
            "reader",
            "brief",
            "--mode",
            "delta",
            "--max-tokens",
            "5000",
        ],
    );
    assert_eq!(code, 0, "stderr={err}");
    let b2: Value = serde_json::from_str(&b2_out).unwrap();
    for m in b2["unread_messages"].as_array().unwrap() {
        let body = m["body"].as_str().unwrap().to_string();
        assert!(!seen.contains(&body), "duplicate delivered: {body}");
        seen.push(body);
    }
    let (code, b_md_check, _) = run_parley(
        &repo,
        &[
            "--format", "json", "--agent", "reader", "brief", "--mode", "delta",
        ],
    );
    assert_eq!(code, 0);
    assert!(
        serde_json::from_str::<Value>(&b_md_check).unwrap()["unread_messages"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    for i in 1..=4 {
        assert!(
            seen.iter()
                .any(|s| s.starts_with(&format!("MSG_ITEM_{i}:"))),
            "missing message {i} across truncated + follow-up briefs; seen={seen:?}"
        );
    }

    // `wait --on-handoff` and `wait --thread` must NOT advance cursor past unreturned messages.
    assert_eq!(
        run_parley(
            &repo,
            &[
                "--agent",
                "alice",
                "msg",
                "--to",
                "@reader",
                "--thread",
                "t-other",
                "UNRETURNED_OTHER_THREAD",
            ]
        )
        .0,
        0
    );

    let repo_clone = repo.clone();
    let poster = std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(250));
        assert_eq!(
            run_parley(
                &repo_clone,
                &[
                    "--agent",
                    "alice",
                    "msg",
                    "--to",
                    "@reader",
                    "--thread",
                    "t-target",
                    "RETURNED_TARGET_THREAD",
                ]
            )
            .0,
            0
        );
    });

    let (code, wait_out, err) = run_parley(
        &repo,
        &[
            "--format",
            "json",
            "--agent",
            "reader",
            "wait",
            "--thread",
            "t-target",
            "--timeout",
            "5",
        ],
    );
    poster.join().unwrap();
    assert_eq!(code, 0, "stderr={err}");
    let wait_val: Value = serde_json::from_str(&wait_out).unwrap();
    assert_eq!(wait_val["messages"].as_array().unwrap().len(), 1);
    assert_eq!(wait_val["messages"][0]["body"], "RETURNED_TARGET_THREAD");

    // Reader's next brief must still see UNRETURNED_OTHER_THREAD (and not duplicate RETURNED_TARGET_THREAD).
    let (code, b3_out, err) = run_parley(
        &repo,
        &[
            "--format", "json", "--agent", "reader", "brief", "--mode", "delta",
        ],
    );
    assert_eq!(code, 0, "stderr={err}");
    let b3: Value = serde_json::from_str(&b3_out).unwrap();
    let bodies3: Vec<&str> = b3["unread_messages"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| m["body"].as_str().unwrap())
        .collect();
    assert!(
        bodies3.contains(&"UNRETURNED_OTHER_THREAD"),
        "wait swallowed earlier unreturned message: {bodies3:?}"
    );
    assert!(
        !bodies3.contains(&"RETURNED_TARGET_THREAD"),
        "already returned wait message duplicated: {bodies3:?}"
    );
}

#[test]
fn test_handoff_lifecycle_expiry_validation_amend_and_brief_filtering() {
    let tmp = TempDir::new().unwrap();
    let repo = tmp.path().join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    git(&repo, &["init", "-b", "main"]);
    git(&repo, &["config", "user.email", "test@example.com"]);
    git(&repo, &["config", "user.name", "Test User"]);
    std::fs::write(repo.join("README.md"), "# Handoff Lifecycle\n").unwrap();
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "-m", "init"]);

    assert_eq!(run_parley(&repo, &["init"]).0, 0);
    assert_eq!(
        run_parley(
            &repo,
            &[
                "--agent",
                "alice",
                "task",
                "add",
                "--id",
                "T-42",
                "--title",
                "Finish guarded runner",
            ]
        )
        .0,
        0
    );

    // 1. Unknown --task fails with closest-match suggestion.
    let (code, _, err) = run_parley(
        &repo,
        &[
            "--agent",
            "alice",
            "handoff",
            "create",
            "--to",
            "@bob",
            "--task",
            "Finish guarded runner",
            "--summary",
            "Should fail",
        ],
    );
    assert_ne!(code, 0, "expected unknown task error");
    assert!(
        err.contains("T-42"),
        "expected closest task suggestion `T-42`, got: {err}"
    );

    // 2. Missing --to warns in both JSON and text outputs.
    let (code, bcast_out, err) = run_parley(
        &repo,
        &[
            "--format",
            "json",
            "--agent",
            "alice",
            "handoff",
            "create",
            "--summary",
            "Broadcast update",
        ],
    );
    assert_eq!(code, 0, "stderr={err}");
    let bcast_val: Value = serde_json::from_str(&bcast_out).unwrap();
    let bcast_id = bcast_val["id"].as_str().unwrap().to_string();
    assert!(
        !bcast_val["warnings"].as_array().unwrap().is_empty(),
        "expected missing `--to` warning: {bcast_val}"
    );

    // 3. Recipient-scoped supersession: `@bob` stays pending when `@carol` is created.
    assert_eq!(run_parley(&repo, &["--agent", "bob", "join"]).0, 0);
    assert_eq!(run_parley(&repo, &["--agent", "carol", "join"]).0, 0);
    let (code, out_bob, err) = run_parley(
        &repo,
        &[
            "--format",
            "json",
            "--agent",
            "alice",
            "handoff",
            "create",
            "--to",
            "@bob",
            "--task",
            "T-42",
            "--summary",
            "For Bob v1",
        ],
    );
    assert_eq!(code, 0, "stderr={err}");
    let h_bob_v1 = serde_json::from_str::<Value>(&out_bob).unwrap()["id"]
        .as_str()
        .unwrap()
        .to_string();

    let (code, out_carol, err) = run_parley(
        &repo,
        &[
            "--format",
            "json",
            "--agent",
            "alice",
            "handoff",
            "create",
            "--to",
            "@carol",
            "--task",
            "T-42",
            "--summary",
            "For Carol v1",
        ],
    );
    assert_eq!(code, 0, "stderr={err}");
    let h_carol = serde_json::from_str::<Value>(&out_carol).unwrap()["id"]
        .as_str()
        .unwrap()
        .to_string();

    // 4. Amend updates pending handoff for sender and rejects non-sender.
    let (code, _, err) = run_parley(
        &repo,
        &[
            "--agent",
            "bob",
            "handoff",
            "amend",
            &h_bob_v1,
            "--summary",
            "Hijacked",
        ],
    );
    assert_ne!(code, 0, "non-sender amend must fail");
    assert!(err.contains("only the sender"), "got: {err}");

    let (code, amend_out, err) = run_parley(
        &repo,
        &[
            "--format",
            "json",
            "--agent",
            "alice",
            "handoff",
            "amend",
            &h_bob_v1,
            "--summary",
            "For Bob v1 amended",
            "--remaining",
            "Check edge cases",
        ],
    );
    assert_eq!(code, 0, "stderr={err}");
    let amended: Value = serde_json::from_str(&amend_out).unwrap();
    assert_eq!(amended["summary"], "For Bob v1 amended");
    assert_eq!(amended["remaining"][0], "Check edge cases");

    // Same sender + task + recipient supersedes Bob v1 while keeping Carol pending.
    let (code, out_bob2, err) = run_parley(
        &repo,
        &[
            "--format",
            "json",
            "--agent",
            "alice",
            "handoff",
            "create",
            "--to",
            "bob",
            "--task",
            "T-42",
            "--summary",
            "For Bob v2",
        ],
    );
    assert_eq!(code, 0, "stderr={err}");
    let h_bob_v2 = serde_json::from_str::<Value>(&out_bob2).unwrap()["id"]
        .as_str()
        .unwrap()
        .to_string();

    let (_, list_all, _) = run_parley(&repo, &["--format", "json", "handoff", "list", "--all"]);
    let all_rows = serde_json::from_str::<Value>(&list_all).unwrap();
    let find_status = |id: &str| -> String {
        all_rows
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["id"] == id)
            .unwrap()["status"]
            .as_str()
            .unwrap()
            .to_string()
    };
    assert_eq!(find_status(&h_bob_v1), "superseded");
    assert_eq!(find_status(&h_bob_v2), "pending");
    assert_eq!(find_status(&h_carol), "pending");

    // 5. Full brief shows Bob only Bob's + broadcast handoffs, collapsing Carol's to count.
    let (code, bob_brief_out, err) = run_parley(
        &repo,
        &[
            "--format", "json", "--agent", "bob", "brief", "--mode", "full",
        ],
    );
    assert_eq!(code, 0, "stderr={err}");
    let bob_brief: Value = serde_json::from_str(&bob_brief_out).unwrap();
    let bob_handoff_ids: Vec<&str> = bob_brief["pending_handoffs"]
        .as_array()
        .unwrap()
        .iter()
        .map(|h| h["id"].as_str().unwrap())
        .collect();
    assert!(bob_handoff_ids.contains(&h_bob_v2.as_str()));
    assert!(bob_handoff_ids.contains(&bcast_id.as_str()));
    assert!(!bob_handoff_ids.contains(&h_carol.as_str()));
    assert_eq!(bob_brief["other_pending_handoffs"], 1);

    // 6. Unauthorized dismiss rejected; authorized dismiss sets dismissed_by; non-pending accept/dismiss rejected.
    let (code, _, _) = run_parley(
        &repo,
        &["--agent", "carol", "handoff", "dismiss", &h_bob_v2],
    );
    assert_ne!(code, 0, "carol cannot dismiss Bob's handoff");

    let (code, dis_out, err) = run_parley(
        &repo,
        &[
            "--format", "json", "--agent", "bob", "handoff", "dismiss", &h_bob_v2,
        ],
    );
    assert_eq!(code, 0, "stderr={err}");
    let dis_val: Value = serde_json::from_str(&dis_out).unwrap();
    assert_eq!(dis_val["status"], "superseded");
    assert_eq!(dis_val["dismissed_by"], "bob");

    assert_ne!(
        run_parley(&repo, &["--agent", "bob", "handoff", "accept", &h_bob_v2]).0,
        0,
        "dismissed handoff cannot be accepted"
    );
    assert_eq!(
        run_parley(&repo, &["--agent", "carol", "handoff", "accept", &h_carol]).0,
        0
    );
    assert_ne!(
        run_parley(&repo, &["--agent", "carol", "handoff", "accept", &h_carol]).0,
        0,
        "already-accepted handoff cannot be accepted again"
    );
    assert_ne!(
        run_parley(&repo, &["--agent", "carol", "handoff", "dismiss", &h_carol]).0,
        0,
        "already-accepted handoff cannot be dismissed"
    );

    // 7. Short handoff TTL expires pending broadcast handoff.
    std::fs::create_dir_all(repo.join(".parley")).unwrap();
    std::fs::write(
        repo.join(".parley/config.toml"),
        "[leases]\nhandoff_ttl_seconds = 1\n",
    )
    .unwrap();
    std::thread::sleep(std::time::Duration::from_millis(2100));

    let (code, pending_after_ttl, err) =
        run_parley(&repo, &["--format", "json", "handoff", "list"]);
    assert_eq!(code, 0, "stderr={err}");
    assert!(
        serde_json::from_str::<Value>(&pending_after_ttl)
            .unwrap()
            .as_array()
            .unwrap()
            .is_empty(),
        "expected broadcast handoff to expire, got: {pending_after_ttl}"
    );
    let (_, all_after_ttl, _) =
        run_parley(&repo, &["--format", "json", "handoff", "list", "--all"]);
    let expired_row = serde_json::from_str::<Value>(&all_after_ttl)
        .unwrap()
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["id"] == bcast_id)
        .unwrap()
        .clone();
    assert_eq!(expired_row["status"], "expired");
}

#[test]
fn test_non_durable_handoff_preserves_durable_and_emits_superseded_notice() {
    let tmp = TempDir::new().unwrap();
    let repo = tmp.path().join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    git(&repo, &["init", "-b", "main"]);
    git(&repo, &["config", "user.email", "test@example.com"]);
    git(&repo, &["config", "user.name", "Test User"]);
    std::fs::write(repo.join("README.md"), "# Durable Handoffs\n").unwrap();
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "-m", "init"]);

    assert_eq!(run_parley(&repo, &["init"]).0, 0);
    assert_eq!(run_parley(&repo, &["--agent", "bob", "brief"]).0, 0);

    // 1. Create a durable handoff -> @bob.
    let (code, dur_out, err) = run_parley(
        &repo,
        &[
            "--format",
            "json",
            "--agent",
            "alice",
            "handoff",
            "create",
            "--to",
            "@bob",
            "--durable",
            "--summary",
            "Durable milestone baton",
        ],
    );
    assert_eq!(code, 0, "stderr={err}");
    let durable_id = serde_json::from_str::<Value>(&dur_out).unwrap()["id"]
        .as_str()
        .unwrap()
        .to_string();

    // 2. Non-durable handoff to the same recipient must NOT silently supersede the durable handoff.
    let (code, nd_out, err) = run_parley(
        &repo,
        &[
            "--format",
            "json",
            "--agent",
            "alice",
            "handoff",
            "create",
            "--to",
            "@bob",
            "--summary",
            "Quick ephemeral update",
        ],
    );
    assert_eq!(code, 0, "stderr={err}");
    let ephemeral_id = serde_json::from_str::<Value>(&nd_out).unwrap()["id"]
        .as_str()
        .unwrap()
        .to_string();

    let (_, list_out, _) = run_parley(&repo, &["--format", "json", "handoff", "list", "--all"]);
    let rows = serde_json::from_str::<Value>(&list_out).unwrap();
    let dur_status = rows
        .as_array()
        .unwrap()
        .iter()
        .find(|h| h["id"] == durable_id)
        .unwrap()["status"]
        .as_str()
        .unwrap()
        .to_string();
    assert_eq!(dur_status, "pending");

    // 3. Explicit `--supersedes` retires the durable handoff and emits `handoff.superseded`.
    let (code, sup_out, err) = run_parley(
        &repo,
        &[
            "--format",
            "json",
            "--agent",
            "alice",
            "handoff",
            "create",
            "--to",
            "@bob",
            "--supersedes",
            &durable_id,
            "--summary",
            "Replacing durable baton",
        ],
    );
    assert_eq!(code, 0, "stderr={err}");
    let replacement_id = serde_json::from_str::<Value>(&sup_out).unwrap()["id"]
        .as_str()
        .unwrap()
        .to_string();

    let (_, watch_json, _) = run_parley(&repo, &["--format", "json", "watch", "--once"]);
    let watch_val: Value = serde_json::from_str(&watch_json).unwrap();
    assert!(
        watch_val["recent_events"]
            .as_array()
            .unwrap()
            .iter()
            .any(|e| {
                e["type"] == "handoff.superseded"
                    && e["entity_id"] == durable_id
                    && e["payload"]["replaced_by"] == replacement_id
            }),
        "expected handoff.superseded event with replaced_by: {watch_val}"
    );
    assert_ne!(ephemeral_id, replacement_id);

    // 4. Bob's next brief surfaces `superseded_handoffs_for_me` in JSON and Markdown.
    let (code, bob_json, err) = run_parley(
        &repo,
        &[
            "--format", "json", "--agent", "bob", "brief", "--mode", "delta", "--no-ack",
        ],
    );
    assert_eq!(code, 0, "stderr={err}");
    let bob_brief: Value = serde_json::from_str(&bob_json).unwrap();
    assert_eq!(bob_brief["superseded_handoffs_for_me"], 1);

    let (code, bob_md, err) = run_parley(&repo, &["--agent", "bob", "brief", "--mode", "delta"]);
    assert_eq!(code, 0, "stderr={err}");
    assert!(
        bob_md.contains("handoff(s) for you were replaced"),
        "expected replaced handoff notice in Markdown brief:\n{bob_md}"
    );
}

#[test]
fn test_open_questions_tracked_until_answered_or_acked() {
    let dir = TempDir::new().unwrap();
    let repo = init_plain_repo(&dir);

    let (c, _, err) = run_parley(&repo, &["--agent", "coord", "--harness", "codex", "join"]);
    assert_eq!(c, 0, "coord join failed: {err}");
    let (c, _, err) = run_parley(&repo, &["--agent", "worker", "--harness", "claude", "join"]);
    assert_eq!(c, 0, "worker join failed: {err}");

    // Coordinator sends a question and a request message.
    let (c, q1_s, err) = run_parley(
        &repo,
        &[
            "--format",
            "json",
            "--agent",
            "coord",
            "msg",
            "--to",
            "worker",
            "--kind",
            "question",
            "--thread",
            "q-thread",
            "Should we enable strict TLS?",
        ],
    );
    assert_eq!(c, 0, "q1 msg failed: {err}");
    let q1_seq = serde_json::from_str::<Value>(&q1_s).unwrap()["seq"]
        .as_i64()
        .unwrap();

    let (c, q2_s, err) = run_parley(
        &repo,
        &[
            "--format",
            "json",
            "--agent",
            "coord",
            "msg",
            "--to",
            "worker",
            "--kind",
            "request",
            "Please rerun migrations check",
        ],
    );
    assert_eq!(c, 0, "q2 msg failed: {err}");
    let q2_seq = serde_json::from_str::<Value>(&q2_s).unwrap()["seq"]
        .as_i64()
        .unwrap();

    // The first brief carries both once: as unread messages flagged `awaits_reply`, not
    // repeated under open_questions.
    let (c, brief1_s, err) = run_parley(&repo, &["--format", "json", "--agent", "worker", "brief"]);
    assert_eq!(c, 0, "worker brief 1 failed: {err}");
    let brief1: Value = serde_json::from_str(&brief1_s).unwrap();
    let awaiting = brief1["unread_messages"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|m| m["awaits_reply"] == json!(true))
        .count();
    assert_eq!(awaiting, 2, "{brief1_s}");
    assert!(brief1.get("open_questions").is_none(), "{brief1_s}");

    // Subsequent full brief STILL shows both open_questions (no longer unread_messages).
    let (c, brief2_md, err) = run_parley(&repo, &["--agent", "worker", "brief"]);
    assert_eq!(c, 0, "worker brief 2 failed: {err}");
    assert!(
        brief2_md.contains("### Open Questions & Requests")
            && brief2_md.contains("Should we enable strict TLS?")
            && brief2_md.contains("Please rerun migrations check"),
        "expected both open questions in brief2:\n{brief2_md}"
    );

    let (c, watch1_md, err) = run_parley(&repo, &["watch", "--once"]);
    assert_eq!(c, 0, "watch failed: {err}");
    assert!(watch1_md.contains("### Open Questions & Requests"));

    // Worker answers question 1 with `--answers` (inherits thread and closes q1).
    let q1_arg = q1_seq.to_string();
    let (c, ans_s, err) = run_parley(
        &repo,
        &[
            "--format",
            "json",
            "--agent",
            "worker",
            "msg",
            "--to",
            "coord",
            "--answers",
            &q1_arg,
            "Yes, strict TLS is enabled.",
        ],
    );
    assert_eq!(c, 0, "msg --answers failed: {err}");
    let ans: Value = serde_json::from_str(&ans_s).unwrap();
    assert_eq!(ans["thread_id"], "q-thread");

    // Only q2 remains open now.
    let (c, brief3_s, err) = run_parley(&repo, &["--format", "json", "--agent", "worker", "brief"]);
    assert_eq!(c, 0, "worker brief 3 failed: {err}");
    let brief3: Value = serde_json::from_str(&brief3_s).unwrap();
    let open3 = brief3["open_questions"].as_array().unwrap();
    assert_eq!(open3.len(), 1);
    assert_eq!(open3[0]["seq"], q2_seq);

    // Worker structured-acks q2 via `parley ack <seq>`.
    let q2_arg = q2_seq.to_string();
    let (c, ack_s, err) = run_parley(
        &repo,
        &["--format", "json", "--agent", "worker", "ack", &q2_arg],
    );
    assert_eq!(c, 0, "ack failed: {err}");
    let ack: Value = serde_json::from_str(&ack_s).unwrap();
    assert_eq!(ack["acked"][0], q2_seq);

    // Both brief and watch --once now have zero open_questions.
    let (c, brief4_s, err) = run_parley(&repo, &["--format", "json", "--agent", "worker", "brief"]);
    assert_eq!(c, 0, "worker brief 4 failed: {err}");
    let brief4: Value = serde_json::from_str(&brief4_s).unwrap();
    assert!(brief4.get("open_questions").is_none());

    let (c, watch2_md, err) = run_parley(&repo, &["watch", "--once"]);
    assert_eq!(c, 0, "watch 2 failed: {err}");
    assert!(!watch2_md.contains("### Open Questions & Requests"));
}

#[test]
fn test_fresh_agent_broadcast_cap_newest_first_and_direct_fifo() {
    let dir = TempDir::new().unwrap();
    let repo_pb = init_plain_repo(&dir);
    let repo = repo_pb.as_path();

    // 1. Coordinator posts 50 #all broadcasts plus one direct @new-agent message early on.
    assert_eq!(run_parley(repo, &["--agent", "coord", "join"]).0, 0);
    for i in 1..=25 {
        let body = format!("BROADCAST_{i:02}");
        assert_eq!(
            run_parley(repo, &["--agent", "coord", "msg", "--to", "#all", &body]).0,
            0
        );
    }
    assert_eq!(
        run_parley(
            repo,
            &[
                "--agent",
                "coord",
                "msg",
                "--allow-unknown-recipient",
                "--to",
                "@new-agent",
                "DIRECT_FOR_NEW_AGENT",
            ]
        )
        .0,
        0
    );
    for i in 26..=50 {
        let body = format!("BROADCAST_{i:02}");
        assert_eq!(
            run_parley(repo, &["--agent", "coord", "msg", "--to", "#all", &body]).0,
            0
        );
    }
    assert_eq!(run_parley(repo, &["--agent", "coord", "leave"]).0, 0);

    // 2. Check Markdown output (with --no-ack so cursor stays fresh) shows omitted older count.
    let (c, md_out, err) = run_parley(repo, &["--agent", "new-agent", "brief", "--no-ack"]);
    assert_eq!(c, 0, "brief --no-ack failed: {err}");
    assert!(
        md_out.contains("47 older broadcast(s) omitted; run `parley wait --since-seq 0 --timeout 1` to read them"),
        "expected older broadcasts omitted note in markdown: {md_out}"
    );

    // 3. Brand-new agent joins via brief: gets direct @new-agent message AND only newest 3 broadcasts (48..=50).
    let (c, b1_s, err) = run_parley(repo, &["--format", "json", "--agent", "new-agent", "brief"]);
    assert_eq!(c, 0, "new-agent brief failed: {err}");
    let b1: Value = serde_json::from_str(&b1_s).unwrap();
    assert_eq!(b1["omitted"]["older_broadcasts"], 47, "{b1}");
    let bodies: Vec<String> = b1["unread_messages"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| m["body"].as_str().unwrap().to_string())
        .collect();
    assert!(
        bodies.contains(&"DIRECT_FOR_NEW_AGENT".to_string()),
        "expected direct message delivered FIFO: {bodies:?}"
    );
    assert!(bodies.contains(&"BROADCAST_48".to_string()), "{bodies:?}");
    assert!(bodies.contains(&"BROADCAST_49".to_string()), "{bodies:?}");
    assert!(bodies.contains(&"BROADCAST_50".to_string()), "{bodies:?}");
    assert!(!bodies.contains(&"BROADCAST_01".to_string()), "{bodies:?}");

    // 4. Subsequent delta brief returns no_change: true (cursor moved to latest_seq, not stuck at 1).
    let (c, b2_s, err) = run_parley(
        repo,
        &[
            "--format",
            "json",
            "--agent",
            "new-agent",
            "brief",
            "--mode",
            "delta",
        ],
    );
    assert_eq!(c, 0, "new-agent second delta brief failed: {err}");
    let b2: Value = serde_json::from_str(&b2_s).unwrap();
    assert_eq!(b2["no_change"], true, "expected no_change: {b2}");

    // 5. Configurable [brief] initial_broadcast_limit = 0 skips all 50 historical broadcasts on first join.
    std::fs::create_dir_all(repo.join(".parley")).unwrap();
    std::fs::write(
        repo.join(".parley").join("config.toml"),
        "[brief]\ninitial_broadcast_limit = 0\ninitial_broadcast_hours = 24\n",
    )
    .unwrap();
    let (c, zero_s, err) = run_parley(
        repo,
        &["--format", "json", "--agent", "zero-agent", "brief"],
    );
    assert_eq!(c, 0, "zero-agent brief failed: {err}");
    let zero: Value = serde_json::from_str(&zero_s).unwrap();
    assert_eq!(zero["omitted"]["older_broadcasts"], 50, "{zero}");
    assert!(
        zero["unread_messages"].as_array().unwrap().is_empty(),
        "expected 0 historical broadcasts with initial_broadcast_limit=0: {zero}"
    );
}

/// A delta brief carries what changed. Pins and the shared-worktree notice are shown once
/// per session, and a direct message is never pushed to the next call by fixed sections.
#[test]
fn test_delta_brief_skips_unchanged_pins_and_never_defers_direct_messages() {
    let tmp = TempDir::new().unwrap();
    let repo = init_plain_repo(&tmp);
    let (code, _, err) = run_parley(&repo, &["enable"]);
    assert_eq!(code, 0, "enable: {err}");

    let pin = |key: &str, text: &str| {
        let (code, _, err) = run_parley(&repo, &["--agent", "peer", "fact", key, text, "--pinned"]);
        assert_eq!(code, 0, "fact: {err}");
    };
    let brief = |mode: &str| {
        let (code, out, err) = run_parley(&repo, &["--agent", "me", "brief", "--mode", mode]);
        assert_eq!(code, 0, "brief: {err}");
        out
    };
    let long = "x".repeat(260);
    pin(
        "rule.one",
        &format!("never touch the release branch {long}"),
    );
    pin("rule.two", &format!("always run the gate first {long}"));

    let full = brief("full");
    assert!(
        full.contains("rule.one") && full.contains("rule.two"),
        "{full}"
    );

    // Two direct messages that together exceed the 300-token delta budget once the
    // pins are counted. Both must arrive in one delta, and the pins must not repeat.
    peer_msg(&repo, &["--to", "me", &format!("first question {long}")]);
    peer_msg(&repo, &["--to", "me", &format!("second question {long}")]);
    let delta = brief("delta");
    assert!(
        delta.contains("first question") && delta.contains("second question"),
        "both direct messages in one delta:\n{delta}"
    );
    assert!(!delta.contains("rule.one"), "pins not repeated:\n{delta}");
    assert!(
        delta.contains("2 pinned invariant(s) unchanged"),
        "a one-line reminder stays:\n{delta}"
    );
    assert!(!delta.contains("unread remaining"), "{delta}");

    // A new pin brings the section back once.
    pin("rule.three", "tag before deploying");
    let delta = brief("delta");
    assert!(
        delta.contains("rule.three") && delta.contains("rule.one"),
        "changed pin set is shown in full:\n{delta}"
    );
    peer_msg(&repo, &["--to", "me", "third question"]);
    let delta = brief("delta");
    assert!(
        !delta.contains("rule.three"),
        "and then not again:\n{delta}"
    );

    // A full brief always carries them.
    assert!(brief("full").contains("rule.three"));
}

/// A decision recorded while another agent works reaches that agent's next delta brief:
/// once, not its author, and with the current text when it was replaced.
#[test]
fn test_delta_brief_lists_new_facts_once() {
    let tmp = TempDir::new().unwrap();
    let repo = init_plain_repo(&tmp);
    let run = |agent: &str, rest: &[&str]| {
        let mut args = vec!["--agent", agent];
        args.extend_from_slice(rest);
        let (code, out, err) = run_parley(&repo, &args);
        assert_eq!(code, 0, "{agent} {rest:?}: {err}");
        out
    };
    let delta = |agent: &str| run(agent, &["brief", "--mode", "delta"]);
    assert_eq!(run_parley(&repo, &["enable"]).0, 0);
    run("ann", &["fact", "old.rule", "known before ben came"]);
    run("ann", &["brief"]);
    assert!(run("ben", &["brief"]).contains("old.rule"));

    run("ann", &["fact", "api.dates", "ISO dates"]);
    let peek = run("ben", &["brief", "--mode", "delta", "--no-ack"]);
    assert!(peek.contains("api.dates"), "{peek}");
    let first = delta("ben");
    assert!(
        first.contains("### New Facts") && first.contains("`api.dates`: ISO dates"),
        "the new fact arrives:\n{first}"
    );
    assert!(!first.contains("old.rule"), "old ones stay out:\n{first}");
    assert!(delta("ben").contains("no change"), "and only once");
    let author = delta("ann");
    assert!(
        !author.contains("api.dates"),
        "not to its author:\n{author}"
    );

    // Replaced twice: only the text that holds now.
    run("ann", &["fact", "api.dates", "Unix seconds"]);
    run("ann", &["fact", "api.dates", "ISO dates with a zone"]);
    let replaced = delta("ben");
    assert!(replaced.contains("ISO dates with a zone"), "{replaced}");
    assert!(!replaced.contains("Unix seconds"), "{replaced}");

    // What a full brief showed isn't news any more.
    run("ann", &["fact", "api.ids", "ULIDs"]);
    assert!(run("ben", &["brief"]).contains("api.ids"));
    assert!(delta("ben").contains("no change"));

    // An agent can ask again for everything since an earlier point.
    let again = run("ben", &["brief", "--mode", "delta", "--since-seq", "1"]);
    assert!(again.contains("api.ids"), "{again}");
}

/// Facts that don't fit come with the following delta briefs: none is lost, none repeats,
/// and a very long one is cut instead of holding up the others.
#[test]
fn test_new_facts_that_do_not_fit_come_with_the_next_delta() {
    let tmp = TempDir::new().unwrap();
    let repo = init_plain_repo(&tmp);
    let brief = |args: &[&str]| -> Value {
        let mut full = vec!["--format", "json", "--agent", "ben", "brief"];
        full.extend_from_slice(args);
        let (code, out, err) = run_parley(&repo, &full);
        assert_eq!(code, 0, "{args:?}: {err}");
        serde_json::from_str(&out).unwrap()
    };
    let keys = |b: &Value| -> Vec<String> {
        b["facts"]
            .as_array()
            .unwrap()
            .iter()
            .map(|f| f["key"].as_str().unwrap().to_string())
            .collect()
    };
    let fact = |key: &str, text: &str| {
        let (code, _, err) = run_parley(&repo, &["--agent", "ann", "fact", key, text]);
        assert_eq!(code, 0, "{key}: {err}");
    };
    assert_eq!(run_parley(&repo, &["enable"]).0, 0);
    brief(&[]);

    fact("long.spec", &"s".repeat(4000));
    for i in 0..6 {
        fact(&format!("rule.{i}"), &"r".repeat(300));
    }
    let mut seen = Vec::new();
    for _ in 0..12 {
        let b = brief(&["--mode", "delta"]);
        if b["no_change"] == true {
            break;
        }
        assert!(!keys(&b).is_empty(), "every delta gets further: {b}");
        for f in b["facts"].as_array().unwrap() {
            let text = f["statement"].as_str().unwrap();
            assert!(text.chars().count() < 500, "cut: {}", text.len());
            if f["key"] == "long.spec" {
                assert!(text.contains("parley status"), "{text}");
            }
        }
        let left = 7 - seen.len() - keys(&b).len();
        assert_eq!(b["omitted"]["facts"].as_u64().unwrap_or(0), left as u64);
        seen.extend(keys(&b));
    }
    assert_eq!(
        seen,
        [
            "long.spec",
            "rule.0",
            "rule.1",
            "rule.2",
            "rule.3",
            "rule.4",
            "rule.5"
        ],
        "each once, oldest first"
    );

    // A message left unread holds the read position back. The fact still comes only once.
    fact("with.messages", "short");
    for _ in 0..3 {
        peer_msg(&repo, &["--to", "#all", &"m".repeat(700)]);
    }
    let mut times = 0;
    let mut rounds = 0;
    loop {
        let b = brief(&["--mode", "delta"]);
        if b["no_change"] == true {
            break;
        }
        times += keys(&b).iter().filter(|k| *k == "with.messages").count();
        rounds += 1;
        assert!(rounds < 10, "{b}");
    }
    assert!(rounds > 1, "the messages needed more than one brief");
    assert_eq!(times, 1);

    // A full brief without room for a new fact leaves it to the next delta as well.
    fact("after.full", "short");
    let b = brief(&["--max-tokens", "10"]);
    assert!(keys(&b).is_empty(), "{b}");
    assert_eq!(keys(&brief(&["--mode", "delta"])), ["after.full"]);
    assert_eq!(brief(&["--mode", "delta"])["no_change"], true);
}

/// Decisions that arrive as committed files are new to a working agent, whatever their
/// date, and MCP answers like the command line.
#[test]
fn test_delta_brief_lists_new_facts_from_files_and_over_mcp() {
    let tmp = TempDir::new().unwrap();
    let repo = init_plain_repo(&tmp);
    assert_eq!(run_parley(&repo, &["enable"]).0, 0);
    assert_eq!(run_parley(&repo, &["--agent", "ben", "brief"]).0, 0);
    let dir = repo.join(".parley/decisions");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("db-engine.md"),
        "---\nid: D-1\nkey: db.engine\nauthor: ann\ncreated_at: 2020-01-01T00:00:00Z\n---\nSQLite only\n",
    )
    .unwrap();

    let call = |id, format: &str| {
        mcp_call(
            id,
            "parley_brief",
            json!({ "agent_id": "ben", "mode": "delta", "format": format }),
        )
    };
    let answers = mcp_session(&repo, &["mcp"], &[call(2, "json"), call(3, "text")]);
    let first = mcp_json(&answers[0]);
    assert_eq!(first["facts"][0]["key"], "db.engine", "{first}");
    assert_ne!(first["no_change"], true, "{first}");
    assert!(
        mcp_text(&answers[1]).contains("no change"),
        "{}",
        mcp_text(&answers[1])
    );
}

/// A proposal reaches a voter once per brief, with its text, and stops being an open
/// question as soon as the voter has voted.
#[test]
fn test_proposal_text_reaches_voter_once_and_closes_with_the_vote() {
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
    run("me", &["brief"]);
    run(
        "peer",
        &[
            "propose",
            "create",
            "--title",
            "Document every helper script",
            "--body",
            "Scripts nobody documents are invisible to the next agent.",
        ],
    );

    // Delta: the announcement is the carrier, and it is not dropped as an old broadcast.
    let delta = run("me", &["brief", "--mode", "delta"]);
    assert_eq!(
        delta.matches("invisible to the next agent").count(),
        1,
        "proposal text once in a delta:\n{delta}"
    );

    // Full: the proposal section carries the text; the announcement is not repeated.
    let full = run("me", &["brief"]);
    assert!(full.contains("Your vote is pending"), "{full}");
    assert_eq!(
        full.matches("invisible to the next agent").count(),
        1,
        "proposal text once in a full brief:\n{full}"
    );

    // The inbox hint names the proposal and says how to vote.
    let stop = json!({ "hook_event_name": "Stop", "stop_hook_active": true });
    let (_, out, _) = run_hook_with_payload(
        &repo,
        &["--agent", "me", "--harness", "claude-code", "hook", "stop"],
        &stop,
    );
    assert!(
        out.contains("awaiting your vote: ") && out.contains("parley_propose(action='vote'"),
        "hint names the proposal and the next step: {out}"
    );

    let st = status_json(&repo);
    let pid = st["proposals"][0]["id"].as_str().unwrap().to_string();
    run("me", &["propose", "vote", &pid, "--stance", "agree"]);
    let full = run("me", &["brief"]);
    assert!(
        !full.contains("Your vote is pending") && !full.contains("Open Questions"),
        "nothing left to answer after voting:\n{full}"
    );
}

/// Everyday vote words map onto the three stances, and a proposal that runs out of
/// rounds escalates without counting a round past its limit.
#[test]
fn test_vote_accepts_everyday_stance_words_and_caps_the_round() {
    let tmp = TempDir::new().unwrap();
    let repo = init_plain_repo(&tmp);
    let (code, _, err) = run_parley(&repo, &["enable"]);
    assert_eq!(code, 0, "enable: {err}");
    let (code, _, err) = run_parley(
        &repo,
        &[
            "--agent",
            "a",
            "propose",
            "create",
            "--title",
            "Use tabs",
            "--body",
            "Tabs everywhere.",
            "--max-rounds",
            "1",
        ],
    );
    assert_eq!(code, 0, "create: {err}");
    let pid = status_json(&repo)["proposals"][0]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let (code, out, err) = run_parley(
        &repo,
        &[
            "--agent", "b", "propose", "vote", &pid, "--stance", "disagree",
        ],
    );
    assert_eq!(code, 0, "`disagree` is read as `object`: {err}");
    assert!(
        out.contains("[needs_human]") && out.contains("round 1/1"),
        "escalates at the last round without counting past it: {out}"
    );
    let st = status_json(&repo);
    let votes = st["proposals"][0]["votes"].as_array().unwrap();
    assert!(
        votes
            .iter()
            .any(|v| v["agent_id"] == "b" && v["stance"] == "object"),
        "{votes:?}"
    );
}

/// A proposal waiting for the caller's vote is never dropped for budget: its
/// announcement is folded into it, so it is the only place the agent can read it.
#[test]
fn test_tight_budget_brief_still_lists_a_proposal_awaiting_the_callers_vote() {
    let tmp = TempDir::new().unwrap();
    let repo = init_plain_repo(&tmp);
    let (code, _, err) = run_parley(&repo, &["enable"]);
    assert_eq!(code, 0, "enable: {err}");
    let (code, _, err) = run_parley(
        &repo,
        &[
            "--agent",
            "peer",
            "propose",
            "create",
            "--title",
            "Document every helper script",
            "--body",
            "Scripts nobody documents are invisible to the next agent.",
        ],
    );
    assert_eq!(code, 0, "create: {err}");
    let (code, brief, err) = run_parley(
        &repo,
        &["--agent", "me", "brief", "--max-tokens", "40", "--ack"],
    );
    assert_eq!(code, 0, "brief: {err}");
    assert_eq!(
        brief.matches("invisible to the next agent").count(),
        1,
        "the proposal text survives a budget too small for it:\n{brief}"
    );
}

#[test]
fn test_recipient_validation_handoff_at_strip_placeholders_lease_expiry_and_orphans() {
    let tmp = TempDir::new().unwrap();
    let repo = init_plain_repo(&tmp);

    assert_eq!(run_parley(&repo, &["--agent", "alice", "join"]).0, 0);
    assert_eq!(run_parley(&repo, &["--agent", "coord", "join"]).0, 0);

    // 1. Handoff `--to @coord` strips leading `@` canonically and delivers in `coord`'s brief.
    let (code, h_out, err) = run_parley(
        &repo,
        &[
            "--format",
            "json",
            "--agent",
            "alice",
            "handoff",
            "create",
            "--to",
            "@coord",
            "--summary",
            "Normalized @coord handoff",
        ],
    );
    assert_eq!(code, 0, "stderr={err}");
    let h_val: Value = serde_json::from_str(&h_out).unwrap();
    assert_eq!(h_val["to"], "coord");
    assert!(h_val.get("warnings").is_none() || h_val["warnings"].as_array().unwrap().is_empty());

    let (code, coord_brief, err) =
        run_parley(&repo, &["--format", "json", "--agent", "coord", "brief"]);
    assert_eq!(code, 0, "stderr={err}");
    let coord_val: Value = serde_json::from_str(&coord_brief).unwrap();
    assert!(
        coord_val["pending_handoffs"]
            .as_array()
            .unwrap()
            .iter()
            .any(|h| h["summary"] == "Normalized @coord handoff"),
        "{coord_val}"
    );

    // 2. Placeholder / path-like / empty recipient IDs are hard-rejected even with `--allow-unknown-recipient`.
    for bad in ["/root", "", "@", "foo/bar", "bad agent"] {
        let (code, _, err) = run_parley(
            &repo,
            &[
                "--agent",
                "alice",
                "msg",
                "--allow-unknown-recipient",
                "--to",
                bad,
                "Should reject",
            ],
        );
        assert_ne!(code, 0, "bad recipient {bad:?} should fail");
        assert!(
            err.contains("cannot be empty") || err.contains("placeholder or path-like"),
            "bad recipient {bad:?} err={err}"
        );

        let (code, _, err) = run_parley(
            &repo,
            &[
                "--agent",
                "alice",
                "handoff",
                "create",
                "--allow-unknown-recipient",
                "--to",
                bad,
                "--summary",
                "Should reject",
            ],
        );
        assert_ne!(code, 0, "bad handoff recipient {bad:?} should fail: {err}");
    }

    // 3. Unknown recipient fails on both `msg` and `handoff` with closest-ID suggestion.
    let (code, _, err) = run_parley(
        &repo,
        &["--agent", "alice", "msg", "--to", "cooord", "Typo ping"],
    );
    assert_ne!(code, 0);
    assert!(err.contains("unknown recipient `cooord`"), "err={err}");
    assert!(err.contains("`coord`"), "expected closest-ID hint: {err}");
    assert!(err.contains("--allow-unknown-recipient"), "err={err}");

    let (code, _, err) = run_parley(
        &repo,
        &[
            "--agent",
            "alice",
            "handoff",
            "create",
            "--to",
            "cooord",
            "--summary",
            "Typo handoff",
        ],
    );
    assert_ne!(code, 0);
    assert!(err.contains("unknown recipient `cooord`"), "err={err}");
    assert!(err.contains("`coord`"), "expected closest-ID hint: {err}");

    // 4. `--allow-unknown-recipient` succeeds on both `msg` and `handoff`, emitting a warning
    //    and surfacing orphan pending handoffs in `doctor` and full `brief`.
    let (code, orphan_out, err) = run_parley(
        &repo,
        &[
            "--format",
            "json",
            "--agent",
            "alice",
            "handoff",
            "create",
            "--allow-unknown-recipient",
            "--to",
            "@planned-worker",
            "--summary",
            "Future worker handoff",
        ],
    );
    assert_eq!(code, 0, "stderr={err}");
    let orphan_val: Value = serde_json::from_str(&orphan_out).unwrap();
    let orphan_id = orphan_val["id"].as_str().unwrap().to_string();
    assert_eq!(orphan_val["to"], "planned-worker");
    assert!(
        orphan_val["warnings"]
            .as_array()
            .unwrap()
            .iter()
            .any(|w| w.as_str().unwrap().contains("@planned-worker")),
        "{orphan_val}"
    );

    let (code, doc_out, err) = run_parley(&repo, &["--format", "json", "doctor"]);
    assert_eq!(code, 0, "stderr={err}");
    let doc_val: Value = serde_json::from_str(&doc_out).unwrap();
    assert!(
        doc_val["orphan_pending_handoffs"]
            .as_array()
            .unwrap()
            .iter()
            .any(|h| h["id"] == orphan_id && h["to"] == "planned-worker"),
        "{doc_val}"
    );

    let (code, doc_md, err) = run_parley(&repo, &["doctor"]);
    assert_eq!(code, 0, "stderr={err}");
    assert!(doc_md.contains("orphan pending handoff"), "{doc_md}");
    assert!(doc_md.contains("planned-worker"), "{doc_md}");

    let (code, full_brief, err) = run_parley(
        &repo,
        &[
            "--format", "json", "--agent", "coord", "brief", "--mode", "full",
        ],
    );
    assert_eq!(code, 0, "stderr={err}");
    let full_val: Value = serde_json::from_str(&full_brief).unwrap();
    assert!(
        full_val["reality_warnings"]
            .as_array()
            .unwrap()
            .iter()
            .any(|w| w["kind"] == "orphan_handoffs"),
        "{full_val}"
    );

    // 5. Expired lease (`lease_expires_at < now`, before sweep runs) emits a recipient warning.
    assert_eq!(run_parley(&repo, &["--agent", "stale-peer", "join"]).0, 0);
    let db_path = repo.join(".git/parley/state.db");
    let conn = rusqlite::Connection::open(&db_path).unwrap();
    conn.execute(
        "UPDATE sessions SET status = 'active', lease_expires_at = '2020-01-01T00:00:00Z' WHERE agent_id = 'stale-peer'",
        [],
    )
    .unwrap();
    drop(conn);

    let (code, expired_msg_out, err) = run_parley(
        &repo,
        &[
            "--format",
            "json",
            "--agent",
            "alice",
            "msg",
            "--to",
            "stale-peer",
            "Are you still alive?",
        ],
    );
    assert_eq!(code, 0, "stderr={err}");
    let expired_msg_val: Value = serde_json::from_str(&expired_msg_out).unwrap();
    assert!(
        expired_msg_val["warnings"]
            .as_array()
            .unwrap()
            .iter()
            .any(|w| w.as_str().unwrap().contains("lease has expired")),
        "{expired_msg_val}"
    );

    // 6. MCP `parley_message` and `parley_handoff` reject unknown recipients unless
    //    `allow_unknown_recipient: true` is passed, and surface warnings in compact text.
    let resps = mcp_session(
        &repo,
        &["--agent", "alice", "mcp"],
        &[
            mcp_call(
                1,
                "parley_message",
                json!({ "to": ["@unknown-mcp"], "body": "blocked by default" }),
            ),
            mcp_call(
                2,
                "parley_handoff",
                json!({ "action": "create", "to": "@unknown-mcp", "summary": "blocked" }),
            ),
            mcp_call(
                3,
                "parley_handoff",
                json!({
                    "action": "create",
                    "to": "@unknown-mcp",
                    "summary": "allowed via flag",
                    "allow_unknown_recipient": true
                }),
            ),
        ],
    );
    assert_eq!(resps[0]["result"]["isError"], true, "{}", resps[0]);
    assert!(
        mcp_text(&resps[0]).contains("unknown recipient `unknown-mcp`"),
        "{}",
        resps[0]
    );
    assert_eq!(resps[1]["result"]["isError"], true, "{}", resps[1]);
    assert!(
        mcp_text(&resps[1]).contains("unknown recipient `unknown-mcp`"),
        "{}",
        resps[1]
    );
    let ok_text = mcp_text(&resps[2]);
    assert!(ok_text.contains("ok handoff"), "{ok_text}");
    assert!(ok_text.contains("warn:"), "{ok_text}");
    assert!(ok_text.contains("@unknown-mcp"), "{ok_text}");
}

fn join_all(repo: &std::path::Path, agents: &[&str]) {
    for a in agents {
        let (code, _, err) = run_parley(repo, &["--agent", a, "join"]);
        assert_eq!(code, 0, "{a} join: {err}");
    }
}

/// Sends a message and returns it as stored.
fn send(repo: &std::path::Path, agent: &str, args: &[&str]) -> Value {
    let mut full = vec!["--format", "json", "--agent", agent, "msg"];
    full.extend_from_slice(args);
    let (code, out, err) = run_parley(repo, &full);
    assert_eq!(code, 0, "{agent} msg {args:?}: {err}");
    serde_json::from_str(&out).unwrap()
}

/// `@name` at the start of a message addresses that agent, the way the README writes it.
#[test]
fn test_leading_names_address_the_agents_named() {
    let tmp = TempDir::new().unwrap();
    let repo = init_plain_repo(&tmp);
    join_all(&repo, &["alice", "bob", "carol"]);

    let quoted = send(&repo, "alice", &["@bob please check src/a.rs"]);
    assert_eq!(quoted["to"], json!(["@bob"]));
    assert_eq!(quoted["body"], "@bob please check src/a.rs");
    let own_arg = send(
        &repo,
        "alice",
        &["@bob", "--kind", "question", "Keep the 15m TTL?"],
    );
    assert_eq!(own_arg["to"], json!(["@bob"]));
    for two in ["@bob, @carol: rebase", "@bob,@carol rebase"] {
        assert_eq!(
            send(&repo, "alice", &[two])["to"],
            json!(["@bob", "@carol"])
        );
    }

    // An explicit recipient wins, and only names at the start count.
    let explicit = send(&repo, "alice", &["--to", "#all", "@bob found the bug"]);
    assert_eq!(explicit["to"], json!(["#all"]));
    let later = send(&repo, "alice", &["thanks to @bob this is fixed"]);
    assert_eq!(later["to"], json!(["#all"]));
    let all = send(&repo, "alice", &["@all freeze at noon"]);
    assert_eq!(all["to"], json!(["#all"]));

    // A name nobody has is refused, with the way to send it to everyone.
    let (code, _, err) = run_parley(&repo, &["--agent", "alice", "msg", "@nobodyhere hello"]);
    assert_eq!(code, 2, "{err}");
    assert!(err.contains("unknown recipient `nobodyhere`"), "{err}");
    assert!(err.contains("--to \"#all\""), "{err}");

    let (_, carol, _) = run_parley(
        &repo,
        &["--agent", "carol", "brief", "--max-tokens", "4000"],
    );
    assert!(!carol.contains("please check src/a.rs"), "{carol}");
    assert!(!carol.contains("Keep the 15m TTL"), "{carol}");
    let (_, bob, _) = run_parley(&repo, &["--agent", "bob", "brief", "--max-tokens", "4000"]);
    assert!(bob.contains("please check src/a.rs"), "{bob}");
}

/// A reply without a named recipient goes to the author of the message it answers.
#[test]
fn test_replies_go_to_the_author_being_answered() {
    let tmp = TempDir::new().unwrap();
    let repo = init_plain_repo(&tmp);
    join_all(&repo, &["alice", "bob", "carol"]);

    let q = send(
        &repo,
        "alice",
        &["--to", "#all", "--kind", "question", "who?"],
    );
    let seq = q["seq"].to_string();
    for flag in ["--reply-to", "--answers"] {
        let reply = send(&repo, "bob", &[flag, &seq, "me"]);
        assert_eq!(reply["to"], json!(["@alice"]), "{flag}");
    }
    let named = send(&repo, "bob", &["--reply-to", &seq, "@carol can you?"]);
    assert_eq!(named["to"], json!(["@carol"]));
    let explicit = send(&repo, "bob", &["--to", "#all", "--reply-to", &seq, "me"]);
    assert_eq!(explicit["to"], json!(["#all"]));

    // Following up on your own message reaches the agents it went to.
    let own = send(&repo, "alice", &["--to", "@bob", "first half"]);
    let own_seq = own["seq"].to_string();
    let follow_up = send(&repo, "alice", &["--reply-to", &own_seq, "second half"]);
    assert_eq!(follow_up["to"], json!(["@bob"]));

    // A notice from parley itself has no author to answer.
    let slot = ["claim", "resource:gpu", "--capacity", "1"];
    run_parley(&repo, &[&["--agent", "bob"], &slot[..]].concat());
    run_parley(&repo, &[&["--agent", "alice"], &slot[..]].concat());
    let (code, _, err) = run_parley(&repo, &["--agent", "bob", "release", "resource:gpu"]);
    assert_eq!(code, 0, "{err}");
    let (_, brief, _) = run_parley(
        &repo,
        &[
            "--format",
            "json",
            "--agent",
            "alice",
            "brief",
            "--max-tokens",
            "4000",
        ],
    );
    let brief: Value = serde_json::from_str(&brief).unwrap();
    let notice = brief["unread_messages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["from"] == "system")
        .unwrap_or_else(|| panic!("system notice expected: {brief}"));
    let notice_seq = notice["seq"].to_string();
    let answer = send(&repo, "alice", &["--reply-to", &notice_seq, "still mine"]);
    assert_eq!(answer["to"], json!(["#all"]));
}

/// Messages to everyone that do not fit into a brief stay unread and come next, in order.
#[test]
fn test_broadcasts_that_do_not_fit_are_delivered_later() {
    let tmp = TempDir::new().unwrap();
    let repo = init_plain_repo(&tmp);
    join_all(&repo, &["peer"]);
    assert_eq!(run_parley(&repo, &["--agent", "me", "brief"]).0, 0);
    let long = "interface note about the shared contract ".repeat(6);
    for i in 1..=8 {
        send(
            &repo,
            "peer",
            &["--to", "#all", &format!("BCAST-{i} {long}")],
        );
    }
    send(&repo, "me", &["--to", "@peer", "reading"]);

    let mut seen: Vec<String> = Vec::new();
    let mut cursor = 0;
    for round in 0..12 {
        let (code, out, err) = run_parley(
            &repo,
            &[
                "--format", "json", "--agent", "me", "brief", "--mode", "delta",
            ],
        );
        assert_eq!(code, 0, "{err}");
        let b: Value = serde_json::from_str(&out).unwrap();
        assert!(!out.contains("stale_cursor"), "round {round}: {b}");
        assert!(b["omitted"].get("older_broadcasts").is_none(), "{b}");
        let next = b["next_cursor"].as_i64().unwrap();
        assert!(next >= cursor, "{b}");
        cursor = next;
        let bodies = b["unread_messages"].as_array().cloned().unwrap_or_default();
        seen.extend(bodies.iter().map(|m| {
            let body = m["body"].as_str().unwrap();
            body.split(' ').next().unwrap().to_string()
        }));
        if round == 0 {
            assert!(seen.len() < 8, "the budget must be short: {b}");
            assert_eq!(
                b["unread_remaining"].as_u64().unwrap() as usize,
                8 - seen.len(),
                "{b}"
            );
            // A newer direct message does not make the waiting ones count as read.
            send(&repo, "peer", &["--to", "@me", "DIRECT now"]);
        }
        if b["unread_remaining"] == 0 {
            break;
        }
    }
    let broadcasts: Vec<&String> = seen.iter().filter(|s| s.starts_with("BCAST")).collect();
    let expected: Vec<String> = (1..=8).map(|i| format!("BCAST-{i}")).collect();
    assert_eq!(broadcasts, expected.iter().collect::<Vec<_>>());
    assert_eq!(seen.iter().filter(|s| *s == "DIRECT").count(), 1);
}

/// A newly joined agent gets the newest few; the ones that did not fit still come later.
#[test]
fn test_first_brief_keeps_recent_broadcasts_that_do_not_fit() {
    let tmp = TempDir::new().unwrap();
    let repo = init_plain_repo(&tmp);
    let long = "interface note about the shared contract ".repeat(6);
    for i in 1..=5 {
        send(&repo, "peer", &["--to", "#all", &format!("B{i} {long}")]);
    }
    let mut seen = Vec::new();
    for _ in 0..5 {
        let (code, out, err) = run_parley(
            &repo,
            &[
                "--format",
                "json",
                "--agent",
                "new",
                "brief",
                "--max-tokens",
                "120",
            ],
        );
        assert_eq!(code, 0, "{err}");
        let b: Value = serde_json::from_str(&out).unwrap();
        for m in b["unread_messages"].as_array().unwrap() {
            seen.push(m["body"].as_str().unwrap()[..2].to_string());
        }
        // Later news is not subject to the limit for newly joined agents.
        if seen.len() == 1 {
            send(&repo, "peer", &["--to", "#all", "B6 later"]);
        }
    }
    assert_eq!(seen, ["B3", "B4", "B5", "B6"]);
}

/// The exit code of a handoff's test command is what the sender reported, or nothing.
#[test]
fn test_handoff_without_exit_code_is_not_a_pass() {
    let tmp = TempDir::new().unwrap();
    let repo = init_plain_repo(&tmp);
    let handoff = |args: &[&str]| -> Value {
        let mut full = vec!["--format", "json", "--agent", "alice", "handoff"];
        full.extend_from_slice(args);
        let (code, out, err) = run_parley(&repo, &full);
        assert_eq!(code, 0, "{args:?}: {err}");
        serde_json::from_str(&out).unwrap()
    };
    let cmd = ["--verified-cmd", "cargo test"];

    let mut args = vec!["create", "--summary", "s", "--durable"];
    args.extend(cmd);
    let h = handoff(&args);
    assert_eq!(h["verified"][0]["command"], "cargo test");
    assert_eq!(h["verified"][0].get("exit_code"), Some(&Value::Null), "{h}");

    let id = h["id"].as_str().unwrap().to_string();
    let mut args = vec!["amend", &id, "--verified-exit", "1"];
    args.extend(cmd);
    assert_eq!(handoff(&args)["verified"][0]["exit_code"], 1);
    let mut args = vec!["amend", id.as_str()];
    args.extend(cmd);
    assert!(handoff(&args)["verified"][0]["exit_code"].is_null());

    // An exit code that belongs to no command would be lost.
    let (code, _, err) = run_parley(
        &repo,
        &[
            "handoff",
            "create",
            "--summary",
            "s",
            "--verified-exit",
            "1",
        ],
    );
    assert_eq!(code, 2, "{err}");

    // Shared files, with and without the field, are read as they were written.
    let path = std::path::PathBuf::from(h["durable_path"].as_str().unwrap());
    let path = if path.is_absolute() {
        path
    } else {
        repo.join(path)
    };
    let text = std::fs::read_to_string(&path).unwrap();
    assert!(text.contains("exit_code: null"), "{text}");
    for (written, expected) in [("exit_code: 0", json!(0)), ("commit: abc", Value::Null)] {
        let tmp2 = TempDir::new().unwrap();
        let clone = init_plain_repo(&tmp2);
        let dir = clone.join(".parley/handoffs");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join(path.file_name().unwrap()),
            text.replace("exit_code: null", written),
        )
        .unwrap();
        assert_eq!(run_parley(&clone, &["--agent", "bob", "brief"]).0, 0);
        let (_, out, _) = run_parley(
            &clone,
            &["--format", "json", "--agent", "bob", "handoff", "list"],
        );
        let list: Value = serde_json::from_str(&out).unwrap();
        let first = list.get("handoffs").unwrap_or(&list)[0].clone();
        assert_eq!(first["verified"][0]["exit_code"], expected, "{out}");
        assert_eq!(first["verified"][0]["command"], "cargo test", "{out}");
    }
}

/// Opens a keyed proposal by `author` and returns its id.
fn open_proposal(repo: &Path, author: &str, key: &str) -> String {
    let (code, out, err) = run_parley(
        repo,
        &[
            "--format", "json", "--agent", author, "propose", "create", "--key", key, "--title",
            "T", "--body", "B",
        ],
    );
    assert_eq!(code, 0, "{err}");
    serde_json::from_str::<Value>(&out).unwrap()["id"]
        .as_str()
        .unwrap()
        .to_string()
}

fn vote(repo: &Path, agent: &str, id: &str, stance: &str, extra: &[&str]) -> (i32, String) {
    let mut args = vec!["--agent", agent, "propose", "vote", id, "--stance", stance];
    args.extend(extra);
    let (code, _, err) = run_parley(repo, &args);
    (code, err)
}

fn proposal(repo: &Path, id: &str) -> Value {
    let (_, out, _) = run_parley(repo, &["--format", "json", "propose", "list", "--all"]);
    let list: Value = serde_json::from_str(&out).unwrap();
    let found = list
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["id"] == id)
        .cloned();
    found.unwrap()
}

/// A proposal is settled by a second agent or a person, and not over an objection.
#[test]
fn test_ratifying_needs_a_second_agent_and_no_objection() {
    let tmp = TempDir::new().unwrap();
    let repo = init_plain_repo(&tmp);

    // The author alone can't settle it, and the refused vote leaves nothing behind.
    let id = open_proposal(&repo, "ann", "a.one");
    let (code, err) = vote(&repo, "ann", &id, "agree", &["--ratify"]);
    assert_eq!(code, 2, "{err}");
    assert!(err.contains("other than its author `ann`"), "{err}");
    assert_eq!(proposal(&repo, &id)["status"], "open");
    let before = proposal(&repo, &id)["votes"].clone();
    assert_eq!(before.as_array().unwrap().len(), 1, "only the author's");

    // Neither can the author's sub-agent.
    let (code, _, err) = run_parley(
        &repo,
        &[
            "--agent",
            "ann-sub",
            "join",
            "--parent",
            "ann",
            "--harness",
            "codex",
        ],
    );
    assert_eq!(code, 0, "{err}");
    let (code, err) = vote(&repo, "ann-sub", &id, "agree", &["--ratify"]);
    assert_eq!(code, 2, "{err}");

    // An objection blocks it until it is taken back.
    assert_eq!(vote(&repo, "cat", &id, "object", &[]).0, 0);
    let (code, err) = vote(&repo, "bob", &id, "agree", &["--ratify"]);
    assert_eq!(code, 2, "{err}");
    assert!(err.contains("`cat` did not agree"), "{err}");
    assert_eq!(vote(&repo, "cat", &id, "agree", &[]).0, 0);
    // Now somebody else agrees, so the author may finish it.
    let (code, err) = vote(&repo, "ann", &id, "agree", &["--ratify"]);
    assert_eq!(code, 0, "{err}");
    assert_eq!(proposal(&repo, &id)["status"], "ratified");

    // Ratifying goes with agreeing.
    let id = open_proposal(&repo, "ann", "a.two");
    let (code, err) = vote(&repo, "bob", &id, "object", &["--ratify"]);
    assert_eq!(code, 2, "{err}");

    // After an escalation only a person decides, also over an objection.
    assert_eq!(vote(&repo, "bob", &id, "object", &["--escalate"]).0, 0);
    let (code, err) = vote(&repo, "cat", &id, "agree", &["--ratify"]);
    assert_eq!(code, 2, "{err}");
    assert!(err.contains("a person has to settle it"), "{err}");
    let (code, err) = vote(&repo, "human", &id, "agree", &["--ratify"]);
    assert_eq!(code, 0, "{err}");
    assert_eq!(proposal(&repo, &id)["status"], "ratified");

    // A person needs nobody else.
    let id = open_proposal(&repo, "ann", "a.three");
    assert_eq!(vote(&repo, "human", &id, "agree", &["--ratify"]).0, 0);
}

/// Another agent takes over an addressed handoff only on purpose, and both sides hear of it.
#[test]
fn test_accepting_a_handoff_for_another_agent_needs_force_and_a_reason() {
    let tmp = TempDir::new().unwrap();
    let repo = init_plain_repo(&tmp);
    for a in ["ann", "bob", "cat"] {
        assert_eq!(run_parley(&repo, &["--agent", a, "join"]).0, 0);
    }
    let create = |to: &[&str]| {
        let mut args = vec![
            "--format",
            "json",
            "--agent",
            "ann",
            "handoff",
            "create",
            "--summary",
            "parser done",
            "--remaining",
            "write docs",
            "--risk",
            "slow on big files",
            "--changed-file",
            "src/p.rs",
            "--verified-cmd",
            "cargo test",
        ];
        args.extend(to);
        let (code, out, err) = run_parley(&repo, &args);
        assert_eq!(code, 0, "{out} {err}");
        serde_json::from_str::<Value>(&out).unwrap()["id"]
            .as_str()
            .unwrap()
            .to_string()
    };
    let accept = |agent: &str, id: &str, extra: &[&str]| {
        let mut args = vec!["--agent", agent, "handoff", "accept", id];
        args.extend(extra);
        run_parley(&repo, &args)
    };

    let id = create(&["--to", "bob"]);
    let (code, _, err) = accept("cat", &id, &[]);
    assert_eq!(code, 2, "{err}");
    assert!(err.contains("addressed to `bob`"), "{err}");
    assert_ne!(
        accept("cat", &id, &["--force"]).0,
        0,
        "force needs a reason"
    );
    assert_eq!(accept("cat", &id, &["--reason", "I'm here"]).0, 2);

    let (code, out, err) = accept("cat", &id, &["--force", "--reason", "bob is offline"]);
    assert_eq!(code, 0, "{err}");
    // Whoever accepts gets to read what it is about.
    for part in [
        "parser done",
        "write docs",
        "slow on big files",
        "src/p.rs",
        "`cargo test` (result not reported)",
    ] {
        assert!(out.contains(part), "{part}: {out}");
    }
    for a in ["ann", "bob"] {
        let (_, brief, _) = run_parley(&repo, &["--agent", a, "brief", "--mode", "full"]);
        assert!(brief.contains("took over handoff"), "{a}: {brief}");
        assert!(brief.contains("bob is offline"), "{a}: {brief}");
    }

    // The addressee, a person, and anyone when no name is given, just accept.
    assert_eq!(accept("bob", &create(&["--to", "@bob"]), &[]).0, 0);
    assert_eq!(accept("human", &create(&["--to", "bob"]), &[]).0, 0);
    assert_eq!(accept("cat", &create(&[]), &[]).0, 0);

    // The same over MCP.
    let id = create(&["--to", "bob"]);
    let resps = mcp_session(
        &repo,
        &["--agent", "cat", "mcp"],
        &[
            mcp_call(
                1,
                "parley_handoff",
                json!({ "action": "accept", "handoff_id": id }),
            ),
            mcp_call(
                2,
                "parley_handoff",
                json!({ "action": "accept", "handoff_id": id, "force": true, "reason": "bob left" }),
            ),
        ],
    );
    assert_eq!(resps[0]["result"]["isError"], true, "{}", resps[0]);
    assert!(
        mcp_text(&resps[1]).contains("accepted_by=cat"),
        "{}",
        resps[1]
    );
}
