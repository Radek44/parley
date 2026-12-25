mod common;
#[allow(unused_imports)]
use common::*;

#[test]
fn test_incoming_requests_tier2() {
    let tmp = TempDir::new().unwrap();
    let repo = tmp.path().join("repo");
    std::fs::create_dir_all(repo.join("src/ui")).unwrap();
    std::fs::create_dir_all(repo.join("src/api")).unwrap();
    git(&repo, &["init", "-b", "main"]);
    git(&repo, &["config", "user.email", "test@example.com"]);
    git(&repo, &["config", "user.name", "Test User"]);
    std::fs::write(repo.join("src/ui/app.rs"), "").unwrap();
    std::fs::write(repo.join("src/api/server.rs"), "").unwrap();
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "-m", "init"]);

    // UI agent and API agent stake their respective lanes.
    let (code, _, stderr) = run_parley(&repo, &["--agent", "ui-dev", "claim", "src/ui/**"]);
    assert_eq!(code, 0, "stderr={stderr}");
    let (code, _, stderr) = run_parley(&repo, &["--agent", "api-dev", "claim", "src/api/**"]);
    assert_eq!(code, 0, "stderr={stderr}");

    // API agent files a cross-lane request scoped to UI files.
    let (code, _, stderr) = run_parley(
        &repo,
        &[
            "--agent",
            "api-dev",
            "task",
            "add",
            "--title",
            "Add status banner",
            "--kind",
            "request",
            "--scope",
            "src/ui/**",
            "--repro-cmd",
            "cargo test",
        ],
    );
    assert_eq!(code, 0, "stderr={stderr}");

    // UI agent sees it in Tier-2 `incoming_requests` and NOT duplicated in Tier-4 `tasks`.
    let (code, ui_json, stderr) =
        run_parley(&repo, &["--format", "json", "--agent", "ui-dev", "brief"]);
    assert_eq!(code, 0, "stderr={stderr}");
    let ui_brief: Value = serde_json::from_str(&ui_json).unwrap();
    let reqs = ui_brief["incoming_requests"].as_array().unwrap();
    assert_eq!(reqs.len(), 1);
    assert_eq!(reqs[0]["title"], "Add status banner");
    assert!(ui_brief["tasks"].as_array().unwrap().is_empty());

    // Markdown brief renders Incoming Requests prominently near the top.
    let (code, ui_md, stderr) =
        run_parley(&repo, &["--format", "md", "--agent", "ui-dev", "brief"]);
    assert_eq!(code, 0, "stderr={stderr}");
    assert!(ui_md.contains("### Incoming Requests"));
    assert!(ui_md.contains("Add status banner"));

    // API agent (who filed it for UI) sees it in `tasks`, NOT `incoming_requests`.
    let (code, api_json, stderr) =
        run_parley(&repo, &["--format", "json", "--agent", "api-dev", "brief"]);
    assert_eq!(code, 0, "stderr={stderr}");
    let api_brief: Value = serde_json::from_str(&api_json).unwrap();
    assert!(api_brief["incoming_requests"]
        .as_array()
        .unwrap()
        .is_empty());
    assert_eq!(api_brief["tasks"].as_array().unwrap().len(), 1);
}

#[test]
fn test_urls_preserved_in_doc_refs_and_scope() {
    let tmp = TempDir::new().unwrap();
    let repo = init_plain_repo(&tmp);
    let url_ref = "https://github.com/org/repo/pull/12#discussion_r9";
    let url_scope = "https://github.com/org/repo/issues/34";

    let (code, task_out, err) = run_parley(
        &repo,
        &[
            "--format",
            "json",
            "--agent",
            "codex-url",
            "task",
            "add",
            "--title",
            "Track external PR",
            "--scope",
            url_scope,
            "--doc-ref",
            url_ref,
        ],
    );
    assert_eq!(code, 0, "stderr={err}");
    let task_val: Value = serde_json::from_str(&task_out).unwrap();
    assert_eq!(task_val["scope"][0], url_scope);
    assert_eq!(task_val["doc_refs"][0], url_ref);

    let (code, fact_out, err) = run_parley(
        &repo,
        &[
            "--format",
            "json",
            "--agent",
            "codex-url",
            "fact",
            "ext.link",
            "Spec lives externally",
            "--scope",
            url_scope,
            "--doc-ref",
            url_ref,
        ],
    );
    assert_eq!(code, 0, "stderr={err}");
    let fact_val: Value = serde_json::from_str(&fact_out).unwrap();
    assert_eq!(fact_val["scope"][0], url_scope);
    assert_eq!(fact_val["doc_refs"][0], url_ref);

    let (code, prop_out, err) = run_parley(
        &repo,
        &[
            "--format",
            "json",
            "--agent",
            "codex-url",
            "propose",
            "create",
            "--title",
            "Link spec",
            "--body",
            "Adopt external spec",
            "--scope",
            url_scope,
            "--doc-ref",
            url_ref,
        ],
    );
    assert_eq!(code, 0, "stderr={err}");
    let prop_val: Value = serde_json::from_str(&prop_out).unwrap();
    assert_eq!(prop_val["scope"][0], url_scope);
    assert_eq!(prop_val["doc_refs"][0], url_ref);
}

#[test]
fn test_rejoin_preserves_parent_and_task_id() {
    let tmp = TempDir::new().unwrap();
    let repo = init_plain_repo(&tmp);

    assert_eq!(run_parley(&repo, &["--agent", "lead-1", "brief"]).0, 0);
    assert_eq!(run_parley(&repo, &["--agent", "lead-2", "brief"]).0, 0);
    assert_eq!(
        run_parley(
            &repo,
            &[
                "--agent",
                "worker-a",
                "join",
                "--parent",
                "lead-1",
                "--task",
                "T-42",
                "--summary",
                "Initial work",
            ]
        )
        .0,
        0
    );

    // Leave, then rejoin without passing --parent-agent-id or --task.
    assert_eq!(
        run_parley(
            &repo,
            &["--agent", "worker-a", "leave", "--summary", "Exit"]
        )
        .0,
        0
    );
    let (code, rejoin_out, err) =
        run_parley(&repo, &["--format", "json", "--agent", "worker-a", "join"]);
    assert_eq!(code, 0, "stderr={err}");
    let sess: Value = serde_json::from_str(&rejoin_out).unwrap();
    assert_eq!(sess["parent_agent_id"], "lead-1");
    assert_eq!(sess["task_id"], "T-42");
    assert!(sess["summary"].is_null());

    // Proposal created by lead-1 and agreed by lead-2 reaches quorum without worker-a (because worker-a still has parent_agent_id).
    let (code, prop_out, err) = run_parley(
        &repo,
        &[
            "--format",
            "json",
            "--agent",
            "lead-1",
            "propose",
            "create",
            "--title",
            "Lead decision",
            "--body",
            "Ship fix",
        ],
    );
    assert_eq!(code, 0, "stderr={err}");
    let prop_id = serde_json::from_str::<Value>(&prop_out).unwrap()["id"]
        .as_str()
        .unwrap()
        .to_string();

    let (code, vote_out, err) = run_parley(
        &repo,
        &[
            "--format", "json", "--agent", "lead-2", "propose", "vote", &prop_id, "--stance",
            "agree",
        ],
    );
    assert_eq!(code, 0, "stderr={err}");
    assert_eq!(
        serde_json::from_str::<Value>(&vote_out).unwrap()["quorum_reached"],
        true
    );
}

#[test]
fn test_cheaper_polling_no_change_brief_done_count_and_own_tasks_first() {
    let tmp = TempDir::new().unwrap();
    let repo = tmp.path().join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    git(&repo, &["init", "-b", "main"]);
    git(&repo, &["config", "user.email", "test@example.com"]);
    git(&repo, &["config", "user.name", "Test User"]);
    std::fs::write(repo.join("README.md"), "# Cheaper Polling\n").unwrap();
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "-m", "init"]);

    assert_eq!(run_parley(&repo, &["init"]).0, 0);
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "-m", "commit parley init files"]);

    // Seed 1 done task, several peer open tasks, and 1 task owned by `reader`.
    assert_eq!(
        run_parley(
            &repo,
            &[
                "--agent",
                "alice",
                "task",
                "add",
                "--id",
                "T-DONE",
                "--title",
                "Completed task should collapse",
                "--status",
                "done",
            ]
        )
        .0,
        0
    );
    for idx in 1..=6 {
        assert_eq!(
            run_parley(
                &repo,
                &[
                    "--agent",
                    "alice",
                    "task",
                    "add",
                    "--id",
                    &format!("T-OTHER-{idx}"),
                    "--title",
                    &format!("Peer backlog task number {idx} with plenty of filler text"),
                    "--owner",
                    "alice",
                ]
            )
            .0,
            0
        );
    }
    assert_eq!(
        run_parley(
            &repo,
            &[
                "--agent",
                "alice",
                "task",
                "add",
                "--id",
                "T-MINE",
                "--title",
                "Reader own priority card",
                "--owner",
                "reader",
            ]
        )
        .0,
        0
    );

    // 1. First join with tight budget prioritizes `reader`'s own task and collapses done cards.
    let (code, full_json, err) = run_parley(
        &repo,
        &[
            "--format",
            "json",
            "--agent",
            "reader",
            "brief",
            "--max-tokens",
            "250",
        ],
    );
    assert_eq!(code, 0, "stderr={err}");
    let full_val: Value = serde_json::from_str(&full_json).unwrap();
    assert_eq!(full_val["done_tasks_count"], 1);
    let task_ids: Vec<&str> = full_val["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["id"].as_str().unwrap())
        .collect();
    assert!(
        task_ids.first() == Some(&"T-MINE"),
        "expected caller's own task prioritized first under tight budget, got: {task_ids:?}"
    );
    assert!(
        full_val["omitted"]["tasks"].as_u64().unwrap_or(0) >= 1,
        "expected peer backlog tasks to be omitted under tight budget: {full_val}"
    );
    assert!(
        !task_ids.contains(&"T-DONE"),
        "done task should be collapsed, not listed in open tasks: {task_ids:?}"
    );

    // Clear shared-worktree condition so delta poll has no new warnings.
    assert_eq!(run_parley(&repo, &["--agent", "alice", "leave"]).0, 0);
    assert_eq!(
        run_parley(&repo, &["--agent", "reader", "brief", "--mode", "delta"]).0,
        0
    );

    // 2. Unchanged delta brief returns one-line `no change since seq N` and `no_change: true`.
    let (code, nc_md, err) = run_parley(&repo, &["--agent", "reader", "brief", "--mode", "delta"]);
    assert_eq!(code, 0, "stderr={err}");
    assert!(
        nc_md.starts_with("no change since seq ") && nc_md.lines().count() == 1,
        "expected single-line `no change since seq N`, got:\n{nc_md}"
    );

    let (code, nc_json, err) = run_parley(
        &repo,
        &[
            "--format", "json", "--agent", "reader", "brief", "--mode", "delta",
        ],
    );
    assert_eq!(code, 0, "stderr={err}");
    let nc_val: Value = serde_json::from_str(&nc_json).unwrap();
    assert_eq!(nc_val["no_change"], true);

    // 3. MCP `parley_wait` accepts timeout_seconds > 120 (e.g. 300s) and wakes on reply.
    let mut child = Command::new(bin())
        .current_dir(&repo)
        .env_remove("PARLEY_AGENT_ID")
        .env_remove("PARLEY_DIR")
        .args([
            "--agent",
            "reader",
            "--harness",
            "claude-code",
            "--format",
            "json",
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
        json!({ "jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {} })
    )
    .unwrap();
    stdin.flush().unwrap();
    let mut line = String::new();
    reader.read_line(&mut line).unwrap();

    let repo_clone = repo.clone();
    let replier = std::thread::spawn(move || {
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
                    "Long-wait wakeup!"
                ]
            )
            .0,
            0
        );
    });

    writeln!(
        stdin,
        "{}",
        json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "tools/call",
            "params": {
                "name": "parley_wait",
                "arguments": { "timeout_seconds": 300 }
            }
        })
    )
    .unwrap();
    stdin.flush().unwrap();
    let mut wait_line = String::new();
    reader.read_line(&mut wait_line).unwrap();
    replier.join().unwrap();

    let wait_resp: Value = serde_json::from_str(&wait_line).unwrap();
    assert_eq!(wait_resp["result"]["isError"], false);
    assert_eq!(mcp_json(&wait_resp)["woke_up"], true);

    drop(stdin);
    let _ = child.wait();
}

#[test]
fn test_task_list_filters_compact_mode_and_limit() {
    let dir = TempDir::new().unwrap();
    let repo = init_plain_repo(&dir);

    let (code, _, stderr) = run_parley(&repo, &["--agent", "alice", "--harness", "codex", "join"]);
    assert_eq!(code, 0, "join failed: {stderr}");

    // Create 30 tasks across owners and statuses, plus a done task.
    for i in 0..27 {
        let id = format!("t-alice-{i:02}");
        let title = format!("Alice task {i:02}");
        let status = if i % 2 == 0 { "open" } else { "in_progress" };
        let (c, _, err) = run_parley(
            &repo,
            &[
                "--agent",
                "alice",
                "task",
                "add",
                "--id",
                &id,
                "--title",
                &title,
                "--status",
                status,
                "--owner",
                "alice",
                "--scope",
                "src/lib.rs",
            ],
        );
        assert_eq!(c, 0, "task add failed: {err}");
    }
    for i in 0..3 {
        let id = format!("t-bob-{i:02}");
        let title = format!("Bob task {i:02}");
        let (c, _, err) = run_parley(
            &repo,
            &[
                "--agent", "bob", "task", "add", "--id", &id, "--title", &title, "--status",
                "blocked", "--owner", "bob",
            ],
        );
        assert_eq!(c, 0, "bob task add failed: {err}");
    }
    let (c, _, err) = run_parley(
        &repo,
        &[
            "--agent",
            "alice",
            "task",
            "update",
            "t-alice-00",
            "--status",
            "done",
        ],
    );
    assert_eq!(c, 0, "task update failed: {err}");

    // Default limit caps active tasks (29 active total) at 25 in markdown and shows remaining.
    let (c, list_default, err) = run_parley(&repo, &["--agent", "alice", "task", "list"]);
    assert_eq!(c, 0, "task list default failed: {err}");
    assert!(
        list_default.contains("... and 4 more (pass --limit 0 or refine filters)"),
        "expected default limit truncation notice, got:\n{list_default}"
    );

    // Filter by @alice + status=in_progress returns exact matching active tasks.
    let (c, out, err) = run_parley(
        &repo,
        &[
            "--format",
            "json",
            "--agent",
            "alice",
            "task",
            "list",
            "--owner",
            "@alice",
            "--status",
            "in_progress",
            "--limit",
            "0",
        ],
    );
    assert_eq!(c, 0, "task list owner/status failed: {err}");
    let list_alice_ip: Value = serde_json::from_str(&out).unwrap();
    let ip_arr = list_alice_ip.as_array().unwrap();
    assert_eq!(ip_arr.len(), 13);
    assert!(ip_arr
        .iter()
        .all(|t| t["owner"] == "alice" && t["status"] == "in_progress"));

    // Status=done auto-includes done tasks without --all.
    let (c, out, err) = run_parley(
        &repo,
        &[
            "--format", "json", "--agent", "alice", "task", "list", "--status", "done",
        ],
    );
    assert_eq!(c, 0, "task list done failed: {err}");
    let list_done: Value = serde_json::from_str(&out).unwrap();
    let done_arr = list_done.as_array().unwrap();
    assert_eq!(done_arr.len(), 1);
    assert_eq!(done_arr[0]["id"], "t-alice-00");

    // Compact JSON omits scope/repro_cmd/acceptance and respects --updated-since 24h & --limit 2.
    let (c, out, err) = run_parley(
        &repo,
        &[
            "--format",
            "json",
            "--agent",
            "alice",
            "task",
            "list",
            "--owner",
            "bob",
            "--updated-since",
            "24h",
            "--compact",
            "--limit",
            "2",
        ],
    );
    assert_eq!(c, 0, "task list compact failed: {err}");
    let list_compact: Value = serde_json::from_str(&out).unwrap();
    let compact_arr = list_compact.as_array().unwrap();
    assert_eq!(compact_arr.len(), 2);
    assert!(compact_arr[0].get("scope").is_none());
    assert!(compact_arr[0].get("title").is_some());
    assert!(compact_arr[0].get("status").is_some());

    // MCP parley_task(action="list") exposes total & remaining metadata and filters.
    let mut child = Command::new(bin())
        .current_dir(&repo)
        .env_remove("PARLEY_AGENT_ID")
        .env_remove("PARLEY_DIR")
        .env_remove("PARLEY_HARNESS")
        .args(["--agent", "alice", "--format", "json", "mcp"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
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
            "params": {
                "protocolVersion": "2024-11-05",
                "capabilities": {},
                "clientInfo": { "name": "test", "version": "1.0" }
            }
        })
    )
    .unwrap();
    stdin.flush().unwrap();
    let mut line = String::new();
    reader.read_line(&mut line).unwrap();

    writeln!(
        stdin,
        "{}",
        json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "tools/call",
            "params": {
                "name": "parley_task",
                "arguments": {
                    "action": "list",
                    "owner": "@bob",
                    "compact": true,
                    "limit": 2
                }
            }
        })
    )
    .unwrap();
    stdin.flush().unwrap();
    line.clear();
    reader.read_line(&mut line).unwrap();
    let resp: Value = serde_json::from_str(&line).unwrap();
    assert_eq!(resp["result"]["isError"], false);
    let sc = &mcp_json(&resp);
    assert_eq!(sc["total"], 3);
    assert_eq!(sc["remaining"], 1);
    let tasks = sc["tasks"].as_array().unwrap();
    assert_eq!(tasks.len(), 2);
    assert!(tasks[0].get("scope").is_none());

    drop(stdin);
    let _ = child.wait();
}

#[test]
fn test_structured_task_fields_owner_only_dep_graph_and_github_sync() {
    let dir = tempfile::tempdir().unwrap();
    let repo = init_plain_repo(&dir);
    let repo = repo.as_path();

    let (c, _, err) = run_parley(repo, &["init", "--agent", "alice", "--harness", "codex"]);
    assert_eq!(c, 0, "init failed: {err}");

    // 1. Add base task + dependent owner_only task with PR/CI/review/writer + stale observed_at.
    let (c, base_out, err) = run_parley(
        repo,
        &[
            "--format",
            "json",
            "--agent",
            "alice",
            "task",
            "add",
            "--id",
            "T-BASE",
            "--title",
            "Core parser",
            "--status",
            "done",
        ],
    );
    assert_eq!(c, 0, "base task add failed: {err}, out={base_out}");

    let (c, pr_out, err) = run_parley(
        repo,
        &[
            "--format",
            "json",
            "--agent",
            "alice",
            "task",
            "add",
            "--id",
            "T-PR-42",
            "--title",
            "Follow-up PR integration",
            "--owner",
            "alice",
            "--depends-on",
            "T-BASE",
            "--url",
            "https://github.com/Radek44/parley/pull/42",
            "--head",
            "feat/pr-42",
            "--base",
            "main",
            "--ci",
            "pending",
            "--review",
            "review_required",
            "--reviewer",
            "bob",
            "--writer",
            "codex",
            "--observed-at",
            "2020-01-01T00:00:00Z",
            "--owner-only",
        ],
    );
    assert_eq!(c, 0, "pr task add failed: {err}, out={pr_out}");
    let pr_task: Value = serde_json::from_str(&pr_out).unwrap();
    assert_eq!(pr_task["head"], "feat/pr-42");
    assert_eq!(pr_task["ci"], "pending");
    assert_eq!(pr_task["reviewers"][0], "bob");
    assert_eq!(pr_task["writer"], "codex");
    assert_eq!(pr_task["owner_only"], true);

    // 2. Non-owner (`bob`) cannot mutate an owner_only task owned by `alice`, while `alice` can.
    let (c, _, err_bob) = run_parley(
        repo,
        &[
            "--agent", "bob", "task", "update", "T-PR-42", "--status", "blocked",
        ],
    );
    assert_ne!(c, 0, "expected non-owner write to owner_only task to fail");
    assert!(err_bob.contains("owner-only"), "err={err_bob}");

    let (c, _, err) = run_parley(
        repo,
        &[
            "--agent",
            "alice",
            "task",
            "update",
            "T-PR-42",
            "--status",
            "in_progress",
        ],
    );
    assert_eq!(c, 0, "owner update failed: {err}");

    // 3. `watch --once` renders dependency graph and flags stale `observed_at`.
    let (c, watch_md, err) = run_parley(repo, &["watch", "--once"]);
    assert_eq!(c, 0, "watch failed: {err}");
    assert!(
        watch_md.contains("### Task Dependency Graph"),
        "md={watch_md}"
    );
    assert!(
        watch_md.contains("depends on `T-BASE` [done]"),
        "md={watch_md}"
    );
    assert!(
        watch_md.contains("[stale obs: 2020-01-01T00:00:00Z]"),
        "md={watch_md}"
    );
    assert!(watch_md.contains("[owner-only]"), "md={watch_md}");

    // 4. Opt-in `parley task sync --github` using a fake `gh` CLI via `PARLEY_GH_BIN`.
    let fake_gh = dir.path().join("fake-gh.sh");
    std::fs::write(
        &fake_gh,
        r#"#!/bin/sh
echo '{"state":"MERGED","headRefName":"feat/pr-42","baseRefName":"main","reviewDecision":"APPROVED","reviewRequests":[{"login":"carol"}],"statusCheckRollup":[{"conclusion":"SUCCESS"}]}'
"#,
    )
    .unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&fake_gh, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    let gh_env = fake_gh.to_string_lossy().into_owned();
    let (c, sync_out, err) = run_parley_env(
        repo,
        &[
            "--format", "json", "--agent", "bob", "task", "sync", "--github",
        ],
        &[("PARLEY_GH_BIN", gh_env.as_str())],
    );
    assert_eq!(c, 0, "task sync --github failed: {err}, out={sync_out}");
    let sync_val: Value = serde_json::from_str(&sync_out).unwrap();
    assert_eq!(sync_val["synced"], 1);
    assert_eq!(sync_val["items"][0]["status"], "done");
    assert_eq!(sync_val["items"][0]["ci"], "success");
    assert_eq!(sync_val["items"][0]["review"], "approved");
    assert_eq!(sync_val["items"][0]["reviewers"][0], "carol");

    let (c, list_s, _) = run_parley(repo, &["--format", "json", "task", "list", "--all"]);
    assert_eq!(c, 0);
    let tasks: Value = serde_json::from_str(&list_s).unwrap();
    let synced_t = tasks
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["id"] == "T-PR-42")
        .unwrap();
    assert_eq!(synced_t["status"], "done");
    assert_eq!(synced_t["ci"], "success");
    assert_ne!(synced_t["observed_at"], "2020-01-01T00:00:00Z");
}

#[test]
fn test_external_action_receipts_planned_overlap_warnings_and_timeline() {
    let dir = TempDir::new().unwrap();
    let repo = init_plain_repo(&dir);
    let (c, _, err) = run_parley(&repo, &["enable"]);
    assert_eq!(c, 0, "enable failed: {err}");

    // Owner holds claim and PR-backed task T-PR38, advances cursor.
    let (c, _, err) = run_parley(
        &repo,
        &["--agent", "owner", "join", "--summary", "PR owner"],
    );
    assert_eq!(c, 0, "owner join failed: {err}");
    let (c, _, err) = run_parley(
        &repo,
        &[
            "--agent",
            "owner",
            "claim",
            "src/**",
            "--intent",
            "Working on PR 38",
        ],
    );
    assert_eq!(c, 0, "owner claim failed: {err}");
    let (c, _, err) = run_parley(
        &repo,
        &[
            "--agent",
            "owner",
            "task",
            "add",
            "--id",
            "T-PR38",
            "--title",
            "PR 38 work",
            "--status",
            "in_progress",
            "--owner",
            "owner",
            "--url",
            "https://github.com/org/repo/pull/38",
            "--scope",
            "src/lib.rs",
        ],
    );
    assert_eq!(c, 0, "task add failed: {err}");
    let (c, _, err) = run_parley(&repo, &["--agent", "owner", "brief", "--ack"]);
    assert_eq!(c, 0, "owner brief ack failed: {err}");

    // Peer records a planned intent overlapping T-PR38 / owner's claim.
    let (c, plan_s, err) = run_parley(
        &repo,
        &[
            "--agent",
            "reviewer",
            "act",
            "pr-edit",
            "pr:38",
            "--planned",
            "--note",
            "applying review fix",
            "--by-request",
            "@owner",
            "--format",
            "json",
        ],
    );
    assert_eq!(c, 0, "planned act failed: {err}");
    let plan_v: Value = serde_json::from_str(&plan_s).unwrap();
    let planned_id = plan_v["action"]["id"].as_str().unwrap().to_string();
    assert_eq!(plan_v["action"]["status"], "planned");
    let warnings = plan_v["warnings"].as_array().unwrap();
    assert!(
        warnings
            .iter()
            .any(|w| w.as_str().unwrap_or("").contains("owner")),
        "expected overlap warning referencing owner claim: {plan_v}"
    );

    // Peer completes the action -> closes planned row cleanly.
    let (c, rec_s, err) = run_parley(
        &repo,
        &[
            "--agent",
            "reviewer",
            "act",
            "pr-edit",
            "pr:38",
            "--sha",
            "abc1234",
            "--note",
            "applied review fix",
            "--format",
            "json",
        ],
    );
    assert_eq!(c, 0, "recorded act failed: {err}");
    let rec_v: Value = serde_json::from_str(&rec_s).unwrap();
    assert_eq!(rec_v["action"]["status"], "recorded");
    assert_eq!(rec_v["action"]["sha"], "abc1234");
    let closed_ids = rec_v["closed_planned_ids"].as_array().unwrap();
    assert!(
        closed_ids.iter().any(|v| v.as_str() == Some(&planned_id)),
        "expected planned id {planned_id} to be auto-closed: {rec_v}"
    );

    // Owner delta brief sees direct overlap warning message + recent_actions.
    let (c, owner_brief_s, err) = run_parley(
        &repo,
        &[
            "--agent", "owner", "brief", "--mode", "delta", "--ack", "--format", "json",
        ],
    );
    assert_eq!(c, 0, "owner delta brief failed: {err}");
    let owner_brief: Value = serde_json::from_str(&owner_brief_s).unwrap();
    let msgs = owner_brief["unread_messages"].as_array().unwrap();
    assert!(
        msgs.iter().any(|m| {
            m["kind"] == "warning" && m["body"].as_str().unwrap_or("").contains("pr:38")
        }),
        "expected direct warning message for pr:38 overlap: {owner_brief}"
    );
    let brief_actions = owner_brief["recent_actions"].as_array().unwrap();
    assert_eq!(brief_actions.len(), 2, "brief actions: {owner_brief}");
    assert_eq!(brief_actions[0]["id"], planned_id);
    assert_eq!(brief_actions[0]["status"], "completed");
    assert_eq!(brief_actions[1]["status"], "recorded");

    // Chronological ASC timeline on `status --target <PR URL>` matches `pr:38`.
    let (c, status_s, err) = run_parley(
        &repo,
        &[
            "status",
            "--target",
            "https://github.com/org/repo/pull/38",
            "--format",
            "json",
        ],
    );
    assert_eq!(c, 0, "status --target failed: {err}");
    let status_v: Value = serde_json::from_str(&status_s).unwrap();
    let st_actions = status_v["recent_actions"].as_array().unwrap();
    assert_eq!(st_actions.len(), 2);
    assert!(
        st_actions[0]["seq"].as_i64().unwrap() < st_actions[1]["seq"].as_i64().unwrap(),
        "expected ascending seq order for target timeline: {status_v}"
    );

    // MCP parley_act (record + list) over stdio JSON-RPC.
    let mut child = Command::new(bin())
        .current_dir(&repo)
        .env_remove("PARLEY_AGENT_ID")
        .env_remove("PARLEY_DIR")
        .env_remove("PARLEY_HARNESS")
        .args(["--agent", "mcp-releaser", "--format", "json", "mcp"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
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
            "params": {
                "protocolVersion": "2024-11-05",
                "capabilities": {},
                "clientInfo": { "name": "test", "version": "1.0" }
            }
        })
    )
    .unwrap();
    stdin.flush().unwrap();
    let mut line = String::new();
    reader.read_line(&mut line).unwrap();

    writeln!(
        stdin,
        "{}",
        json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "tools/call",
            "params": {
                "name": "parley_act",
                "arguments": {
                    "action": "record",
                    "kind": "pr-merge",
                    "target": "https://github.com/org/repo/pull/38",
                    "sha": "def5678",
                    "note": "Merged via MCP"
                }
            }
        })
    )
    .unwrap();
    stdin.flush().unwrap();
    line.clear();
    reader.read_line(&mut line).unwrap();
    let act_resp: Value = serde_json::from_str(&line).unwrap();
    assert_eq!(act_resp["result"]["isError"], false, "mcp act: {act_resp}");
    assert_eq!(mcp_json(&act_resp)["action"]["kind"], "pr-merge");

    writeln!(
        stdin,
        "{}",
        json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "tools/call",
            "params": {
                "name": "parley_act",
                "arguments": {
                    "action": "list",
                    "target": "pr:38"
                }
            }
        })
    )
    .unwrap();
    stdin.flush().unwrap();
    line.clear();
    reader.read_line(&mut line).unwrap();
    let list_resp: Value = serde_json::from_str(&line).unwrap();
    assert_eq!(
        list_resp["result"]["isError"], false,
        "mcp act list: {list_resp}"
    );
    assert_eq!(mcp_json(&list_resp)["actions"].as_array().unwrap().len(), 3);

    drop(stdin);
    let status = child.wait().unwrap();
    assert!(status.success());
}

#[test]
fn test_board_incremental_unattended_transitions_dedup_filters_and_lossless_pagination() {
    let tmp = TempDir::new().unwrap();
    let repo = init_plain_repo(&tmp);
    let db_path = repo.join(".git/parley/state.db");

    // Helper to read latest seq cleanly via `status --format json`.
    let latest_seq = || -> i64 {
        let (_, out, _) = run_parley(&repo, &["--format", "json", "status"]);
        serde_json::from_str::<Value>(&out).unwrap()["latest_seq"]
            .as_i64()
            .unwrap()
    };
    let collect_ids = |board: &Value| -> Vec<String> {
        let mut ids = Vec::new();
        for col in board["columns"].as_array().unwrap() {
            for e in col["entries"].as_array().unwrap() {
                ids.push(e["task"]["id"].as_str().unwrap().to_string());
            }
        }
        ids
    };

    // 1. Setup active owners and tasks: `alice` owns T-ALICE, `steady` owns T-STEADY, `done-owner` owns T-DONE.
    assert_eq!(run_parley(&repo, &["--agent", "alice", "join"]).0, 0);
    assert_eq!(run_parley(&repo, &["--agent", "steady", "join"]).0, 0);
    assert_eq!(
        run_parley(
            &repo,
            &[
                "--agent",
                "alice",
                "task",
                "add",
                "--id",
                "T-ALICE",
                "--title",
                "Alice task",
                "--owner",
                "alice",
                "--status",
                "in_progress",
            ]
        )
        .0,
        0
    );
    assert_eq!(
        run_parley(
            &repo,
            &[
                "--agent",
                "steady",
                "task",
                "add",
                "--id",
                "T-STEADY",
                "--title",
                "Steady active task",
                "--owner",
                "steady",
                "--status",
                "open",
            ]
        )
        .0,
        0
    );
    assert_eq!(
        run_parley(
            &repo,
            &[
                "--agent",
                "done-owner",
                "task",
                "add",
                "--id",
                "T-DONE",
                "--title",
                "Completed task",
                "--owner",
                "done-owner",
                "--status",
                "done",
            ]
        )
        .0,
        0
    );

    let cursor0 = latest_seq();

    // `steady` renews (stays active, unchanged unattended state), while `alice` & `done-owner` leave without editing tasks.
    assert_eq!(run_parley(&repo, &["--agent", "steady", "brief"]).0, 0);
    assert_eq!(run_parley(&repo, &["--agent", "alice", "leave"]).0, 0);
    assert_eq!(run_parley(&repo, &["--agent", "done-owner", "leave"]).0, 0);

    // Default incremental board (without opt-in flag) preserves task-write-only delta behavior (empty).
    let (code, def_out, err) = run_parley(
        &repo,
        &["--format", "json", "board", "--since", &cursor0.to_string()],
    );
    assert_eq!(code, 0, "stderr={err}");
    let def_board: Value = serde_json::from_str(&def_out).unwrap();
    assert!(collect_ids(&def_board).is_empty(), "{def_board}");

    // Opt-in `--include-unattended-changes` surfaces `T-ALICE` (unattended=true), skips `T-STEADY` and `T-DONE`.
    let (code, opt_out, err) = run_parley(
        &repo,
        &[
            "--format",
            "json",
            "board",
            "--since",
            &cursor0.to_string(),
            "--include-unattended-changes",
            "--all",
        ],
    );
    assert_eq!(code, 0, "stderr={err}");
    let opt_board: Value = serde_json::from_str(&opt_out).unwrap();
    assert_eq!(collect_ids(&opt_board), vec!["T-ALICE"]);
    assert_eq!(
        opt_board["columns"][0]["entries"][0]["unattended"],
        json!(true)
    );

    let cursor1 = opt_board["next_cursor"].as_i64().unwrap();

    // 2. Owner return (`join`) flips `T-ALICE` back (`unattended=false`).
    assert_eq!(run_parley(&repo, &["--agent", "alice", "join"]).0, 0);
    let (code, ret_out, err) = run_parley(
        &repo,
        &[
            "--format",
            "json",
            "board",
            "--since",
            &cursor1.to_string(),
            "--include-unattended-changes",
        ],
    );
    assert_eq!(code, 0, "stderr={err}");
    let ret_board: Value = serde_json::from_str(&ret_out).unwrap();
    assert_eq!(collect_ids(&ret_board), vec!["T-ALICE"]);
    assert!(!ret_board["columns"][0]["entries"][0]["unattended"]
        .as_bool()
        .unwrap_or(false));
    let cursor2 = ret_board["next_cursor"].as_i64().unwrap();

    // 3. Expiry transitions `alice` -> `expired` and surfaces `T-ALICE` again (`unattended=true`).
    {
        let conn = rusqlite::Connection::open(&db_path).unwrap();
        conn.execute(
            "UPDATE sessions SET lease_expires_at = '2020-01-01T00:00:00Z' WHERE agent_id = 'alice'",
            [],
        )
        .unwrap();
    }
    let (code, exp_out, err) = run_parley(
        &repo,
        &[
            "--format",
            "json",
            "board",
            "--since",
            &cursor2.to_string(),
            "--include-unattended-changes",
        ],
    );
    assert_eq!(code, 0, "stderr={err}");
    let exp_board: Value = serde_json::from_str(&exp_out).unwrap();
    assert_eq!(collect_ids(&exp_board), vec!["T-ALICE"]);
    assert_eq!(
        exp_board["columns"][0]["entries"][0]["unattended"],
        json!(true)
    );
    let cursor3 = exp_board["next_cursor"].as_i64().unwrap();

    // 4. Dedup + `--owner` filter + lossless tied-seq & distinct-seq pagination.
    assert_eq!(run_parley(&repo, &["--agent", "multi", "join"]).0, 0);
    for id in ["T-M1", "T-M2", "T-M3"] {
        assert_eq!(
            run_parley(
                &repo,
                &[
                    "--agent",
                    "multi",
                    "task",
                    "add",
                    "--id",
                    id,
                    "--title",
                    id,
                    "--owner",
                    "multi",
                    "--status",
                    "in_progress",
                ]
            )
            .0,
            0
        );
    }
    let page_start = latest_seq();

    // Update `T-M1` AND have `multi` leave -> `T-M1`, `T-M2`, `T-M3` all share `session.left` seq S1
    // (with `T-M1` deduplicated cleanly to once!). Then update `T-STEADY` at S2 > S1.
    assert_eq!(
        run_parley(
            &repo,
            &[
                "--agent",
                "multi",
                "task",
                "update",
                "T-M1",
                "--title",
                "T-M1 updated",
            ]
        )
        .0,
        0
    );
    assert_eq!(run_parley(&repo, &["--agent", "multi", "leave"]).0, 0);
    assert_eq!(
        run_parley(
            &repo,
            &[
                "--agent",
                "steady",
                "task",
                "update",
                "T-STEADY",
                "--title",
                "Steady updated",
            ]
        )
        .0,
        0
    );

    // Owner filter `--owner multi` excludes `T-STEADY` and shows each `multi` task exactly once.
    let (code, owner_out, err) = run_parley(
        &repo,
        &[
            "--format",
            "json",
            "board",
            "--since",
            &page_start.to_string(),
            "--include-unattended-changes",
            "--owner",
            "multi",
        ],
    );
    assert_eq!(code, 0, "stderr={err}");
    let mut owner_ids = collect_ids(&serde_json::from_str(&owner_out).unwrap());
    owner_ids.sort();
    assert_eq!(owner_ids, vec!["T-M1", "T-M2", "T-M3"]);

    // Lossless pagination via MCP `parley_board` with `limit=2` over `[T-M1(S1), T-M2(S1), T-M3(S1), T-STEADY(S2)]`:
    // First page must expand tied seq S1 to keep M1, M2, M3 together (`has_more=true`), second page returns T-STEADY (`has_more=false`).
    let mut collected = Vec::new();
    let mut next_since = page_start.max(cursor3);
    let resps = mcp_session(
        &repo,
        &["--agent", "mcp-board", "mcp"],
        &[mcp_call(
            1,
            "parley_board",
            json!({
                "since_seq": next_since,
                "include_unattended_changes": true,
                "limit": 2,
                "format": "json"
            }),
        )],
    );
    let p1: Value = serde_json::from_str(mcp_text(&resps[0]).trim()).unwrap();
    let p1_ids = collect_ids(&p1);
    assert_eq!(p1["has_more"], json!(true), "{p1}");
    assert_eq!(p1_ids.len(), 3, "tied seq group must not drop M3: {p1}");
    collected.extend(p1_ids);
    next_since = p1["next_cursor"].as_i64().unwrap();

    let (code, p2_out, err) = run_parley(
        &repo,
        &[
            "--format",
            "json",
            "board",
            "--since",
            &next_since.to_string(),
            "--include-unattended-changes",
            "--limit",
            "2",
        ],
    );
    assert_eq!(code, 0, "stderr={err}");
    let p2: Value = serde_json::from_str(&p2_out).unwrap();
    assert!(!p2["has_more"].as_bool().unwrap_or(false), "{p2}");
    let p2_ids = collect_ids(&p2);
    assert_eq!(p2_ids, vec!["T-STEADY"]);
    collected.extend(p2_ids);
    collected.sort();
    assert_eq!(collected, vec!["T-M1", "T-M2", "T-M3", "T-STEADY"]);

    // Distinct-seq multi-page pagination (`limit=1` across two separate updates) drops zero items.
    let distinct_start = latest_seq();
    assert_eq!(
        run_parley(
            &repo,
            &["--agent", "steady", "task", "update", "T-M1", "--status", "open"]
        )
        .0,
        0
    );
    assert_eq!(
        run_parley(
            &repo,
            &["--agent", "steady", "task", "update", "T-M2", "--status", "open"]
        )
        .0,
        0
    );
    let (code, d1_out, _) = run_parley(
        &repo,
        &[
            "--format",
            "json",
            "board",
            "--since",
            &distinct_start.to_string(),
            "--limit",
            "1",
        ],
    );
    assert_eq!(code, 0);
    let d1: Value = serde_json::from_str(&d1_out).unwrap();
    assert_eq!(d1["has_more"], json!(true));
    assert_eq!(collect_ids(&d1), vec!["T-M1"]);
    let d1_cursor = d1["next_cursor"].as_i64().unwrap();
    let (code, d2_out, _) = run_parley(
        &repo,
        &[
            "--format",
            "json",
            "board",
            "--since",
            &d1_cursor.to_string(),
            "--limit",
            "1",
        ],
    );
    assert_eq!(code, 0);
    let d2: Value = serde_json::from_str(&d2_out).unwrap();
    assert!(!d2["has_more"].as_bool().unwrap_or(false));
    assert_eq!(collect_ids(&d2), vec!["T-M2"]);
}
