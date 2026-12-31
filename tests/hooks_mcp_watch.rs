mod common;
#[allow(unused_imports)]
use common::*;

#[test]
fn test_durable_promote_and_fresh_store_ingest() {
    let (_tmp, main_repo, _wt_auth) = setup_repo_with_worktree();

    let (code, out, _) = run_parley(
        &main_repo,
        &[
            "--format",
            "json",
            "--agent",
            "agy",
            "fact",
            "db.engine",
            "Use SQLite WAL mode",
        ],
    );
    assert_eq!(code, 0);
    let fact: Value = serde_json::from_str(&out).unwrap();
    let fact_id = fact["id"].as_str().unwrap();

    let (code, _, _) = run_parley(&main_repo, &["--agent", "agy", "promote", fact_id]);
    assert_eq!(code, 0);
    assert!(main_repo.join(".parley/decisions/db-engine.md").is_file());

    // Delete live store completely and run brief on a fresh DB -> should ingest durable file!
    let live_store = main_repo.join(".git/parley");
    std::fs::remove_dir_all(&live_store).unwrap();

    let (code, out, _) = run_parley(
        &main_repo,
        &["--format", "json", "--agent", "codex", "brief"],
    );
    assert_eq!(code, 0);
    let brief: Value = serde_json::from_str(&out).unwrap();
    let facts = brief["facts"].as_array().unwrap();
    assert!(
        facts
            .iter()
            .any(|f| f["key"] == "db.engine" && f["statement"] == "Use SQLite WAL mode"),
        "expected ingested durable fact, got {facts:?}"
    );
}

#[test]
fn test_stdio_mcp_server_end_to_end() {
    let (_tmp, main_repo, _wt_auth) = setup_repo_with_worktree();

    let mut child = parley_command()
        .current_dir(&main_repo)
        .env_remove("PARLEY_AGENT_ID")
        .env_remove("PARLEY_DIR")
        .args([
            "--agent",
            "mcp-agent",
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
        .expect("spawn parley mcp");

    let mut stdin = child.stdin.take().unwrap();
    let stdout = child.stdout.take().unwrap();
    let mut reader = BufReader::new(stdout);

    fn send_and_recv(
        stdin: &mut std::process::ChildStdin,
        reader: &mut BufReader<std::process::ChildStdout>,
        req: Value,
    ) -> Value {
        writeln!(stdin, "{}", serde_json::to_string(&req).unwrap()).unwrap();
        stdin.flush().unwrap();
        let mut line = String::new();
        reader.read_line(&mut line).unwrap();
        serde_json::from_str(&line).expect("valid json-rpc response")
    }

    let init_resp = send_and_recv(
        &mut stdin,
        &mut reader,
        json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {}
        }),
    );
    assert_eq!(init_resp["result"]["serverInfo"]["name"], "parley");

    writeln!(
        stdin,
        "{}",
        json!({"jsonrpc":"2.0","method":"notifications/initialized"})
    )
    .unwrap();
    stdin.flush().unwrap();

    let tools_resp = send_and_recv(
        &mut stdin,
        &mut reader,
        json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "tools/list",
            "params": {}
        }),
    );
    let tools = tools_resp["result"]["tools"].as_array().unwrap();
    assert_eq!(tools.len(), 13);

    let brief_resp = send_and_recv(
        &mut stdin,
        &mut reader,
        json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "tools/call",
            "params": { "name": "parley_brief", "arguments": { "summary": "MCP test" } }
        }),
    );
    assert_eq!(brief_resp["result"]["isError"], false);
    assert_eq!(mcp_json(&brief_resp)["agent_id"], "mcp-agent");

    let claim_resp = send_and_recv(
        &mut stdin,
        &mut reader,
        json!({
            "jsonrpc": "2.0",
            "id": 4,
            "method": "tools/call",
            "params": {
                "name": "parley_claim",
                "arguments": { "action": "acquire", "globs": ["src/auth/**", "resource:gate"], "intent": "MCP edit" }
            }
        }),
    );
    assert_eq!(claim_resp["result"]["isError"], false);

    let task_resp = send_and_recv(
        &mut stdin,
        &mut reader,
        json!({
            "jsonrpc": "2.0",
            "id": 5,
            "method": "tools/call",
            "params": {
                "name": "parley_task",
                "arguments": { "action": "upsert", "kind": "request", "title": "Add horn SFX", "scope": ["src/audio/**"], "repro_cmd": "cargo test" }
            }
        }),
    );
    assert_eq!(task_resp["result"]["isError"], false);

    let fact_resp = send_and_recv(
        &mut stdin,
        &mut reader,
        json!({
            "jsonrpc": "2.0",
            "id": 6,
            "method": "tools/call",
            "params": {
                "name": "parley_fact",
                "arguments": { "key": "mcp.ok", "statement": "MCP stdio verified", "pinned": true }
            }
        }),
    );
    assert_eq!(fact_resp["result"]["isError"], false);

    let msg_resp = send_and_recv(
        &mut stdin,
        &mut reader,
        json!({
            "jsonrpc": "2.0",
            "id": 7,
            "method": "tools/call",
            "params": {
                "name": "parley_message",
                "arguments": { "to": ["#all"], "kind": "info", "body": "Hello peers", "thread_id": "t-1" }
            }
        }),
    );
    assert_eq!(msg_resp["result"]["isError"], false);

    let prop_resp = send_and_recv(
        &mut stdin,
        &mut reader,
        json!({
            "jsonrpc": "2.0",
            "id": 8,
            "method": "tools/call",
            "params": {
                "name": "parley_propose",
                "arguments": { "action": "create", "title": "Align API", "body": "Use v2 endpoint" }
            }
        }),
    );
    assert_eq!(prop_resp["result"]["isError"], false);

    let handoff_resp = send_and_recv(
        &mut stdin,
        &mut reader,
        json!({
            "jsonrpc": "2.0",
            "id": 9,
            "method": "tools/call",
            "params": {
                "name": "parley_handoff",
                "arguments": { "action": "create", "summary": "Ready for pickup" }
            }
        }),
    );
    assert_eq!(handoff_resp["result"]["isError"], false);

    let res_brief = send_and_recv(
        &mut stdin,
        &mut reader,
        json!({
            "jsonrpc": "2.0",
            "id": 10,
            "method": "resources/read",
            "params": { "uri": "parley://brief" }
        }),
    );
    assert!(res_brief["result"]["contents"][0]["text"]
        .as_str()
        .unwrap()
        .contains("mcp.ok"));

    let res_props = send_and_recv(
        &mut stdin,
        &mut reader,
        json!({
            "jsonrpc": "2.0",
            "id": 11,
            "method": "resources/read",
            "params": { "uri": "parley://proposals/open" }
        }),
    );
    assert!(res_props["result"]["contents"][0]["text"]
        .as_str()
        .unwrap()
        .contains("Align API"));

    let leave_resp = send_and_recv(
        &mut stdin,
        &mut reader,
        json!({
            "jsonrpc": "2.0",
            "id": 12,
            "method": "tools/call",
            "params": { "name": "parley_leave", "arguments": {} }
        }),
    );
    assert_eq!(mcp_json(&leave_resp)["released_claims"], 1);

    drop(stdin);
    let status = child.wait().unwrap();
    assert!(status.success());
}

#[test]
fn test_mcp_dynamic_workspace_routing() {
    let tmp = TempDir::new().unwrap();
    let neutral_cwd = tmp.path().join("neutral");
    let repo_a = tmp.path().join("repo-a");
    let repo_b = tmp.path().join("repo-b");
    std::fs::create_dir_all(&neutral_cwd).unwrap();
    std::fs::create_dir_all(&repo_a).unwrap();
    std::fs::create_dir_all(&repo_b).unwrap();

    git(&repo_a, &["init", "-b", "main"]);
    git(
        &repo_a,
        &[
            "remote",
            "add",
            "origin",
            "https://github.com/org/alpha.git",
        ],
    );
    git(&repo_b, &["init", "-b", "main"]);
    git(
        &repo_b,
        &["remote", "add", "origin", "https://github.com/org/beta.git"],
    );

    let mut child = parley_command()
        .current_dir(&neutral_cwd)
        .env_remove("PARLEY_AGENT_ID")
        .env_remove("PARLEY_DIR")
        .args([
            "--agent",
            "global-agy",
            "--harness",
            "antigravity",
            "--format",
            "json",
            "mcp",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn parley mcp");

    let mut stdin = child.stdin.take().unwrap();
    let stdout = child.stdout.take().unwrap();
    let mut reader = BufReader::new(stdout);

    fn send_and_recv(
        stdin: &mut std::process::ChildStdin,
        reader: &mut BufReader<std::process::ChildStdout>,
        req: Value,
    ) -> Value {
        writeln!(stdin, "{}", serde_json::to_string(&req).unwrap()).unwrap();
        stdin.flush().unwrap();
        let mut line = String::new();
        reader.read_line(&mut line).unwrap();
        serde_json::from_str(&line).expect("valid json-rpc response")
    }

    // Initialize with rootUri pointing to repo_a.
    let root_uri = format!("file://{}", repo_a.display());
    let init_resp = send_and_recv(
        &mut stdin,
        &mut reader,
        json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": { "rootUri": root_uri }
        }),
    );
    assert_eq!(init_resp["result"]["serverInfo"]["name"], "parley");

    // Record fact using session root (repo_a).
    let fact_a = send_and_recv(
        &mut stdin,
        &mut reader,
        json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "tools/call",
            "params": {
                "name": "parley_fact",
                "arguments": { "key": "repo.name", "statement": "Alpha repo" }
            }
        }),
    );
    assert_eq!(fact_a["result"]["isError"], false);

    // Explicitly route next call to repo_b via `workspace`.
    let fact_b = send_and_recv(
        &mut stdin,
        &mut reader,
        json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "tools/call",
            "params": {
                "name": "parley_fact",
                "arguments": {
                    "workspace": repo_b.to_string_lossy(),
                    "key": "repo.name",
                    "statement": "Beta repo"
                }
            }
        }),
    );
    assert_eq!(fact_b["result"]["isError"], false);

    // Brief on repo_a vs repo_b confirms clean per-project isolation.
    let brief_a = send_and_recv(
        &mut stdin,
        &mut reader,
        json!({
            "jsonrpc": "2.0",
            "id": 4,
            "method": "tools/call",
            "params": { "name": "parley_brief", "arguments": {} }
        }),
    );
    assert!(mcp_json(&brief_a)["project_id"]
        .as_str()
        .unwrap()
        .starts_with("alpha-"));
    assert_eq!(mcp_json(&brief_a)["facts"][0]["statement"], "Alpha repo");

    let brief_b = send_and_recv(
        &mut stdin,
        &mut reader,
        json!({
            "jsonrpc": "2.0",
            "id": 5,
            "method": "tools/call",
            "params": {
                "name": "parley_brief",
                "arguments": { "workspace": repo_b.to_string_lossy() }
            }
        }),
    );
    assert!(mcp_json(&brief_b)["project_id"]
        .as_str()
        .unwrap()
        .starts_with("beta-"));
    assert_eq!(mcp_json(&brief_b)["facts"][0]["statement"], "Beta repo");

    drop(stdin);
    let status = child.wait().unwrap();
    assert!(status.success());
}

#[test]
fn test_watch_once_snapshot() {
    let tmp = TempDir::new().unwrap();
    let repo = tmp.path().join("repo");
    std::fs::create_dir_all(repo.join("src")).unwrap();
    git(&repo, &["init", "-b", "main"]);
    git(&repo, &["config", "user.email", "test@example.com"]);
    git(&repo, &["config", "user.name", "Test User"]);
    std::fs::write(repo.join("src/lib.rs"), "pub fn ok() {}\n").unwrap();
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "-m", "init"]);

    assert_eq!(
        run_parley(
            &repo,
            &["--agent", "watcher-peer", "--harness", "claude", "brief"]
        )
        .0,
        0
    );
    assert_eq!(
        run_parley(&repo, &["--agent", "watcher-peer", "claim", "src/**"]).0,
        0
    );
    assert_eq!(
        run_parley(
            &repo,
            &[
                "--agent",
                "watcher-peer",
                "fact",
                "build.green",
                "cargo test passes",
                "--pinned"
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
                "watcher-peer",
                "propose",
                "create",
                "--title",
                "Adopt watch TUI",
                "--body",
                "Monitor live decisions via parley watch"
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
                "watcher-peer",
                "task",
                "add",
                "--id",
                "T-WATCH",
                "--title",
                "Watch board item",
                "--status",
                "in_progress",
                "--owner",
                "watcher-peer"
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
                "watcher-peer",
                "task",
                "note",
                "T-WATCH",
                "Running integration checks"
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
                "watcher-peer",
                "act",
                "push",
                "branch:main",
                "--sha",
                "abc9999",
                "--note",
                "Pushed watch update"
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
                "watcher-peer",
                "msg",
                "--to",
                "#all",
                "--thread",
                "t1",
                "Ready for review"
            ]
        )
        .0,
        0
    );

    let (code, json_out, stderr) = run_parley(&repo, &["--format", "json", "watch", "--once"]);
    assert_eq!(code, 0, "stderr={stderr}");
    let snap: Value = serde_json::from_str(&json_out).unwrap();
    assert!(!snap["sessions"].as_array().unwrap().is_empty());
    assert!(!snap["claims"].as_array().unwrap().is_empty());
    assert!(!snap["facts"].as_array().unwrap().is_empty());
    assert!(!snap["proposals"].as_array().unwrap().is_empty());
    assert!(!snap["messages"].as_array().unwrap().is_empty());
    assert!(!snap["recent_events"].as_array().unwrap().is_empty());
    assert_eq!(snap["board"]["total_open"], 1);
    assert!(
        !snap["task_notes"]["T-WATCH"].as_array().unwrap().is_empty(),
        "expected task notes for T-WATCH in watch snapshot: {snap}"
    );
    assert_eq!(snap["recent_actions"][0]["kind"], "push");

    let (code, md_out, stderr) = run_parley(&repo, &["watch", "--once"]);
    assert_eq!(code, 0, "stderr={stderr}");
    assert!(md_out.contains("## parley watch"));
    assert!(md_out.contains("### Peers & Claims"));
    assert!(md_out.contains("### Proposals & Decisions"));
    assert!(md_out.contains("### Pinned & Active Facts"));
    assert!(md_out.contains("### Recent Conversations"));
    assert!(md_out.contains("### Task Board"));
    assert!(md_out.contains("Running integration checks"));
    assert!(md_out.contains("### Recent External Actions"));
    assert!(md_out.contains("branch:main"));
}

#[test]
fn test_mcp_initialize_auto_joins_only_in_enabled_repo() {
    let tmp = TempDir::new().unwrap();
    let repo = init_plain_repo(&tmp);
    let store_dir = repo.join(".git").join("parley");

    // Not enabled: handshake succeeds, but no instructions and no store side effects.
    let result = mcp_initialize(&repo, "claude-code");
    assert_eq!(result["serverInfo"]["name"], "parley");
    assert!(result.get("instructions").is_none(), "{result}");
    assert!(!store_dir.join("state.db").exists());

    // Merely using the CLI (which creates the live store) is not an opt-in.
    status_json(&repo);
    assert!(store_dir.join("state.db").exists());
    let result = mcp_initialize(&repo, "claude-code");
    assert!(result.get("instructions").is_none(), "{result}");
    assert!(active_session_ids(&status_json(&repo)).is_empty());

    // `parley enable` is enough (no scaffolding needed).
    let (code, out, err) = run_parley(&repo, &["--format", "json", "enable"]);
    assert_eq!(code, 0, "stderr={err}");
    let en: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(en["enabled"], true);
    assert_eq!(en["reason"], "enabled_marker");

    let result = mcp_initialize(&repo, "claude-code");
    let instructions = result["instructions"].as_str().expect("instructions");
    assert!(instructions.contains("parley_brief"), "{instructions}");
    let st = status_json(&repo);
    let ids = active_session_ids(&st);
    assert_eq!(ids.len(), 1, "{ids:?}");
    assert!(ids[0].starts_with("claude-code-"), "{ids:?}");
    assert!(
        instructions.contains(&ids[0]),
        "instructions should name the agent: {instructions}"
    );

    // A second client sees the first as an active peer.
    let result = mcp_initialize(&repo, "codex-mcp-client");
    let instructions = result["instructions"].as_str().unwrap();
    assert!(instructions.contains(&ids[0]), "{instructions}");
    let ids = active_session_ids(&status_json(&repo));
    assert!(ids.iter().any(|i| i.starts_with("codex-")), "{ids:?}");

    // `parley disable` silences auto-join even though the store exists.
    let (code, out, _) = run_parley(&repo, &["--format", "json", "disable"]);
    assert_eq!(code, 0);
    let en: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(en["enabled"], false);
    let result = mcp_initialize(&repo, "cursor-vscode");
    assert!(result.get("instructions").is_none(), "{result}");
    let ids = active_session_ids(&status_json(&repo));
    assert!(!ids.iter().any(|i| i.starts_with("cursor-")), "{ids:?}");

    // `parley init` re-enables.
    assert_eq!(run_parley(&repo, &["init"]).0, 0);
    assert!(store_dir.join("enabled").exists());
    assert!(!store_dir.join("disabled").exists());
}

/// Puts a stand-in `git` first on PATH that writes down every call. It then runs the real
/// git, or fails like git does when `works` is false.
#[cfg(unix)]
struct LoggedGit {
    path: String,
    log: std::path::PathBuf,
}

#[cfg(unix)]
impl LoggedGit {
    fn new(dir: &Path, works: bool) -> Self {
        use std::os::unix::fs::PermissionsExt;
        let find = Command::new("/bin/sh")
            .args(["-c", "command -v git"])
            .output()
            .unwrap();
        let real = String::from_utf8(find.stdout).unwrap();
        let then = if works {
            format!("exec '{}' \"$@\"", real.trim())
        } else {
            "echo 'fatal: stand-in failure' >&2; exit 128".to_string()
        };
        let bin_dir = dir.join(if works { "git-logged" } else { "git-failing" });
        std::fs::create_dir_all(&bin_dir).unwrap();
        let log = bin_dir.join("calls.log");
        let program = bin_dir.join("git");
        let script = format!(
            "#!/bin/sh\nprintf '%s\\n' \"$*\" >> '{}'\n{then}\n",
            log.display()
        );
        std::fs::write(&program, script).unwrap();
        std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
        let rest = std::env::var("PATH").unwrap_or_default();
        Self {
            path: format!("{}:{rest}", bin_dir.display()),
            log,
        }
    }

    /// Runs one hook as `claude-me`; returns its result and the git calls it made, without
    /// the leading `-C <folder>`.
    fn hook(&self, dir: &Path, hook: &[&str]) -> ((i32, String, String), Vec<String>) {
        let _ = std::fs::remove_file(&self.log);
        let mut args = vec!["--agent", "claude-me", "--harness", "claude-code", "hook"];
        args.extend(hook);
        let result = run_parley_env(dir, &args, &[("PATH", &self.path)]);
        let calls = std::fs::read_to_string(&self.log)
            .unwrap_or_default()
            .lines()
            .map(|call| call.splitn(3, ' ').nth(2).unwrap_or(call).to_string())
            .collect();
        (result, calls)
    }
}

const EVERY_HOOK: [&[&str]; 7] = [
    &["session-start"],
    &["pre-tool"],
    &["pre-edit", "--file", "src/a.rs"],
    &["notification", "--reason", "waiting"],
    &["stop"],
    &["pre-commit"],
    &["session-end"],
];

#[cfg(unix)]
#[test]
fn test_no_hook_asks_git_the_same_question_twice() {
    let (tmp, no_origin, worktree) = setup_repo_with_worktree();
    let with_origin = init_plain_repo(&tmp);
    let url = "https://github.com/example/demo.git";
    git(&with_origin, &["remote", "add", "origin", url]);
    let no_git = tmp.path().join("plain-folder");
    std::fs::create_dir_all(&no_git).unwrap();
    let logged = LoggedGit::new(tmp.path(), true);

    let mut repeated = Vec::new();
    for (name, dir) in [
        ("with origin", &with_origin),
        ("no origin", &no_origin),
        ("linked worktree", &worktree),
        ("no git", &no_git),
    ] {
        let (code, _, err) = run_parley(dir, &["init"]);
        assert_eq!(code, 0, "{name}: {err}");
        for hook in EVERY_HOOK {
            let ((code, out, err), calls) = logged.hook(dir, hook);
            assert_eq!(code, 0, "{name}, {hook:?}: {err}");
            if hook == ["session-start"] {
                assert!(out.contains("claude-me"), "{name}: hooks are off: {out}");
            }
            assert!(err.is_empty(), "{name}, {hook:?}: {err}");
            assert!(!calls.is_empty(), "{name}, {hook:?}: git was not logged");
            let mut distinct = calls.clone();
            distinct.sort();
            distinct.dedup();
            if distinct.len() != calls.len() {
                repeated.push(format!("{name}, {}: {calls:#?}", hook[0]));
            }
        }
    }
    assert!(repeated.is_empty(), "{}", repeated.join("\n"));
}

#[cfg(unix)]
#[test]
fn test_hooks_stay_silent_and_create_nothing_when_git_fails() {
    let tmp = TempDir::new().unwrap();
    let repo = init_plain_repo(&tmp);
    assert_eq!(run_parley(&repo, &["init"]).0, 0);
    let failing = LoggedGit::new(tmp.path(), false);
    for hook in EVERY_HOOK {
        let ((code, out, err), calls) = failing.hook(&repo, hook);
        assert_eq!((code, out.as_str()), (0, ""), "{hook:?}: {err}");
        assert!(!calls.is_empty(), "{hook:?}: the stand-in was not used");
    }
    assert!(!repo.join(".parley").exists(), "no second store");
    assert!(active_session_ids(&status_json(&repo)).is_empty());
}

#[test]
fn test_pre_edit_hook_runs_only_where_parley_is_enabled() {
    let tmp = TempDir::new().unwrap();
    let repo = init_plain_repo(&tmp);
    let db = repo.join(".git").join("parley").join("state.db");
    let me = ["--agent", "claude-me", "--harness", "claude-code"];
    let pre_edit = |extra: &[&str]| {
        let mut args = me.to_vec();
        args.extend(["hook", "pre-edit", "--file", "src/a.rs"]);
        args.extend(extra);
        run_parley(&repo, &args)
    };
    let silent = |state: &str| {
        for extra in [&[][..], &["--block"][..]] {
            let (code, out, err) = pre_edit(extra);
            let got = (code, out.as_str(), err.as_str());
            assert_eq!(got, (0, "", ""), "{state}, {extra:?}");
        }
    };

    // Enabled, but nobody has used it yet: there are no claims, so there is nothing to open.
    assert_eq!(run_parley(&repo, &["enable"]).0, 0);
    assert!(!db.exists());
    silent("enabled without a store");
    assert!(!db.exists(), "the check should not create a store");

    let peer = ["--agent", "codex-peer", "--harness", "codex"];
    let claim = [&peer[..], &["claim", "src/a.rs"]].concat();
    assert_eq!(run_parley(&repo, &claim).0, 0);
    let (code, out, err) = pre_edit(&[]);
    assert_eq!(code, 0, "{err}");
    assert!(out.contains("codex-peer"), "{out}");
    assert_eq!(pre_edit(&["--block"]).0, 3);

    assert_eq!(run_parley(&repo, &["disable"]).0, 0);
    assert!(db.is_file(), "disabling keeps the store");
    silent("disabled");

    // Any parley command creates a store, so a store alone does not mean "enabled".
    std::fs::remove_file(repo.join(".git").join("parley").join("disabled")).unwrap();
    silent("never enabled");
}

#[test]
fn test_hook_silent_when_solo_and_active_when_enabled() {
    let tmp = TempDir::new().unwrap();
    let repo = init_plain_repo(&tmp);
    let fake_home = tmp.path().join("parley-home");
    std::fs::create_dir_all(&fake_home).unwrap();
    let home_str = fake_home.to_string_lossy().into_owned();
    let store_dir = repo.join(".git").join("parley");

    // On an unenabled solo repo: every hook exits 0 with empty stdout and creates no .git/parley.
    for args in [
        &["hook", "session-start"][..],
        &["hook", "pre-edit", "--file", "src/a.rs"][..],
        &["hook", "stop"][..],
        &["hook", "session-end"][..],
    ] {
        let (code, out, err) = run_parley_env(&repo, args, &[("PARLEY_HOME", &home_str)]);
        assert_eq!(code, 0, "args={args:?} stderr={err}");
        assert!(
            out.is_empty(),
            "expected silent output for {args:?}, got: {out}"
        );
        assert!(!store_dir.exists(), ".git/parley should not be created");
    }

    // Enable repo and have peer acquire exclusive claim + send message.
    assert_eq!(
        run_parley_env(&repo, &["enable"], &[("PARLEY_HOME", &home_str)]).0,
        0
    );
    assert_eq!(
        run_parley_env(
            &repo,
            &[
                "--agent",
                "codex-peer",
                "--harness",
                "codex",
                "claim",
                "src/a.rs",
                "--intent",
                "Editing a.rs"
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
                "codex-peer",
                "--harness",
                "codex",
                "msg",
                "--allow-unknown-recipient",
                "--to",
                "@claude-me",
                "Heads up"
            ],
            &[("PARLEY_HOME", &home_str)],
        )
        .0,
        0
    );

    // session-start surfaces active peer brief.
    let (code, start_out, err) = run_parley_env(
        &repo,
        &[
            "--agent",
            "claude-me",
            "--harness",
            "claude-code",
            "hook",
            "session-start",
        ],
        &[("PARLEY_HOME", &home_str)],
    );
    assert_eq!(code, 0, "stderr={err}");
    assert!(start_out.contains("codex-peer"), "{start_out}");

    // Reset cursor via fresh peer msg so `stop` detects unread message.
    assert_eq!(
        run_parley_env(
            &repo,
            &[
                "--agent",
                "codex-peer",
                "--harness",
                "codex",
                "msg",
                "--to",
                "@claude-me",
                "Ping before stop"
            ],
            &[("PARLEY_HOME", &home_str)],
        )
        .0,
        0
    );

    // pre-edit warns without --block, fails with exit 3 on --block.
    let (code, warn_out, _) = run_parley_env(
        &repo,
        &[
            "--agent",
            "claude-me",
            "--harness",
            "claude-code",
            "hook",
            "pre-edit",
            "--file",
            "src/a.rs",
        ],
        &[("PARLEY_HOME", &home_str)],
    );
    assert_eq!(code, 0);
    assert!(warn_out.contains("codex-peer"), "{warn_out}");

    let (code_block, _, _) = run_parley_env(
        &repo,
        &[
            "--agent",
            "claude-me",
            "--harness",
            "claude-code",
            "hook",
            "pre-edit",
            "--file",
            "src/a.rs",
            "--block",
        ],
        &[("PARLEY_HOME", &home_str)],
    );
    assert_eq!(code_block, 3);

    // stop surfaces unread messages.
    let (code, stop_out, _) = run_parley_env(
        &repo,
        &[
            "--agent",
            "claude-me",
            "--harness",
            "claude-code",
            "hook",
            "stop",
        ],
        &[("PARLEY_HOME", &home_str)],
    );
    assert_eq!(code, 0);
    assert!(stop_out.contains("unread"), "{stop_out}");

    // session-end leaves cleanly.
    let (code, _, _) = run_parley_env(
        &repo,
        &[
            "--agent",
            "claude-me",
            "--harness",
            "claude-code",
            "hook",
            "session-end",
        ],
        &[("PARLEY_HOME", &home_str)],
    );
    assert_eq!(code, 0);
    assert!(!active_session_ids(&status_json(&repo)).contains(&"claude-me".to_string()));
}

#[test]
fn test_setup_global_rules_and_claude_hooks_roundtrip() {
    let tmp = TempDir::new().unwrap();
    let fake_home = tmp.path().join("home");
    std::fs::create_dir_all(fake_home.join(".claude")).unwrap();
    std::fs::create_dir_all(fake_home.join(".codex")).unwrap();
    std::fs::create_dir_all(fake_home.join(".gemini/config")).unwrap();
    std::fs::create_dir_all(fake_home.join(".cursor")).unwrap();

    // Pre-populate user rules & custom Claude hook that must be preserved.
    std::fs::write(fake_home.join(".claude/CLAUDE.md"), "# User Claude Rules\n").unwrap();
    std::fs::write(fake_home.join(".codex/AGENTS.md"), "# User Codex Rules\n").unwrap();
    std::fs::write(fake_home.join(".gemini/GEMINI.md"), "# User Gemini Rules\n").unwrap();
    std::fs::write(
        fake_home.join(".claude/settings.json"),
        r#"{
  "theme": "dark",
  "hooks": {
    "PreToolUse": [
      {
        "matcher": "Bash",
        "hooks": [{ "type": "command", "command": "custom-bash-guard" }]
      }
    ]
  }
}"#,
    )
    .unwrap();

    let home_str = fake_home.to_string_lossy().into_owned();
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

    for rel in [".claude/CLAUDE.md", ".codex/AGENTS.md", ".gemini/GEMINI.md"] {
        let content = std::fs::read_to_string(fake_home.join(rel)).unwrap();
        assert!(content.contains("# User "), "{rel}: {content}");
        assert!(
            content.contains("<!-- parley:start -->"),
            "{rel}: {content}"
        );
    }
    let cursor_rule = std::fs::read_to_string(fake_home.join(".cursor/rules/parley.mdc")).unwrap();
    assert!(cursor_rule.contains("alwaysApply: true"));
    assert!(cursor_rule.contains("<!-- parley:start -->"));

    let settings: Value = serde_json::from_str(
        &std::fs::read_to_string(fake_home.join(".claude/settings.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(settings["theme"], "dark");
    assert!(settings["hooks"]["SessionStart"].is_array());
    assert!(settings["hooks"]["Stop"].is_array());
    assert!(settings["hooks"]["SessionEnd"].is_array());
    let pre_tool = settings["hooks"]["PreToolUse"].as_array().unwrap();
    assert_eq!(pre_tool.len(), 3, "{pre_tool:?}");

    let (code, doc_out, _) = run_parley(
        tmp.path(),
        &[
            "--format", "json", "doctor", "--global", "--home", &home_str,
        ],
    );
    assert_eq!(code, 0);
    let doc: Value = serde_json::from_str(&doc_out).unwrap();
    let harnesses = doc["harnesses"].as_array().unwrap();
    assert!(harnesses.iter().all(|h| h["global_rule_installed"] == true));
    let claude = harnesses
        .iter()
        .find(|h| h["harness"] == "claude-code")
        .unwrap();
    assert_eq!(claude["global_hooks_configured"], true);

    // Uninstall removes Parley rules and hooks while keeping user content & custom hooks.
    assert_eq!(
        run_parley(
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
        )
        .0,
        0
    );
    for (rel, expected) in [
        (".claude/CLAUDE.md", "# User Claude Rules"),
        (".codex/AGENTS.md", "# User Codex Rules"),
        (".gemini/GEMINI.md", "# User Gemini Rules"),
    ] {
        let content = std::fs::read_to_string(fake_home.join(rel)).unwrap();
        assert!(content.contains(expected), "{rel}: {content}");
        assert!(!content.contains("parley:start"), "{rel}: {content}");
    }
    assert!(!fake_home.join(".cursor/rules/parley.mdc").exists());

    let settings_after: Value = serde_json::from_str(
        &std::fs::read_to_string(fake_home.join(".claude/settings.json")).unwrap(),
    )
    .unwrap();
    let pre_after = settings_after["hooks"]["PreToolUse"].as_array().unwrap();
    assert_eq!(pre_after.len(), 1);
    assert_eq!(pre_after[0]["matcher"], "Bash");
    assert_eq!(
        settings_after["hooks"]["SessionStart"]
            .as_array()
            .unwrap()
            .len(),
        0
    );
    assert_eq!(settings_after["hooks"]["Stop"].as_array().unwrap().len(), 0);

    // `--no-global-rules --no-global-hooks` skips installing rules and hooks.
    let home_skip = tmp.path().join("home-skip");
    std::fs::create_dir_all(&home_skip).unwrap();
    let skip_str = home_skip.to_string_lossy().into_owned();
    assert_eq!(
        run_parley(
            tmp.path(),
            &[
                "setup",
                "--claude",
                "--cursor",
                "--no-global-rules",
                "--no-global-hooks",
                "--home",
                &skip_str,
                "--no-install-bin",
                "--bin-path",
                "/usr/local/bin/parley",
            ],
        )
        .0,
        0
    );
    assert!(!home_skip.join(".claude/CLAUDE.md").exists());
    assert!(!home_skip.join(".claude/settings.json").exists());
    assert!(!home_skip.join(".cursor/rules/parley.mdc").exists());
}

#[test]
fn test_discover_and_mcp_skip_disabled_repos() {
    let tmp = TempDir::new().unwrap();
    let repo = init_plain_repo(&tmp);
    let fake_home = tmp.path().join("parley-home");
    std::fs::create_dir_all(&fake_home).unwrap();
    let home_str = fake_home.to_string_lossy().into_owned();
    let repo_canon = std::fs::canonicalize(&repo)
        .unwrap()
        .to_string_lossy()
        .into_owned();

    // Enable repo and initialize via MCP so it gets registered in registry.json.
    assert_eq!(
        run_parley_env(&repo, &["enable"], &[("PARLEY_HOME", &home_str)]).0,
        0
    );
    let mut mcp_enable = parley_command()
        .current_dir(&repo)
        .env("PARLEY_HOME", &home_str)
        .arg("mcp")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    {
        let mut stdin = mcp_enable.stdin.take().unwrap();
        let stdout = mcp_enable.stdout.take().unwrap();
        let mut reader = BufReader::new(stdout);
        let req = json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": { "clientInfo": { "name": "codex" } }
        });
        writeln!(stdin, "{}", serde_json::to_string(&req).unwrap()).unwrap();
        stdin.flush().unwrap();
        let mut line = String::new();
        reader.read_line(&mut line).unwrap();
    }
    let _ = mcp_enable.wait();

    let (code, disc_before, _) = run_parley_env(
        &repo,
        &["--format", "json", "discover", "--all"],
        &[("PARLEY_HOME", &home_str)],
    );
    assert_eq!(code, 0);
    let before_arr: Value = serde_json::from_str(&disc_before).unwrap();
    assert!(before_arr
        .as_array()
        .unwrap()
        .iter()
        .any(|p| p["repo_root"] == repo_canon));

    // Disable repo: discover --all AND MCP initialize from `/` must no longer advertise it.
    assert_eq!(
        run_parley_env(&repo, &["disable"], &[("PARLEY_HOME", &home_str)]).0,
        0
    );
    let (code, disc_after, _) = run_parley_env(
        &repo,
        &["--format", "json", "discover", "--all"],
        &[("PARLEY_HOME", &home_str)],
    );
    assert_eq!(code, 0);
    let after_arr: Value = serde_json::from_str(&disc_after).unwrap();
    assert!(!after_arr
        .as_array()
        .unwrap()
        .iter()
        .any(|p| p["repo_root"] == repo_canon));

    let mut mcp_root = parley_command()
        .current_dir("/")
        .env("PARLEY_HOME", &home_str)
        .arg("mcp")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut line = String::new();
    {
        let mut stdin = mcp_root.stdin.take().unwrap();
        let stdout = mcp_root.stdout.take().unwrap();
        let mut reader = BufReader::new(stdout);
        let req = json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": { "clientInfo": { "name": "antigravity" } }
        });
        writeln!(stdin, "{}", serde_json::to_string(&req).unwrap()).unwrap();
        stdin.flush().unwrap();
        reader.read_line(&mut line).unwrap();
    }
    let _ = mcp_root.wait();
    let root_resp: Value = serde_json::from_str(&line).unwrap();
    let root_instr = root_resp["result"]["instructions"].as_str().unwrap_or("");
    assert!(!root_instr.contains(&repo_canon), "{root_instr}");
}

#[test]
fn test_durable_writes_and_ingest_without_git_root() {
    let tmp = TempDir::new().unwrap();
    let coord_dir = tmp.path().join("coord-non-git");
    let store_dir = tmp.path().join("store");
    std::fs::create_dir_all(&coord_dir).unwrap();
    let store_str = store_dir.to_string_lossy().into_owned();

    let (code, task_out, err) = run_parley_env(
        &coord_dir,
        &[
            "--format",
            "json",
            "--agent",
            "coord-agent",
            "task",
            "add",
            "--id",
            "T-NONGIT",
            "--title",
            "Track non-git task",
            "--durable",
        ],
        &[("PARLEY_DIR", &store_str)],
    );
    assert_eq!(code, 0, "stderr={err}");
    let task_val: Value = serde_json::from_str(&task_out).unwrap();
    assert_eq!(task_val["durable"], true);
    let task_dp = task_val["durable_path"].as_str().unwrap();
    assert!(
        std::path::Path::new(task_dp).is_file(),
        "expected durable task file at {task_dp}"
    );
    assert!(coord_dir.join(".parley/tasks/t-nongit.md").is_file());

    let (code, fact_out, err) = run_parley_env(
        &coord_dir,
        &[
            "--format",
            "json",
            "--agent",
            "coord-agent",
            "fact",
            "non-git.rule",
            "Durable facts work outside git",
            "--durable",
        ],
        &[("PARLEY_DIR", &store_str)],
    );
    assert_eq!(code, 0, "stderr={err}");
    let fact_val: Value = serde_json::from_str(&fact_out).unwrap();
    let fact_dp = fact_val["durable_path"].as_str().unwrap();
    assert!(std::path::Path::new(fact_dp).is_file());
    assert!(coord_dir
        .join(".parley/decisions/non-git-rule.md")
        .is_file());

    // Delete the live SQLite DB and verify brief re-ingests from `.parley/` without git.
    let db_path = store_dir.join("state.db");
    assert!(db_path.is_file());
    std::fs::remove_file(&db_path).unwrap();

    let (code, brief_out, err) = run_parley_env(
        &coord_dir,
        &["--format", "json", "--agent", "reader", "brief"],
        &[("PARLEY_DIR", &store_str)],
    );
    assert_eq!(code, 0, "stderr={err}");
    let brief_val: Value = serde_json::from_str(&brief_out).unwrap();
    assert!(
        brief_val["tasks"]
            .as_array()
            .unwrap()
            .iter()
            .any(|t| t["id"] == "T-NONGIT"),
        "expected re-ingested task: {brief_val}"
    );
    assert!(
        brief_val["facts"]
            .as_array()
            .unwrap()
            .iter()
            .any(|f| f["key"] == "non-git.rule"),
        "expected re-ingested fact: {brief_val}"
    );
}

#[test]
fn test_session_start_hook_no_ack_and_init_hooks() {
    let tmp = TempDir::new().unwrap();
    let repo = init_plain_repo(&tmp);
    let fake_home = tmp.path().join("parley-home");
    std::fs::create_dir_all(&fake_home).unwrap();
    let home_str = fake_home.to_string_lossy().into_owned();

    assert_eq!(
        run_parley_env(&repo, &["init", "--hooks"], &[("PARLEY_HOME", &home_str)]).0,
        0
    );
    let claude_settings = std::fs::read_to_string(repo.join(".claude/settings.json")).unwrap();
    assert!(
        claude_settings.contains("parley hook session-start --harness claude-code\""),
        "a start of a session marks nothing as read: {claude_settings}"
    );

    // Send a direct message to claude-peer.
    assert_eq!(
        run_parley_env(
            &repo,
            &[
                "--agent",
                "codex-peer",
                "--harness",
                "codex",
                "msg",
                "--allow-unknown-recipient",
                "--to",
                "@claude-peer",
                "Do not drop me",
            ],
            &[("PARLEY_HOME", &home_str)],
        )
        .0,
        0
    );

    // Short SessionStart hook prints context WITHOUT advancing claude-peer's read cursor.
    let (code, hook_out, err) = run_parley_env(
        &repo,
        &[
            "--agent",
            "claude-peer",
            "--harness",
            "claude-code",
            "hook",
            "session-start",
        ],
        &[("PARLEY_HOME", &home_str)],
    );
    assert_eq!(code, 0, "stderr={err}");
    assert!(hook_out.contains("Do not drop me"), "{hook_out}");

    // Subsequent interactive delta brief still sees the message unread.
    let (code, brief_out, err) = run_parley_env(
        &repo,
        &[
            "--format",
            "json",
            "--agent",
            "claude-peer",
            "--harness",
            "claude-code",
            "brief",
            "--mode",
            "delta",
        ],
        &[("PARLEY_HOME", &home_str)],
    );
    assert_eq!(code, 0, "stderr={err}");
    let brief_val: Value = serde_json::from_str(&brief_out).unwrap();
    assert!(
        brief_val["unread_messages"]
            .as_array()
            .unwrap()
            .iter()
            .any(|m| m["body"] == "Do not drop me"),
        "expected unread message after hook session-start: {brief_val}"
    );

    // Explicit `--ack` opts in to advancing cursor.
    assert_eq!(
        run_parley_env(
            &repo,
            &[
                "--agent",
                "codex-peer",
                "--harness",
                "codex",
                "msg",
                "--to",
                "@claude-peer",
                "Ack via opt-in",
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
                "claude-peer",
                "--harness",
                "claude-code",
                "hook",
                "session-start",
                "--ack",
            ],
            &[("PARLEY_HOME", &home_str)],
        )
        .0,
        0
    );
    let (code, after_ack_out, _) = run_parley_env(
        &repo,
        &[
            "--format",
            "json",
            "--agent",
            "claude-peer",
            "--harness",
            "claude-code",
            "brief",
            "--mode",
            "delta",
        ],
        &[("PARLEY_HOME", &home_str)],
    );
    assert_eq!(code, 0);
    let after_ack: Value = serde_json::from_str(&after_ack_out).unwrap();
    assert!(after_ack["unread_messages"].as_array().unwrap().is_empty());
}

#[test]
fn test_sticky_mcp_identity_whoami_export_and_same_worktree_takeover_hint() {
    let tmp = TempDir::new().unwrap();
    let neutral = tmp.path().join("neutral");
    let repo = tmp.path().join("repo");
    std::fs::create_dir_all(&neutral).unwrap();
    std::fs::create_dir_all(&repo).unwrap();
    git(&repo, &["init", "-b", "main"]);
    git(&repo, &["config", "user.email", "test@example.com"]);
    git(&repo, &["config", "user.name", "Test User"]);
    std::fs::write(repo.join("README.md"), "# Identity\n").unwrap();
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "-m", "init"]);

    assert_eq!(run_parley(&repo, &["init"]).0, 0);

    // 1. `parley whoami` and `parley whoami --export` match and avoid writing a session.
    let (code, who_json, err) =
        run_parley(&repo, &["--format", "json", "--harness", "codex", "whoami"]);
    assert_eq!(code, 0, "stderr={err}");
    let who_val: Value = serde_json::from_str(&who_json).unwrap();
    let expected_id = who_val["agent_id"].as_str().unwrap().to_string();
    assert_eq!(who_val["harness"], "codex");

    let (code, export_out, err) = run_parley(&repo, &["--harness", "codex", "whoami", "--export"]);
    assert_eq!(code, 0, "stderr={err}");
    assert!(export_out.contains(&format!("export PARLEY_AGENT_ID='{expected_id}'")));
    assert!(export_out.contains("export PARLEY_HARNESS='codex'"));

    // 2. Sticky MCP connection: first tool call binds agent_id/harness/workspace for later empty calls.
    let mut child = parley_command()
        .current_dir(&neutral)
        .env_remove("PARLEY_AGENT_ID")
        .env_remove("PARLEY_DIR")
        .env_remove("PARLEY_HARNESS")
        .args(["--format", "json", "mcp"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn parley mcp");

    let mut stdin = child.stdin.take().unwrap();
    let stdout = child.stdout.take().unwrap();
    let mut reader = BufReader::new(stdout);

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
        "params": {}
    }));
    let b1 = send(json!({
        "jsonrpc": "2.0",
        "id": 2,
        "method": "tools/call",
        "params": {
            "name": "parley_brief",
            "arguments": {
                "workspace": repo.to_string_lossy(),
                "agent_id": "sticky-claude",
                "harness": "claude-code",
                "mode": "full"
            }
        }
    }));
    assert_eq!(b1["result"]["isError"], false);
    assert_eq!(mcp_json(&b1)["agent_id"], "sticky-claude");

    // Second call omits workspace, agent_id, and harness and must inherit all three.
    let b2 = send(json!({
        "jsonrpc": "2.0",
        "id": 3,
        "method": "tools/call",
        "params": {
            "name": "parley_brief",
            "arguments": {}
        }
    }));
    assert_eq!(b2["result"]["isError"], false);
    assert_eq!(mcp_json(&b2)["agent_id"], "sticky-claude");

    drop(stdin);
    let _ = child.wait();

    // 3. Overlapping exclusive claim against an inactive identity in the same worktree emits a takeover hint.
    std::fs::create_dir_all(repo.join(".parley")).unwrap();
    std::fs::write(
        repo.join(".parley/config.toml"),
        "[leases]\nsession_ttl_seconds = 1\nclaim_ttl_seconds = 60\nstale_grace_seconds = 600\n",
    )
    .unwrap();

    assert_eq!(
        run_parley(&repo, &["--agent", "stale-other", "claim", "src/shared.rs"]).0,
        0
    );
    std::thread::sleep(std::time::Duration::from_millis(2100));

    let (code, claim_out, err) = run_parley(
        &repo,
        &[
            "--format",
            "json",
            "--agent",
            "codex-worker",
            "claim",
            "src/shared.rs",
        ],
    );
    assert_eq!(code, 0, "stderr={err}");
    let claim_val: Value = serde_json::from_str(&claim_out).unwrap();
    let hints = claim_val["takeover_hints"].as_array().unwrap();
    assert!(
        hints.iter().any(|h| {
            let s = h.as_str().unwrap_or("");
            s.contains("stale-other") && s.contains("--force")
        }),
        "expected same-worktree takeover hint mentioning stale-other and --force, got: {claim_val}"
    );
}

#[test]
fn test_watch_unread_message_lag_lapsed_claims_and_registry_active_peers() {
    let tmp = TempDir::new().unwrap();
    let home = tmp.path().join("home");
    let home_str = home.to_string_lossy().into_owned();
    let repo = tmp.path().join("repo");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(&repo).unwrap();
    git(&repo, &["init", "-b", "main"]);
    git(&repo, &["config", "user.email", "test@example.com"]);
    git(&repo, &["config", "user.name", "Test User"]);
    std::fs::write(repo.join("README.md"), "# Watch Lag\n").unwrap();
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "-m", "init"]);

    assert_eq!(
        run_parley_env(&repo, &["init"], &[("PARLEY_HOME", &home_str)]).0,
        0
    );

    // 1. Alice joins (`brief`), then Bob posts a fact (non-message event).
    // Alice's lag stays `ok` (non-message events don't inflate lag) and spend has no `-` prefix.
    assert_eq!(
        run_parley_env(
            &repo,
            &["--agent", "alice", "brief"],
            &[("PARLEY_HOME", &home_str)]
        )
        .0,
        0
    );
    assert_eq!(
        run_parley_env(
            &repo,
            &["--agent", "bob", "fact", "build.ok", "Green build"],
            &[("PARLEY_HOME", &home_str)]
        )
        .0,
        0
    );

    let (code, md1, err) =
        run_parley_env(&repo, &["watch", "--once"], &[("PARLEY_HOME", &home_str)]);
    assert_eq!(code, 0, "stderr={err}");
    assert!(
        !md1.contains("spend `-"),
        "spend should not carry a leading minus prefix:\n{md1}"
    );
    let alice_line1 = md1
        .lines()
        .find(|l| l.contains("**alice**"))
        .expect("alice line in watch --once");
    assert!(
        alice_line1.contains("lag: `ok`"),
        "expected lag `ok` after non-message fact event, got: {alice_line1}"
    );

    // 2. Bob sends a message to `@alice` -> lag shows `1 msg`.
    assert_eq!(
        run_parley_env(
            &repo,
            &["--agent", "bob", "msg", "--to", "@alice", "Please review"],
            &[("PARLEY_HOME", &home_str)]
        )
        .0,
        0
    );
    let (code, md2, err) =
        run_parley_env(&repo, &["watch", "--once"], &[("PARLEY_HOME", &home_str)]);
    assert_eq!(code, 0, "stderr={err}");
    let alice_line2 = md2
        .lines()
        .find(|l| l.contains("**alice**"))
        .expect("alice line in watch --once");
    assert!(
        alice_line2.contains("lag: `1 msg`"),
        "expected lag `1 msg`, got: {alice_line2}"
    );

    // 3. Past session & claim TTL within stale grace: claim shows `lapsed`, discover reports 0 active_peers.
    assert_eq!(
        run_parley_env(
            &repo,
            &["--agent", "alice", "leave"],
            &[("PARLEY_HOME", &home_str)]
        )
        .0,
        0
    );
    std::fs::create_dir_all(repo.join(".parley")).unwrap();
    std::fs::write(
        repo.join(".parley/config.toml"),
        "[leases]\nsession_ttl_seconds = 1\nclaim_ttl_seconds = 1\nstale_grace_seconds = 60\n",
    )
    .unwrap();
    assert_eq!(
        run_parley_env(
            &repo,
            &["--agent", "bob", "claim", "src/watch_me.rs"],
            &[("PARLEY_HOME", &home_str)]
        )
        .0,
        0
    );
    std::thread::sleep(std::time::Duration::from_millis(2100));

    let (code, md3, err) =
        run_parley_env(&repo, &["watch", "--once"], &[("PARLEY_HOME", &home_str)]);
    assert_eq!(code, 0, "stderr={err}");
    let bob_line = md3
        .lines()
        .find(|l| l.contains("**bob**"))
        .expect("bob line in watch --once");
    assert!(
        bob_line.contains("lapsed]"),
        "expected lapsed claim indicator for stale claim, got: {bob_line}"
    );

    let (code, disc_out, err) = run_parley_env(
        &repo,
        &["--format", "json", "discover"],
        &[("PARLEY_HOME", &home_str)],
    );
    assert_eq!(code, 0, "stderr={err}");
    let projects: Value = serde_json::from_str(&disc_out).unwrap();
    let repo_canon = std::fs::canonicalize(&repo)
        .unwrap()
        .to_string_lossy()
        .into_owned();
    let entry = projects
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["repo_root"] == repo_canon)
        .expect("repo entry in discover");
    assert_eq!(
        entry["active_peers"], 0,
        "lapsed sessions within grace should not count as active_peers: {entry}"
    );
}

#[test]
fn test_upgrade_notifications_schema_guard_operator_cmd_and_mcp_reexec() {
    let tmp = TempDir::new().unwrap();
    let repo = tmp.path().join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    git(&repo, &["init", "-b", "main"]);
    git(&repo, &["config", "user.email", "test@example.com"]);
    git(&repo, &["config", "user.name", "Test User"]);
    std::fs::write(repo.join("README.md"), "# Upgrades\n").unwrap();
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "-m", "init"]);

    assert_eq!(
        run_parley_env(
            &repo,
            &["init"],
            &[
                ("PARLEY_BUILD_ID", "0.5.1 (old11111)"),
                ("PARLEY_BUILD_RANK", "0001"),
            ],
        )
        .0,
        0
    );

    // 1. Old build joins, then new build opens store -> records `parley.upgraded`.
    assert_eq!(
        run_parley_env(
            &repo,
            &["--agent", "peer-old", "join"],
            &[
                ("PARLEY_BUILD_ID", "0.5.1 (old11111)"),
                ("PARLEY_BUILD_RANK", "0001"),
            ],
        )
        .0,
        0
    );
    assert_eq!(
        run_parley_env(
            &repo,
            &["--agent", "peer-new", "join"],
            &[
                ("PARLEY_BUILD_ID", "0.5.2 (new22222)"),
                ("PARLEY_BUILD_RANK", "0002"),
            ],
        )
        .0,
        0
    );

    let (code, watch_json, err) = run_parley_env(
        &repo,
        &["--format", "json", "watch", "--once"],
        &[
            ("PARLEY_BUILD_ID", "0.5.2 (new22222)"),
            ("PARLEY_BUILD_RANK", "0002"),
        ],
    );
    assert_eq!(code, 0, "stderr={err}");
    let watch_val: Value = serde_json::from_str(&watch_json).unwrap();
    assert!(
        watch_val["recent_events"]
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e["type"] == "parley.upgraded"),
        "expected parley.upgraded event in watch: {watch_val}"
    );

    // 2. Old build running `brief` receives a `parley_upgraded` reality warning.
    let (code, old_brief_out, err) = run_parley_env(
        &repo,
        &["--format", "json", "--agent", "peer-old", "brief"],
        &[
            ("PARLEY_BUILD_ID", "0.5.1 (old11111)"),
            ("PARLEY_BUILD_RANK", "0001"),
        ],
    );
    assert_eq!(code, 0, "stderr={err}");
    let old_brief: Value = serde_json::from_str(&old_brief_out).unwrap();
    assert!(
        old_brief["reality_warnings"]
            .as_array()
            .unwrap()
            .iter()
            .any(|w| w["kind"] == "parley_upgraded"),
        "expected parley_upgraded reality warning for old build: {old_brief}"
    );

    // 3. `parley upgrade --notify` lists outdated sessions and broadcasts a `#all` notice.
    let (code, up_json, err) = run_parley_env(
        &repo,
        &["--format", "json", "upgrade", "--notify"],
        &[
            ("PARLEY_BUILD_ID", "0.5.2 (new22222)"),
            ("PARLEY_BUILD_RANK", "0002"),
        ],
    );
    assert_eq!(code, 0, "stderr={err}");
    let up_val: Value = serde_json::from_str(&up_json).unwrap();
    assert_eq!(up_val["notified"], true);
    assert!(
        up_val["outdated_sessions"]
            .as_array()
            .unwrap()
            .iter()
            .any(|s| s["agent_id"] == "peer-old"),
        "expected peer-old in outdated_sessions: {up_val}"
    );

    // 4. Schema guard refuses incompatible future stores before modifying anything.
    {
        let isolated_repo = tmp.path().join("schema_guard_repo");
        std::fs::create_dir_all(&isolated_repo).unwrap();
        git(&isolated_repo, &["init", "-b", "main"]);
        git(
            &isolated_repo,
            &["config", "user.email", "test@example.com"],
        );
        git(&isolated_repo, &["config", "user.name", "Test User"]);
        std::fs::write(isolated_repo.join("README.md"), "# Guard\n").unwrap();
        git(&isolated_repo, &["add", "."]);
        git(&isolated_repo, &["commit", "-m", "init"]);
        assert_eq!(run_parley(&isolated_repo, &["init"]).0, 0);

        let store = Store::open(&isolated_repo.join(".git/parley"), Config::default()).unwrap();
        store.set_meta("min_compatible_schema", "99").unwrap();
        drop(store);

        let (code, _, err) = run_parley(&isolated_repo, &["status"]);
        assert_eq!(
            code, 2,
            "expected exit code 2 on schema guard, stderr={err}"
        );
        assert!(
            err.contains("schema v99"),
            "expected schema v99 error message, got: {err}"
        );
    }

    // 5. Unix in-place MCP server reload when on-disk binary changes.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;

        let mcp_repo = tmp.path().join("mcp_reexec_repo");
        std::fs::create_dir_all(&mcp_repo).unwrap();
        git(&mcp_repo, &["init", "-b", "main"]);
        git(&mcp_repo, &["config", "user.email", "test@example.com"]);
        git(&mcp_repo, &["config", "user.name", "Test User"]);
        std::fs::write(mcp_repo.join("README.md"), "# Reexec\n").unwrap();
        git(&mcp_repo, &["add", "."]);
        git(&mcp_repo, &["commit", "-m", "init"]);
        assert_eq!(run_parley(&mcp_repo, &["init"]).0, 0);

        let bin_dir = tmp.path().join("bin");
        std::fs::create_dir_all(&bin_dir).unwrap();
        let live_bin = bin_dir.join("parley-live");
        let tmp_bin1 = bin_dir.join("parley-live.tmp1");
        std::fs::copy(bin(), &tmp_bin1).unwrap();
        std::fs::set_permissions(&tmp_bin1, std::fs::Permissions::from_mode(0o755)).unwrap();
        std::fs::rename(&tmp_bin1, &live_bin).unwrap();

        let mut child = parley_command_for(Path::new(&live_bin))
            .current_dir(&mcp_repo)
            .env_remove("PARLEY_AGENT_ID")
            .env_remove("PARLEY_DIR")
            .args(["--format", "json", "mcp"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn copied mcp binary");

        let mut stdin = child.stdin.take().unwrap();
        let mut reader = BufReader::new(child.stdout.take().unwrap());
        let mut send_and_read =
            |rdr: &mut BufReader<std::process::ChildStdout>, req: Value| -> Value {
                writeln!(stdin, "{}", serde_json::to_string(&req).unwrap()).unwrap();
                stdin.flush().unwrap();
                let mut line = String::new();
                rdr.read_line(&mut line).unwrap();
                serde_json::from_str(&line).expect("valid json-rpc response")
            };

        let _ = send_and_read(
            &mut reader,
            json!({
                "jsonrpc": "2.0",
                "id": 1,
                "method": "initialize",
                "params": {}
            }),
        );
        let b1 = send_and_read(
            &mut reader,
            json!({
                "jsonrpc": "2.0",
                "id": 2,
                "method": "tools/call",
                "params": {
                    "name": "parley_brief",
                    "arguments": {
                        "agent_id": "reexec-peer",
                        "harness": "claude-code",
                        "mode": "full"
                    }
                }
            }),
        );
        assert_eq!(b1["result"]["isError"], false);
        assert_eq!(mcp_json(&b1)["agent_id"], "reexec-peer");

        // Atomically replace binary on disk (new inode).
        let tmp_bin2 = bin_dir.join("parley-live.tmp2");
        std::fs::copy(bin(), &tmp_bin2).unwrap();
        std::fs::set_permissions(&tmp_bin2, std::fs::Permissions::from_mode(0o755)).unwrap();
        std::fs::rename(&tmp_bin2, &live_bin).unwrap();

        // Ping completes, then server re-execs itself and emits `notifications/tools/list_changed`.
        let ping_resp = send_and_read(
            &mut reader,
            json!({
                "jsonrpc": "2.0",
                "id": 3,
                "method": "ping",
                "params": {}
            }),
        );
        assert_eq!(ping_resp["id"], 3);

        let mut notif_line = String::new();
        reader.read_line(&mut notif_line).unwrap();
        let notif: Value = serde_json::from_str(&notif_line).unwrap();
        assert_eq!(notif["method"], "notifications/tools/list_changed");

        // Next call on the same open stdio pipe keeps the bound `reexec-peer` identity!
        let b2 = send_and_read(
            &mut reader,
            json!({
                "jsonrpc": "2.0",
                "id": 4,
                "method": "tools/call",
                "params": {
                    "name": "parley_brief",
                    "arguments": {}
                }
            }),
        );
        assert_eq!(b2["result"]["isError"], false);
        assert_eq!(mcp_json(&b2)["agent_id"], "reexec-peer");

        drop(stdin);
        let _ = child.wait();
    }
}

#[test]
fn test_blocked_session_notification_hook_preserves_claims_and_clears_on_progress() {
    let dir = TempDir::new().unwrap();
    let repo = init_plain_repo(&dir);

    // Enable Parley with short 2s leases (+1s grace) so setup avoids racing a 1s RFC3339 boundary.
    let (c, _, err) = run_parley(
        &repo,
        &["init", "--agent", "peer-claude", "--harness", "claude-code"],
    );
    assert_eq!(c, 0, "init failed: {err}");
    let parley_dir = repo.join(".parley");
    std::fs::create_dir_all(&parley_dir).unwrap();
    let cfg_path = parley_dir.join("config.toml");
    std::fs::write(
        &cfg_path,
        "[leases]\nsession_ttl_seconds = 2\nclaim_ttl_seconds = 2\nstale_grace_seconds = 1\n",
    )
    .unwrap();

    // peer-claude joins and claims a lane; coordinator joins too.
    let (c, _, err) = run_parley(
        &repo,
        &["--agent", "peer-claude", "--harness", "claude-code", "join"],
    );
    assert_eq!(c, 0, "join failed: {err}");
    let (c, _, err) = run_parley(
        &repo,
        &["--agent", "peer-claude", "claim", "src/browser.rs"],
    );
    assert_eq!(c, 0, "claim failed: {err}");
    let (c, _, err) = run_parley(&repo, &["--agent", "coord", "--harness", "codex", "brief"]);
    assert_eq!(c, 0, "coord initial brief failed: {err}");

    // Simulate Claude Code Notification hook with permission_prompt payload on stdin.
    let mut child = parley_command()
        .current_dir(&repo)
        .env_remove("PARLEY_AGENT_ID")
        .env_remove("PARLEY_DIR")
        .env_remove("PARLEY_HARNESS")
        .args([
            "--agent",
            "peer-claude",
            "--harness",
            "claude-code",
            "hook",
            "notification",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    {
        let mut stdin = child.stdin.take().unwrap();
        writeln!(
            stdin,
            "{}",
            json!({
                "notification_type": "permission_prompt",
                "message": "browser navigate needs site approval"
            })
        )
        .unwrap();
    }
    let out = child.wait_with_output().unwrap();
    assert!(
        out.status.success(),
        "hook notification failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(String::from_utf8_lossy(&out.stdout).trim().is_empty());

    // Wait past session_ttl_seconds (2s) + stale_grace_seconds (1s); blocked session and claim stay alive.
    std::thread::sleep(std::time::Duration::from_millis(3200));

    let (c, watch_md, err) = run_parley(&repo, &["watch", "--once"]);
    assert_eq!(c, 0, "watch failed: {err}");
    assert!(
        watch_md.contains("### Blocked on Human"),
        "expected Blocked on Human section in watch:\n{watch_md}"
    );
    assert!(
        watch_md.contains("waiting for approval: browser navigate needs site approval"),
        "expected blocked reason in watch:\n{watch_md}"
    );

    let (c, status_json_s, err) = run_parley(&repo, &["--format", "json", "status"]);
    assert_eq!(c, 0, "status json failed: {err}");
    let status_json: Value = serde_json::from_str(&status_json_s).unwrap();
    let claude_sess = status_json["sessions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["agent_id"] == "peer-claude")
        .unwrap();
    assert_eq!(claude_sess["status"], "blocked");
    let claude_claim = status_json["claims"]
        .as_array()
        .unwrap()
        .iter()
        .find(|cl| cl["agent_id"] == "peer-claude")
        .unwrap();
    assert_eq!(claude_claim["status"], "active");

    // Even in delta brief mode with no new messages, coordinator still sees the blocked peer.
    let (c, coord_brief_md, err) = run_parley(
        &repo,
        &[
            "--agent",
            "coord",
            "--harness",
            "codex",
            "brief",
            "--mode",
            "delta",
        ],
    );
    assert_eq!(c, 0, "coord delta brief failed: {err}");
    assert!(
        coord_brief_md.contains("### Blocked on Human") && coord_brief_md.contains("peer-claude"),
        "expected blocked peer in coordinator delta brief:\n{coord_brief_md}"
    );

    // Stop hook proves progress and clears blocked state back to active.
    let (c, _, err) = run_parley(
        &repo,
        &[
            "--agent",
            "peer-claude",
            "--harness",
            "claude-code",
            "hook",
            "stop",
        ],
    );
    assert_eq!(c, 0, "hook stop failed: {err}");
    let (c, status_after_s, err) = run_parley(&repo, &["--format", "json", "status"]);
    assert_eq!(c, 0, "status after stop failed: {err}");
    let status_after: Value = serde_json::from_str(&status_after_s).unwrap();
    let claude_after = status_after["sessions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["agent_id"] == "peer-claude")
        .unwrap();
    // With the 1-second lease of this test a loaded machine can let the session lapse
    // again before it is read back; what matters is that it is no longer blocked.
    assert!(
        matches!(claude_after["status"].as_str(), Some("active" | "stale")),
        "unblocked by progress: {claude_after}"
    );
    assert!(claude_after.get("blocked_reason").is_none());

    // CLI status --blocked / --unblocked works for non-Claude harnesses too.
    let (c, blocked_md, err) = run_parley(
        &repo,
        &[
            "--agent",
            "coord",
            "--harness",
            "codex",
            "status",
            "--blocked",
            "waiting on manual deploy check",
        ],
    );
    assert_eq!(c, 0, "status --blocked failed: {err}");
    assert!(blocked_md.contains("waiting on manual deploy check"));

    let (c, unblocked_s, err) = run_parley(
        &repo,
        &[
            "--format",
            "json",
            "--agent",
            "coord",
            "status",
            "--unblocked",
        ],
    );
    assert_eq!(c, 0, "status --unblocked failed: {err}");
    let unblocked: Value = serde_json::from_str(&unblocked_s).unwrap();
    let coord_sess = unblocked["sessions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["agent_id"] == "coord")
        .unwrap();
    assert!(
        matches!(coord_sess["status"].as_str(), Some("active" | "stale")),
        "unblocked: {coord_sess}"
    );
    assert!(coord_sess.get("blocked_reason").is_none());

    // Global setup installs the Notification hook in Claude settings and uninstall cleans it.
    let fake_home = dir.path().join("fake-home");
    std::fs::create_dir_all(&fake_home).unwrap();
    let home_str = fake_home.to_string_lossy().into_owned();
    let (c, _, err) = run_parley(
        &repo,
        &["setup", "--claude", "--home", &home_str, "--no-install-bin"],
    );
    assert_eq!(c, 0, "setup --claude failed: {err}");
    let settings: Value = serde_json::from_str(
        &std::fs::read_to_string(fake_home.join(".claude/settings.json")).unwrap(),
    )
    .unwrap();
    let notif = settings["hooks"]["Notification"].as_array().unwrap();
    assert_eq!(notif.len(), 1);
    assert_eq!(notif[0]["matcher"], "permission_prompt|idle_prompt");

    let (c, _, err) = run_parley(
        &repo,
        &[
            "setup",
            "--claude",
            "--uninstall",
            "--home",
            &home_str,
            "--no-install-bin",
        ],
    );
    assert_eq!(c, 0, "setup --uninstall failed: {err}");
    let settings_after: Value = serde_json::from_str(
        &std::fs::read_to_string(fake_home.join(".claude/settings.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(
        settings_after["hooks"]["Notification"]
            .as_array()
            .unwrap()
            .len(),
        0
    );
}

#[test]
fn test_pre_tool_hook_action_claims_check_alias_and_intent_messages() {
    let dir = TempDir::new().unwrap();
    let repo = init_plain_repo(&dir);

    let (c, _, err) = run_parley(
        &repo,
        &["init", "--agent", "worker", "--harness", "claude-code"],
    );
    assert_eq!(c, 0, "init failed: {err}");
    let (c, _, err) = run_parley(
        &repo,
        &["--agent", "worker", "--harness", "claude-code", "brief"],
    );
    assert_eq!(c, 0, "worker brief failed: {err}");
    let (c, _, err) = run_parley(&repo, &["--agent", "coord", "--harness", "codex", "brief"]);
    assert_eq!(c, 0, "coord brief failed: {err}");

    // Nothing unread or newly claimed -> `hook pre-tool` is completely silent.
    let (c, pre_empty, err) = run_parley(
        &repo,
        &[
            "--agent",
            "worker",
            "--harness",
            "claude-code",
            "hook",
            "pre-tool",
        ],
    );
    assert_eq!(c, 0, "pre-tool empty failed: {err}");
    assert!(
        pre_empty.trim().is_empty(),
        "expected silent output, got: {pre_empty}"
    );

    // Peer claims an action key and sends a `kind=intent` announcement.
    let (c, _, err) = run_parley(
        &repo,
        &[
            "--agent",
            "coord",
            "claim",
            "action:merge-queue/pr-42",
            "--ttl",
            "60",
            "--intent",
            "submitting PR 42",
        ],
    );
    assert_eq!(c, 0, "action claim failed: {err}");
    let (c, _, err) = run_parley(
        &repo,
        &[
            "--agent",
            "coord",
            "msg",
            "--to",
            "worker",
            "--kind",
            "intent",
            "Taking merge-queue for PR 42",
        ],
    );
    assert_eq!(c, 0, "intent msg failed: {err}");

    // Now `hook pre-tool` alerts on both the intent message and the new claim without advancing cursor.
    let (c, pre_alert, err) = run_parley(
        &repo,
        &[
            "--agent",
            "worker",
            "--harness",
            "claude-code",
            "hook",
            "pre-tool",
        ],
    );
    assert_eq!(c, 0, "pre-tool alert failed: {err}");
    assert!(
        pre_alert.contains("PARLEY PRE-TOOL:")
            && pre_alert.contains("Taking merge-queue for PR 42")
            && pre_alert.contains("action:merge-queue/pr-42"),
        "expected unread intent & new claim in pre-tool alert, got:\n{pre_alert}"
    );

    // `claim --check` (alias for `--check-only`) detects the action conflict without creating a claim.
    let (c, check_json_s, err) = run_parley(
        &repo,
        &[
            "--format",
            "json",
            "--agent",
            "worker",
            "claim",
            "--check",
            "action:Merge-Queue/PR-42",
        ],
    );
    assert_eq!(c, 0, "claim --check failed: {err}");
    let check_json: Value = serde_json::from_str(&check_json_s).unwrap();
    assert!(check_json.get("claim").is_none());
    assert_eq!(check_json["conflicts"].as_array().unwrap().len(), 1);
    assert_eq!(
        check_json["conflicts"][0]["overlapping_globs"][0],
        "action:merge-queue/pr-42"
    );

    // Worker still gets the unread `intent` message on its next `brief` (hook did not ack it).
    let (c, brief_json_s, err) = run_parley(
        &repo,
        &[
            "--format",
            "json",
            "--agent",
            "worker",
            "--harness",
            "claude-code",
            "brief",
            "--mode",
            "delta",
        ],
    );
    assert_eq!(c, 0, "worker delta brief failed: {err}");
    let brief_json: Value = serde_json::from_str(&brief_json_s).unwrap();
    let msgs = brief_json["unread_messages"].as_array().unwrap();
    assert_eq!(msgs.len(), 1);
    assert_eq!(msgs[0]["kind"], "intent");
}

#[test]
fn test_batch_task_and_fact_upserts_cli_and_mcp() {
    let dir = TempDir::new().unwrap();
    let repo = init_plain_repo(&dir);

    let (c, _, err) = run_parley(&repo, &["--agent", "writer", "--harness", "codex", "join"]);
    assert_eq!(c, 0, "join failed: {err}");

    let tasks_file = dir.path().join("cards.jsonl");
    std::fs::write(
        &tasks_file,
        concat!(
            "{\"id\":\"b-1\",\"title\":\"Batch task 1\",\"status\":\"open\",\"owner\":\"writer\"}\n",
            "{\"id\":\"b-bad\",\"title\":\"Bad status\",\"status\":\"bogus\"}\n",
            "{\"id\":\"b-2\",\"title\":\"Batch task 2\",\"status\":\"in_progress\",\"scope\":[\"src/lib.rs\"]}\n",
        ),
    )
    .unwrap();
    let tasks_file_s = tasks_file.to_string_lossy().into_owned();
    let (c, task_batch_s, err) = run_parley(
        &repo,
        &[
            "--format",
            "json",
            "--agent",
            "writer",
            "task",
            "upsert",
            "--file",
            &tasks_file_s,
        ],
    );
    assert_eq!(c, 0, "task upsert --file failed: {err}");
    let task_batch: Value = serde_json::from_str(&task_batch_s).unwrap();
    assert_eq!(task_batch["succeeded"], 2);
    assert_eq!(task_batch["failed"], 1);
    assert_eq!(task_batch["results"][0]["ok"], true);
    assert_eq!(task_batch["results"][1]["ok"], false);
    assert_eq!(task_batch["results"][2]["ok"], true);

    // Only one session.joined event (no per-item session.renewed events from batch upserts).
    let (c, log_s, err) = run_parley(&repo, &["--format", "json", "log", "--type", "session.*"]);
    assert_eq!(c, 0, "log session events failed: {err}");
    let sess_events: Value = serde_json::from_str(&log_s).unwrap();
    assert_eq!(sess_events.as_array().unwrap().len(), 1);

    // Batch facts via `parley fact upsert --file` and `parley fact --file`.
    let facts_file = dir.path().join("facts.jsonl");
    std::fs::write(
        &facts_file,
        concat!(
            "{\"key\":\"batch.k1\",\"statement\":\"First batch fact\",\"pinned\":true}\n",
            "{\"key\":\"batch.k2\",\"statement\":\"Second batch fact\",\"scope\":[\"src/**\"]}\n",
        ),
    )
    .unwrap();
    let facts_file_s = facts_file.to_string_lossy().into_owned();
    let (c, fact_batch_s, err) = run_parley(
        &repo,
        &[
            "--format",
            "json",
            "--agent",
            "writer",
            "fact",
            "upsert",
            "--file",
            &facts_file_s,
        ],
    );
    assert_eq!(c, 0, "fact upsert --file failed: {err}");
    let fact_batch: Value = serde_json::from_str(&fact_batch_s).unwrap();
    assert_eq!(fact_batch["succeeded"], 2);
    assert_eq!(fact_batch["failed"], 0);

    // MCP `action="batch"` for both `parley_task` and `parley_fact`.
    let mut child = parley_command()
        .current_dir(&repo)
        .env_remove("PARLEY_AGENT_ID")
        .env_remove("PARLEY_DIR")
        .env_remove("PARLEY_HARNESS")
        .args(["--agent", "writer", "--format", "json", "mcp"])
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
                    "action": "batch",
                    "items": [
                        { "id": "b-3", "title": "MCP batch task" },
                        { "title": "Valid autogenerated id" }
                    ]
                }
            }
        })
    )
    .unwrap();
    stdin.flush().unwrap();
    line.clear();
    reader.read_line(&mut line).unwrap();
    let t_resp: Value = serde_json::from_str(&line).unwrap();
    assert_eq!(t_resp["result"]["isError"], false);
    assert_eq!(mcp_json(&t_resp)["succeeded"], 2);

    writeln!(
        stdin,
        "{}",
        json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "tools/call",
            "params": {
                "name": "parley_fact",
                "arguments": {
                    "action": "batch",
                    "items": [
                        { "key": "batch.k3", "statement": "MCP batch fact" }
                    ]
                }
            }
        })
    )
    .unwrap();
    stdin.flush().unwrap();
    line.clear();
    reader.read_line(&mut line).unwrap();
    let f_resp: Value = serde_json::from_str(&line).unwrap();
    assert_eq!(f_resp["result"]["isError"], false);
    assert_eq!(mcp_json(&f_resp)["succeeded"], 1);

    drop(stdin);
    let _ = child.wait();
}

#[test]
fn test_wait_watch_globs_wakes_on_leave_and_claim_expiry_and_surfaces_brief_warning() {
    let dir = TempDir::new().unwrap();
    let repo = init_plain_repo(&dir);

    // 1. Waiter watches `src/hot.rs`; owner releases via `parley leave`.
    let (c, _, err) = run_parley(&repo, &["--agent", "owner", "--harness", "codex", "join"]);
    assert_eq!(c, 0, "owner join failed: {err}");
    let (c, _, err) = run_parley(&repo, &["--agent", "owner", "claim", "src/hot.rs"]);
    assert_eq!(c, 0, "owner claim failed: {err}");
    let (c, b_s, err) = run_parley(
        &repo,
        &[
            "--format",
            "json",
            "--agent",
            "waiter",
            "--harness",
            "claude",
            "brief",
        ],
    );
    assert_eq!(c, 0, "waiter brief failed: {err}");
    let b_cursor = serde_json::from_str::<Value>(&b_s).unwrap()["next_cursor"]
        .as_i64()
        .unwrap();
    let since_arg = b_cursor.to_string();

    let repo_bg = repo.clone();
    let since_bg = since_arg.clone();
    let waiter_thread = std::thread::spawn(move || {
        run_parley(
            &repo_bg,
            &[
                "--format",
                "json",
                "--agent",
                "waiter",
                "wait",
                "--since-seq",
                &since_bg,
                "--watch-glob",
                "src/hot.rs",
                "--timeout",
                "8",
            ],
        )
    });

    std::thread::sleep(std::time::Duration::from_millis(250));
    let (c, _, err) = run_parley(&repo, &["--agent", "owner", "leave"]);
    assert_eq!(c, 0, "owner leave failed: {err}");

    let (wc, w_out, w_err) = waiter_thread.join().unwrap();
    assert_eq!(wc, 0, "wait after leave failed: {w_err}");
    let w_json: Value = serde_json::from_str(&w_out).unwrap();
    assert_eq!(w_json["woke_up"], true, "expected waiter to wake on leave");
    assert_eq!(w_json["released_claims"][0], "src/hot.rs");

    let (c, rel_log_s, err) = run_parley(
        &repo,
        &["--format", "json", "log", "--type", "claim.released"],
    );
    assert_eq!(c, 0, "log claim.released failed: {err}");
    let rel_log: Value = serde_json::from_str(&rel_log_s).unwrap();
    assert_eq!(rel_log.as_array().unwrap().len(), 1);
    assert_eq!(rel_log[0]["payload"]["reason"], "leave");
    assert_eq!(rel_log[0]["payload"]["globs"][0], "src/hot.rs");

    // 2. Short-TTL repo: claim expires naturally while waiter is sleeping -> waiter wakes and brief warns both peers.
    let dir2 = TempDir::new().unwrap();
    let repo2 = init_plain_repo(&dir2);
    let pdir2 = repo2.join(".parley");
    std::fs::create_dir_all(&pdir2).unwrap();
    std::fs::write(
        pdir2.join("config.toml"),
        "[leases]\nsession_ttl_seconds = 60\nclaim_ttl_seconds = 1\nstale_grace_seconds = 1\n",
    )
    .unwrap();

    let (c, _, err) = run_parley(
        &repo2,
        &["--agent", "holder", "--harness", "codex", "brief"],
    );
    assert_eq!(c, 0, "holder initial brief failed: {err}");
    let (c, _, err) = run_parley(&repo2, &["--agent", "holder", "claim", "src/expiring.rs"]);
    assert_eq!(c, 0, "holder claim failed: {err}");
    // Advance holder's cursor past claim.acquired while keeping claim active.
    let (c, _, err) = run_parley(&repo2, &["--agent", "holder", "brief"]);
    assert_eq!(c, 0, "holder second brief failed: {err}");

    let (c, w2_s, err) = run_parley(
        &repo2,
        &[
            "--format",
            "json",
            "--agent",
            "watcher",
            "--harness",
            "claude",
            "brief",
            "--scope",
            "src/expiring.rs",
        ],
    );
    assert_eq!(c, 0, "watcher brief failed: {err}");
    let w2_cursor = serde_json::from_str::<Value>(&w2_s).unwrap()["next_cursor"]
        .as_i64()
        .unwrap();
    let w2_since = w2_cursor.to_string();

    let repo2_bg = repo2.clone();
    let watcher_thread = std::thread::spawn(move || {
        run_parley(
            &repo2_bg,
            &[
                "--format",
                "json",
                "--agent",
                "watcher",
                "wait",
                "--since-seq",
                &w2_since,
                "--watch-glob",
                "src/expiring.rs",
                "--timeout",
                "8",
            ],
        )
    });

    let (wc2, w2_out, w2_err) = watcher_thread.join().unwrap();
    assert_eq!(wc2, 0, "wait after expiry failed: {w2_err}");
    let w2_json: Value = serde_json::from_str(&w2_out).unwrap();
    assert_eq!(
        w2_json["woke_up"], true,
        "expected waiter to wake on claim expiry"
    );
    assert_eq!(w2_json["released_claims"][0], "src/expiring.rs");

    let (c, exp_log_s, err) = run_parley(
        &repo2,
        &["--format", "json", "log", "--type", "claim.expired"],
    );
    assert_eq!(c, 0, "log claim.expired failed: {err}");
    let exp_log: Value = serde_json::from_str(&exp_log_s).unwrap();
    assert_eq!(exp_log.as_array().unwrap().len(), 1);
    assert_eq!(exp_log[0]["payload"]["agent_id"], "holder");
    assert_eq!(exp_log[0]["payload"]["globs"][0], "src/expiring.rs");

    // Owner gets `claim_expired`; watcher gets `peer_claim_expired`.
    let (c, holder_after_s, err) =
        run_parley(&repo2, &["--format", "json", "--agent", "holder", "brief"]);
    assert_eq!(c, 0, "holder brief after expiry failed: {err}");
    let holder_after: Value = serde_json::from_str(&holder_after_s).unwrap();
    assert!(
        holder_after["reality_warnings"]
            .as_array()
            .unwrap()
            .iter()
            .any(|w| w["kind"] == "claim_expired"),
        "expected claim_expired warning for holder: {holder_after}"
    );

    let (c, watcher_after_s, err) = run_parley(
        &repo2,
        &[
            "--format",
            "json",
            "--agent",
            "watcher",
            "brief",
            "--scope",
            "src/expiring.rs",
        ],
    );
    assert_eq!(c, 0, "watcher brief after expiry failed: {err}");
    let watcher_after: Value = serde_json::from_str(&watcher_after_s).unwrap();
    assert!(
        watcher_after["reality_warnings"]
            .as_array()
            .unwrap()
            .iter()
            .any(|w| w["kind"] == "peer_claim_expired"),
        "expected peer_claim_expired warning for watcher: {watcher_after}"
    );
}

#[test]
fn test_parley_ingest_dedup_attribution_and_http_mcp_endpoint() {
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::TcpStream;

    struct KillOnDrop(std::process::Child);
    impl Drop for KillOnDrop {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    fn http_roundtrip(
        addr: &str,
        method: &str,
        path: &str,
        auth: Option<&str>,
        session_id: Option<&str>,
        body: &str,
    ) -> (u16, Option<String>, String) {
        let mut stream = TcpStream::connect(addr).expect("connect to http mcp");
        stream
            .set_read_timeout(Some(std::time::Duration::from_secs(5)))
            .unwrap();
        let mut req = format!(
            "{method} {path} HTTP/1.1\r\nHost: {addr}\r\nContent-Length: {}\r\nConnection: close\r\n",
            body.len()
        );
        if let Some(tok) = auth {
            req.push_str(&format!("Authorization: Bearer {tok}\r\n"));
        }
        if let Some(sid) = session_id {
            req.push_str(&format!("Mcp-Session-Id: {sid}\r\n"));
        }
        req.push_str("\r\n");
        req.push_str(body);
        stream.write_all(req.as_bytes()).unwrap();
        stream.flush().unwrap();

        let mut raw = Vec::new();
        stream.read_to_end(&mut raw).unwrap();
        let raw_s = String::from_utf8_lossy(&raw).into_owned();
        let (hdr, resp_body) = raw_s.split_once("\r\n\r\n").unwrap();
        let mut lines = hdr.lines();
        let status_line = lines.next().unwrap();
        let status_code: u16 = status_line
            .split_whitespace()
            .nth(1)
            .unwrap()
            .parse()
            .unwrap();
        let mut resp_sid = None;
        for l in lines {
            if let Some((k, v)) = l.split_once(':') {
                if k.trim().eq_ignore_ascii_case("mcp-session-id") {
                    resp_sid = Some(v.trim().to_string());
                }
            }
        }
        (status_code, resp_sid, resp_body.to_string())
    }

    let dir = tempfile::tempdir().unwrap();
    let repo = init_plain_repo(&dir);
    let repo = repo.as_path();

    let (c, _, err) = run_parley(repo, &["init", "--agent", "lead", "--harness", "codex"]);
    assert_eq!(c, 0, "init failed: {err}");

    // 1. `parley ingest <dir>`: frontmatter & filename attribution + SHA-256 idempotency.
    let drop_dir = dir.path().join("agent-drop");
    std::fs::create_dir_all(&drop_dir).unwrap();
    std::fs::write(
        drop_dir.join("note1.md"),
        "---\nfrom: researcher-alpha\nto: \"@lead\"\nkind: question\nthread: th-ingest\n---\nPlease review schema findings.",
    )
    .unwrap();
    std::fs::write(
        drop_dir.join("gemini-summary.txt"),
        "Finished benchmark sweep on shard 2.",
    )
    .unwrap();
    std::fs::write(drop_dir.join(".hidden.md"), "should be ignored").unwrap();

    let drop_str = drop_dir.to_string_lossy().into_owned();
    let (c, ing1_s, err) = run_parley(repo, &["--format", "json", "ingest", &drop_str]);
    assert_eq!(c, 0, "ingest pass 1 failed: {err}");
    let ing1: Value = serde_json::from_str(&ing1_s).unwrap();
    assert_eq!(ing1["scanned"], 2);
    assert_eq!(ing1["ingested"], 2);
    assert_eq!(ing1["skipped_unchanged"], 0);
    let entries = ing1["entries"].as_array().unwrap();
    let fm_entry = entries
        .iter()
        .find(|e| e["filename"] == "note1.md")
        .unwrap();
    assert_eq!(fm_entry["sender"], "researcher-alpha");
    assert_eq!(fm_entry["to"][0], "@lead");
    assert_eq!(fm_entry["kind"], "question");
    let fn_entry = entries
        .iter()
        .find(|e| e["filename"] == "gemini-summary.txt")
        .unwrap();
    assert_eq!(fn_entry["sender"], "gemini");

    // Re-run with unchanged files -> 0 ingested, 2 skipped.
    let (c, ing2_s, err) = run_parley(repo, &["--format", "json", "ingest", &drop_str]);
    assert_eq!(c, 0, "ingest pass 2 failed: {err}");
    let ing2: Value = serde_json::from_str(&ing2_s).unwrap();
    assert_eq!(ing2["ingested"], 0);
    assert_eq!(ing2["skipped_unchanged"], 2);

    // Edit note1.md -> re-ingested once.
    std::fs::write(
        drop_dir.join("note1.md"),
        "---\nfrom: researcher-alpha\nto: \"@lead\"\nkind: info\n---\nUpdated findings.",
    )
    .unwrap();
    let (c, ing3_s, err) = run_parley(repo, &["--format", "json", "ingest", &drop_str]);
    assert_eq!(c, 0, "ingest pass 3 failed: {err}");
    let ing3: Value = serde_json::from_str(&ing3_s).unwrap();
    assert_eq!(ing3["ingested"], 1);
    assert_eq!(ing3["skipped_unchanged"], 1);

    // 2. Non-loopback bind without `--auth-token` must be rejected immediately.
    let (c, _, err_nonloop) = run_parley(repo, &["mcp", "--http", "0.0.0.0:0"]);
    assert_ne!(c, 0, "expected 0.0.0.0 without --auth-token to fail");
    assert!(err_nonloop.contains("auth-token"), "err={err_nonloop}");

    // 3. Spawn `parley mcp --http 127.0.0.1:0 --auth-token test-secret` and exercise endpoints.
    let mut child = parley_command()
        .current_dir(repo)
        .args([
            "--agent",
            "http-client",
            "--harness",
            "other",
            "--format",
            "json",
            "mcp",
            "--http",
            "127.0.0.1:0",
            "--auth-token",
            "test-secret",
        ])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .expect("spawn http mcp");

    let stderr = child.stderr.take().unwrap();
    let _guard = KillOnDrop(child);

    let mut line = String::new();
    let mut err_reader = BufReader::new(stderr);
    err_reader.read_line(&mut line).unwrap();
    let addr = line
        .trim()
        .strip_prefix("parley mcp http listening on http://")
        .and_then(|s| s.strip_suffix("/mcp"))
        .unwrap_or_else(|| panic!("unexpected listen line: {line:?}"))
        .to_string();

    // GET /health -> 200 OK
    let (st, _, health_body) = http_roundtrip(&addr, "GET", "/health", None, None, "");
    assert_eq!(st, 200, "health={health_body}");
    let health: Value = serde_json::from_str(&health_body).unwrap();
    assert_eq!(health["ok"], true);
    assert_eq!(health["transport"], "http");

    // POST /mcp without token -> 401
    let (st_unauth, _, _) = http_roundtrip(
        &addr,
        "POST",
        "/mcp",
        None,
        None,
        r#"{"jsonrpc":"2.0","id":1,"method":"tools/list"}"#,
    );
    assert_eq!(st_unauth, 401);

    // POST /mcp initialize -> 200 + Mcp-Session-Id
    let (st_init, sid, init_body) = http_roundtrip(
        &addr,
        "POST",
        "/mcp",
        Some("test-secret"),
        None,
        r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2024-11-05"}}"#,
    );
    assert_eq!(st_init, 200, "init={init_body}");
    let sid = sid.expect("expected Mcp-Session-Id header");
    let init_v: Value = serde_json::from_str(&init_body).unwrap();
    assert_eq!(init_v["result"]["serverInfo"]["name"], "parley");

    // POST /mcp tools/call parley_brief -> 200 + unread ingested messages visible!
    let brief_req = serde_json::json!({
        "jsonrpc": "2.0",
        "id": 2,
        "method": "tools/call",
        "params": {
            "name": "parley_brief",
            "arguments": { "workspace": repo.to_string_lossy(), "mode": "full" }
        }
    });
    let (st_call, _, call_body) = http_roundtrip(
        &addr,
        "POST",
        "/mcp",
        Some("test-secret"),
        Some(&sid),
        &brief_req.to_string(),
    );
    assert_eq!(st_call, 200, "call={call_body}");
    let call_v: Value = serde_json::from_str(&call_body).unwrap();
    let structured = &mcp_json(&call_v);
    assert_eq!(structured["agent_id"], "http-client");
    assert!(
        structured["unread_messages"]
            .as_array()
            .unwrap()
            .iter()
            .any(|m| m["from"] == "gemini"),
        "expected ingested gemini message in HTTP MCP brief: {structured}"
    );
}

#[test]
fn test_http_mcp_origin_and_host_guard() {
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::TcpStream;

    struct KillOnDrop(std::process::Child);
    impl Drop for KillOnDrop {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    fn spawn_http(repo: &Path, token: Option<&str>) -> (KillOnDrop, String) {
        let mut args = vec![
            "--agent",
            "guard-client",
            "--harness",
            "other",
            "mcp",
            "--http",
            "127.0.0.1:0",
        ];
        if let Some(tok) = token {
            args.extend(["--auth-token", tok]);
        }
        let mut child = parley_command()
            .current_dir(repo)
            .env_remove("PARLEY_MCP_TOKEN")
            .args(&args)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .expect("spawn http mcp");
        let stderr = child.stderr.take().unwrap();
        let guard = KillOnDrop(child);
        let mut line = String::new();
        BufReader::new(stderr).read_line(&mut line).unwrap();
        let addr = line
            .trim()
            .strip_prefix("parley mcp http listening on http://")
            .and_then(|s| s.strip_suffix("/mcp"))
            .unwrap_or_else(|| panic!("unexpected listen line: {line:?}"))
            .to_string();
        (guard, addr)
    }

    /// Send one POST /mcp tools/list (or GET /health) with explicit headers; return the status.
    fn status(addr: &str, health: bool, headers: &[(&str, &str)]) -> u16 {
        let body = if health {
            ""
        } else {
            r#"{"jsonrpc":"2.0","id":1,"method":"tools/list"}"#
        };
        let line = if health {
            "GET /health HTTP/1.1"
        } else {
            "POST /mcp HTTP/1.1"
        };
        let mut req = format!("{line}\r\n");
        for (k, v) in headers {
            req.push_str(&format!("{k}: {v}\r\n"));
        }
        req.push_str(&format!(
            "Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        ));
        let mut stream = TcpStream::connect(addr).expect("connect to http mcp");
        stream
            .set_read_timeout(Some(std::time::Duration::from_secs(5)))
            .unwrap();
        stream.write_all(req.as_bytes()).unwrap();
        let mut raw = Vec::new();
        stream.read_to_end(&mut raw).unwrap();
        String::from_utf8_lossy(&raw)
            .split_whitespace()
            .nth(1)
            .unwrap()
            .parse()
            .unwrap()
    }

    let dir = tempfile::tempdir().unwrap();
    let repo = init_plain_repo(&dir);
    let repo = repo.as_path();
    let (c, _, err) = run_parley(repo, &["init", "--agent", "lead", "--harness", "codex"]);
    assert_eq!(c, 0, "init failed: {err}");

    // Tokenless loopback server: the Host header must name loopback.
    let (_open, open_addr) = spawn_http(repo, None);
    let port = open_addr.rsplit_once(':').unwrap().1.to_string();
    let localhost = format!("localhost:{port}");
    assert_eq!(status(&open_addr, false, &[("Host", &open_addr)]), 200);
    assert_eq!(status(&open_addr, false, &[("Host", &localhost)]), 200);
    assert_eq!(status(&open_addr, false, &[]), 200, "no Host is allowed");
    assert_eq!(
        status(&open_addr, false, &[("Host", "parley.example.ts.net")]),
        403,
        "tokenless server must refuse a public Host (tunnel / DNS rebinding)"
    );
    assert_eq!(
        status(&open_addr, true, &[("Host", "rebind.example:80")]),
        403,
        "the guard also covers /health"
    );
    assert_eq!(
        status(
            &open_addr,
            false,
            &[("Host", &open_addr), ("Host", "evil.example")]
        ),
        403,
        "every Host header must be loopback"
    );

    // Browser origins: loopback is allowed, anything else (including `null`) is refused.
    let local_origin = format!("http://localhost:{port}");
    assert_eq!(
        status(
            &open_addr,
            false,
            &[("Host", &open_addr), ("Origin", &local_origin)]
        ),
        200
    );
    for origin in ["https://evil.example", "null"] {
        assert_eq!(
            status(
                &open_addr,
                false,
                &[("Host", &open_addr), ("Origin", origin)]
            ),
            403,
            "origin {origin} must be refused"
        );
    }

    // With a token, any Host is accepted (remote and tunnelled clients), but a foreign
    // Origin is still refused even with a valid token.
    let (_authed, authed_addr) = spawn_http(repo, Some("guard-secret"));
    let bearer = "Bearer guard-secret";
    assert_eq!(
        status(
            &authed_addr,
            false,
            &[("Host", "parley.example.ts.net"), ("Authorization", bearer)]
        ),
        200
    );
    assert_eq!(
        status(&authed_addr, false, &[("Host", "parley.example.ts.net")]),
        401
    );
    assert_eq!(
        status(
            &authed_addr,
            false,
            &[
                ("Host", "parley.example.ts.net"),
                ("Origin", "https://evil.example"),
                ("Authorization", bearer),
            ]
        ),
        403
    );
}

#[test]
fn test_sweep_version_guard_outdated_mcp_warning_and_sweeper_build_events() {
    use rusqlite::Connection;
    use std::io::{BufRead, BufReader, Write};
    use std::process::Stdio;

    let dir = TempDir::new().unwrap();
    let repo = dir.path();

    // Part A: Verify sweeper_build is recorded in session.expired, claim.expired, and handoff.expired.
    let (c, _, err) = run_parley(repo, &["--agent", "worker-sweep", "join"]);
    assert_eq!(c, 0, "join failed: {err}");
    let (c, _, err) = run_parley(
        repo,
        &[
            "--agent",
            "worker-sweep",
            "claim",
            "src/lib.rs",
            "--ttl",
            "1",
            "--intent",
            "Short lease",
        ],
    );
    assert_eq!(c, 0, "claim failed: {err}");
    let (c, _, err) = run_parley(
        repo,
        &[
            "--agent",
            "worker-sweep",
            "handoff",
            "create",
            "--summary",
            "Expire me",
        ],
    );
    assert_eq!(c, 0, "handoff failed: {err}");

    let db_path = repo.join(".parley").join("local").join("state.db");
    {
        let conn = Connection::open(&db_path).unwrap();
        let past = "2020-01-01T00:00:00Z";
        conn.execute(
            "UPDATE sessions SET lease_expires_at = ?1 WHERE agent_id = 'worker-sweep'",
            [past],
        )
        .unwrap();
        conn.execute(
            "UPDATE claims SET lease_expires_at = ?1 WHERE agent_id = 'worker-sweep'",
            [past],
        )
        .unwrap();
        conn.execute("UPDATE handoffs SET created_at = ?1", [past])
            .unwrap();
    }

    let (c, _, err) = run_parley_env(
        repo,
        &["--agent", "sweeper", "brief"],
        &[("PARLEY_BUILD_ID", "0.5.2 (sweeper123)")],
    );
    assert_eq!(c, 0, "brief failed: {err}");

    let (c, ev_s, _) = run_parley(repo, &["--format", "json", "log", "--since", "0"]);
    assert_eq!(c, 0);
    let evs: Value = serde_json::from_str(&ev_s).unwrap();
    let events = evs.as_array().unwrap();
    for ev_type in ["session.expired", "claim.expired", "handoff.expired"] {
        let ev = events
            .iter()
            .find(|e| e["type"] == ev_type)
            .unwrap_or_else(|| panic!("expected {ev_type} event: {evs}"));
        assert_eq!(
            ev["payload"]["sweeper_build"], "0.5.2 (sweeper123)",
            "expected sweeper_build in {ev_type}: {ev}"
        );
    }

    // Part B: Simulate a newer store sweep_rules_version (v99) and verify:
    // 1. Current binary (v2) skips sweeping expired sessions & claims.
    // 2. Old MCP server receives `upgrade_warning` in tool responses.
    // 3. `doctor` and `upgrade` flag MCP servers below the store's sweep_rules_version.
    let (c, _, err) = run_parley(repo, &["--agent", "victim", "join"]);
    assert_eq!(c, 0, "victim join failed: {err}");
    let (c, _, err) = run_parley(repo, &["--agent", "victim", "claim", "src/main.rs"]);
    assert_eq!(c, 0, "victim claim failed: {err}");

    {
        let conn = Connection::open(&db_path).unwrap();
        let past = "2020-01-01T00:00:00Z";
        conn.execute(
            "UPDATE sessions SET lease_expires_at = ?1 WHERE agent_id = 'victim'",
            [past],
        )
        .unwrap();
        conn.execute(
            "UPDATE claims SET lease_expires_at = ?1 WHERE agent_id = 'victim'",
            [past],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO meta (key, value) VALUES ('sweep_rules_version', '99') \
             ON CONFLICT(key) DO UPDATE SET value = '99'",
            [],
        )
        .unwrap();
    }

    // Spawn MCP server on current binary (sweep v2 < store v99).
    let mut mcp_child = parley_command()
        .args(["--format", "json", "mcp", "--no-auto-upgrade"])
        .current_dir(repo)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = mcp_child.stdin.take().unwrap();
    let mut stdout = BufReader::new(mcp_child.stdout.take().unwrap());

    writeln!(
        stdin,
        r#"{{"jsonrpc":"2.0","id":1,"method":"initialize","params":{{}}}}"#
    )
    .unwrap();
    writeln!(
        stdin,
        r#"{{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{{"name":"parley_brief","arguments":{{"agent_id":"observer-peer","harness":"codex"}}}}}}"#
    )
    .unwrap();
    stdin.flush().unwrap();

    let mut resp_line = String::new();
    stdout.read_line(&mut resp_line).unwrap(); // initialize
    resp_line.clear();
    stdout.read_line(&mut resp_line).unwrap(); // tools/call
    let rpc_resp: Value = serde_json::from_str(&resp_line).unwrap();
    let structured = &mcp_json(&rpc_resp);
    assert!(
        structured["upgrade_warning"]
            .as_str()
            .is_some_and(|w| w.contains("sweep rules") && w.contains("v99")),
        "expected upgrade_warning on outdated MCP server response: {rpc_resp}"
    );

    // Victim's session and claim MUST NOT have been swept or emitted expiration events!
    let (c, ev2_s, _) = run_parley(repo, &["--format", "json", "log", "--since", "0"]);
    assert_eq!(c, 0);
    let ev2: Value = serde_json::from_str(&ev2_s).unwrap();
    assert!(
        !ev2.as_array().unwrap().iter().any(|e| {
            matches!(
                e["type"].as_str(),
                Some("session.expired" | "claim.expired")
            ) && e["payload"]["agent_id"] == "victim"
        }),
        "expected no sweep expiry events for victim when sweep_rules_version > compiled: {ev2}"
    );
    {
        let conn = Connection::open(&db_path).unwrap();
        let sess_status: String = conn
            .query_row(
                "SELECT status FROM sessions WHERE agent_id = 'victim'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        let claim_status: String = conn
            .query_row(
                "SELECT status FROM claims WHERE agent_id = 'victim'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(sess_status, "active");
        assert_eq!(claim_status, "active");
    }

    // `doctor` and `upgrade` flag the MCP server as outdated against store v99.
    let (c, doc_s, _) = run_parley(repo, &["--format", "json", "doctor"]);
    assert_eq!(c, 0);
    let doc: Value = serde_json::from_str(&doc_s).unwrap();
    assert_eq!(doc["store_sweep_version"], 99);
    assert!(
        !doc["outdated_mcp_servers"].as_array().unwrap().is_empty(),
        "expected doctor to list MCP server below store sweep version: {doc}"
    );

    let (c, upg_s, _) = run_parley(repo, &["--format", "json", "upgrade"]);
    assert_eq!(c, 0);
    let upg: Value = serde_json::from_str(&upg_s).unwrap();
    assert_eq!(upg["store_sweep_version"], 99);
    assert!(
        upg["mcp_servers"]
            .as_array()
            .unwrap()
            .iter()
            .any(|srv| srv["up_to_date"] == false),
        "expected upgrade report to mark MCP server outdated: {upg}"
    );

    drop(stdin);
    let _ = mcp_child.wait();
}

#[test]
fn test_claude_hooks_partial_reporting_upgrade_and_hooks_only_setup() {
    let tmp = TempDir::new().unwrap();
    let repo = tmp.path().join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    let fake_home = tmp.path().join("home");
    std::fs::create_dir_all(fake_home.join(".claude")).unwrap();

    // Legacy ~/.claude/settings.json without the Notification hook and the one for shell calls.
    let settings_path = fake_home.join(".claude").join("settings.json");
    let legacy_settings = serde_json::json!({
        "hooks": {
            "SessionStart": [{"hooks": [{"type": "command", "command": "parley hook session-start --harness claude-code"}]}],
            "PreToolUse": [{"matcher": "Edit|Write|MultiEdit", "hooks": [{"type": "command", "command": "parley hook pre-edit --harness claude-code"}]}],
            "Stop": [{"hooks": [{"type": "command", "command": "parley hook stop --harness claude-code"}]}],
            "SessionEnd": [{"hooks": [{"type": "command", "command": "parley hook session-end --harness claude-code"}]}]
        }
    });
    std::fs::write(
        &settings_path,
        serde_json::to_string_pretty(&legacy_settings).unwrap(),
    )
    .unwrap();
    let claude_json_path = fake_home.join(".claude.json");
    let claude_json_sentinel = "{\"custom\":true}\n";
    std::fs::write(&claude_json_path, claude_json_sentinel).unwrap();

    let fake_home_s = fake_home.to_string_lossy().into_owned();
    let env_home = [("HOME", fake_home_s.as_str())];

    // 1. doctor --global JSON and Markdown report partial hooks and missing Notification.
    let (c, doc_s, err) = run_parley_env(
        &repo,
        &[
            "--format",
            "json",
            "doctor",
            "--global",
            "--home",
            &fake_home_s,
        ],
        &env_home,
    );
    assert_eq!(c, 0, "doctor --global failed: {err}");
    let doc: Value = serde_json::from_str(&doc_s).unwrap();
    let claude = doc["harnesses"]
        .as_array()
        .unwrap()
        .iter()
        .find(|h| h["harness"] == "claude-code")
        .unwrap();
    assert_eq!(claude["global_hooks_configured"], false);
    assert_eq!(claude["hooks_status"], "partial");
    assert_eq!(
        claude["missing_hooks"],
        serde_json::json!(["PreToolUse", "Notification"])
    );

    let (c, doc_md, _) = run_parley_env(
        &repo,
        &["doctor", "--global", "--home", &fake_home_s],
        &env_home,
    );
    assert_eq!(c, 0);
    assert!(
        doc_md.contains("hooks: partial (missing: PreToolUse, Notification)"),
        "expected partial hook line in doctor --global markdown: {doc_md}"
    );

    // 2. parley upgrade flags missing Notification and recommends `parley setup --hooks-only`.
    let (c, upg_s, err) = run_parley_env(&repo, &["--format", "json", "upgrade"], &env_home);
    assert_eq!(c, 0, "upgrade failed: {err}");
    let upg: Value = serde_json::from_str(&upg_s).unwrap();
    assert_eq!(
        upg["missing_claude_hooks"],
        serde_json::json!(["PreToolUse", "Notification"])
    );
    assert!(
        upg["hooks_warning"]
            .as_str()
            .is_some_and(|w| w.contains("Notification") && w.contains("parley setup --hooks-only")),
        "expected hooks_warning in upgrade output: {upg}"
    );

    // 3. parley setup --hooks-only adds Notification without touching ~/.claude.json or CLAUDE.md/SKILL.md.
    let (c, _, err) = run_parley_env(
        &repo,
        &["setup", "--hooks-only", "--home", &fake_home_s],
        &env_home,
    );
    assert_eq!(c, 0, "setup --hooks-only failed: {err}");
    assert_eq!(
        std::fs::read_to_string(&claude_json_path).unwrap(),
        claude_json_sentinel
    );
    assert!(!fake_home.join(".claude").join("CLAUDE.md").exists());
    assert!(!fake_home.join(".claude").join("skills").exists());

    // 4. doctor --global now reports configured=true and empty missing_hooks; upgrade warning clears.
    let (c, doc2_s, _) = run_parley_env(
        &repo,
        &[
            "--format",
            "json",
            "doctor",
            "--global",
            "--home",
            &fake_home_s,
        ],
        &env_home,
    );
    assert_eq!(c, 0);
    let doc2: Value = serde_json::from_str(&doc2_s).unwrap();
    let claude2 = doc2["harnesses"]
        .as_array()
        .unwrap()
        .iter()
        .find(|h| h["harness"] == "claude-code")
        .unwrap();
    assert_eq!(claude2["global_hooks_configured"], true);
    assert_eq!(claude2["hooks_status"], "configured");
    assert!(claude2.get("missing_hooks").is_none());

    let (c, upg2_s, _) = run_parley_env(&repo, &["--format", "json", "upgrade"], &env_home);
    assert_eq!(c, 0);
    let upg2: Value = serde_json::from_str(&upg2_s).unwrap();
    assert!(upg2.get("hooks_warning").is_none());
}

#[test]
fn test_board_task_notes_unattended_leave_task_and_mcp() {
    let dir = TempDir::new().unwrap();
    let repo = init_plain_repo(&dir);
    let (c, _, err) = run_parley(&repo, &["enable"]);
    assert_eq!(c, 0, "enable failed: {err}");

    // Coordinator joins and advances cursor first.
    let (c, coord_init_s, err) = run_parley(
        &repo,
        &[
            "--agent",
            "coordinator",
            "brief",
            "--mode",
            "full",
            "--ack",
            "--format",
            "json",
        ],
    );
    assert_eq!(c, 0, "coordinator brief failed: {err}");
    let coord_init: Value = serde_json::from_str(&coord_init_s).unwrap();
    let start_seq = coord_init["next_cursor"].as_i64().unwrap();

    // Worker joins, creates PR-backed task T-PR, appends note, then leaves updating task.
    let (c, _, err) = run_parley(
        &repo,
        &["--agent", "worker-1", "join", "--summary", "PR worker"],
    );
    assert_eq!(c, 0, "worker join failed: {err}");

    let (c, _, err) = run_parley(
        &repo,
        &[
            "--agent",
            "worker-1",
            "task",
            "add",
            "--id",
            "T-PR",
            "--title",
            "Ship board view",
            "--status",
            "in_progress",
            "--owner",
            "worker-1",
            "--url",
            "https://github.com/org/repo/pull/99",
            "--ci",
            "pending",
        ],
    );
    assert_eq!(c, 0, "task upsert failed: {err}");

    let (c, note_s, err) = run_parley(
        &repo,
        &[
            "--agent",
            "worker-1",
            "task",
            "note",
            "T-PR",
            "Running checks",
            "--format",
            "json",
        ],
    );
    assert_eq!(c, 0, "task note failed: {err}");
    let note_v: Value = serde_json::from_str(&note_s).unwrap();
    assert_eq!(note_v["task_id"], "T-PR");
    assert_eq!(note_v["body"], "Running checks");

    let (c, leave_s, err) = run_parley(
        &repo,
        &[
            "--agent",
            "worker-1",
            "leave",
            "--task",
            "T-PR",
            "--status",
            "review",
            "--note",
            "Tests green",
            "--format",
            "json",
        ],
    );
    assert_eq!(c, 0, "leave with task failed: {err}");
    let leave_v: Value = serde_json::from_str(&leave_s).unwrap();
    assert_eq!(leave_v["task_id"], "T-PR");
    assert_eq!(leave_v["task_status"], "review");

    // Coordinator delta brief exposes board_summary with unattended T-PR and latest note.
    let (c, delta_s, err) = run_parley(
        &repo,
        &[
            "--agent",
            "coordinator",
            "brief",
            "--mode",
            "delta",
            "--ack",
            "--format",
            "json",
        ],
    );
    assert_eq!(c, 0, "coordinator delta brief failed: {err}");
    let delta: Value = serde_json::from_str(&delta_s).unwrap();
    let bs = &delta["board_summary"];
    assert_eq!(bs["total_open"], 1);
    assert_eq!(bs["unattended_count"], 1);
    let changed = bs["changed_since_cursor"].as_array().unwrap();
    let pr_entry = changed.iter().find(|t| t["id"] == "T-PR").unwrap();
    assert_eq!(pr_entry["status"], "review");
    assert_eq!(pr_entry["unattended"], true);
    assert_eq!(pr_entry["latest_note"], "worker-1: Tests green");

    // Board markdown output & --out tracker file + --since filtering.
    let tracker = repo.join("tracker.md");
    let (c, board_md, err) = run_parley(
        &repo,
        &[
            "board",
            "--format",
            "md",
            "--out",
            tracker.to_str().unwrap(),
        ],
    );
    assert_eq!(c, 0, "board --out failed: {err}");
    let written = std::fs::read_to_string(&tracker).unwrap();
    assert_eq!(board_md, written);
    assert!(written.contains("[unattended]"), "missing badge: {written}");
    assert!(written.contains("Tests green"), "missing note: {written}");

    let (c, board_since_s, err) = run_parley(
        &repo,
        &[
            "board",
            "--since",
            &start_seq.to_string(),
            "--format",
            "json",
        ],
    );
    assert_eq!(c, 0, "board --since failed: {err}");
    let board_since: Value = serde_json::from_str(&board_since_s).unwrap();
    assert_eq!(board_since["total_open"], 1);

    let (c, board_future_s, err) =
        run_parley(&repo, &["board", "--since", "999999", "--format", "json"]);
    assert_eq!(c, 0, "board future --since failed: {err}");
    let board_future: Value = serde_json::from_str(&board_future_s).unwrap();
    assert_eq!(board_future["total_open"], 0);

    // Recipientless handoff referencing T-PR emits soft warning nudging toward `parley task note`.
    let (c, ho_s, err) = run_parley(
        &repo,
        &[
            "--agent",
            "coordinator",
            "handoff",
            "create",
            "--task",
            "T-PR",
            "--summary",
            "status ping",
            "--format",
            "json",
        ],
    );
    assert_eq!(c, 0, "handoff create failed: {err}");
    let ho: Value = serde_json::from_str(&ho_s).unwrap();
    let ho_warnings = ho["warnings"].as_array().unwrap();
    assert!(
        ho_warnings
            .iter()
            .any(|w| w.as_str().unwrap_or("").contains("parley task note")),
        "expected task note suggestion in handoff warnings: {ho}"
    );

    // MCP parley_task(action="note") and parley_board over stdio JSON-RPC.
    let mut child = parley_command()
        .current_dir(&repo)
        .env_remove("PARLEY_AGENT_ID")
        .env_remove("PARLEY_DIR")
        .env_remove("PARLEY_HARNESS")
        .args(["--agent", "mcp-coord", "--format", "json", "mcp"])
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
                    "action": "note",
                    "id": "T-PR",
                    "note": "MCP review comment"
                }
            }
        })
    )
    .unwrap();
    stdin.flush().unwrap();
    line.clear();
    reader.read_line(&mut line).unwrap();
    let note_resp: Value = serde_json::from_str(&line).unwrap();
    assert_eq!(
        note_resp["result"]["isError"], false,
        "mcp note: {note_resp}"
    );
    assert_eq!(mcp_json(&note_resp)["note"]["body"], "MCP review comment");

    writeln!(
        stdin,
        "{}",
        json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "tools/call",
            "params": {
                "name": "parley_board",
                "arguments": {
                    "owner": "worker-1"
                }
            }
        })
    )
    .unwrap();
    stdin.flush().unwrap();
    line.clear();
    reader.read_line(&mut line).unwrap();
    let board_resp: Value = serde_json::from_str(&line).unwrap();
    assert_eq!(
        board_resp["result"]["isError"], false,
        "mcp board: {board_resp}"
    );
    assert_eq!(mcp_json(&board_resp)["total_open"], 1);
    assert_eq!(
        mcp_json(&board_resp)["columns"][0]["entries"][0]["latest_note"]["body"],
        "MCP review comment"
    );
    assert_eq!(
        mcp_json(&board_resp)["columns"][0]["entries"][0]["latest_note"]["author"],
        "mcp-coord"
    );

    drop(stdin);
    let status = child.wait().unwrap();
    assert!(status.success());
}

#[test]
fn test_message_corrections_and_retractions_cli_brief_watch_and_mcp() {
    let dir = TempDir::new().unwrap();
    let repo = init_plain_repo(&dir);
    let (c, _, err) = run_parley(&repo, &["enable"]);
    assert_eq!(c, 0, "enable failed: {err}");

    let (c, _, err) = run_parley(&repo, &["--agent", "alice", "join", "--summary", "Sender"]);
    assert_eq!(c, 0, "alice join failed: {err}");
    let (c, _, err) = run_parley(
        &repo,
        &["--agent", "bob", "join", "--summary", "Early reader"],
    );
    assert_eq!(c, 0, "bob join failed: {err}");

    // Alice sends two broadcast/threaded messages and an open question.
    let (c, m1_s, err) = run_parley(
        &repo,
        &[
            "--agent",
            "alice",
            "msg",
            "--to",
            "#all",
            "--thread",
            "repro",
            "--format",
            "json",
            "Initial repro on port 8080",
        ],
    );
    assert_eq!(c, 0, "m1 failed: {err}");
    let m1: Value = serde_json::from_str(&m1_s).unwrap();
    let seq1 = m1["seq"].as_i64().unwrap();
    let id1 = m1["id"].as_str().unwrap().to_string();

    let (c, m2_s, err) = run_parley(
        &repo,
        &[
            "--agent",
            "alice",
            "msg",
            "--to",
            "@bob",
            "--thread",
            "repro",
            "--format",
            "json",
            "Secondary detail: env FOO=1",
        ],
    );
    assert_eq!(c, 0, "m2 failed: {err}");
    let m2: Value = serde_json::from_str(&m2_s).unwrap();
    let seq2 = m2["seq"].as_i64().unwrap();

    let (c, q1_s, err) = run_parley(
        &repo,
        &[
            "--agent",
            "alice",
            "msg",
            "--to",
            "@bob",
            "--kind",
            "question",
            "--format",
            "json",
            "Should I deploy now?",
        ],
    );
    assert_eq!(c, 0, "q1 failed: {err}");
    let q1: Value = serde_json::from_str(&q1_s).unwrap();
    let q_seq = q1["seq"].as_i64().unwrap();

    // Bob reads & acks all 3 messages before Alice corrects/retracts them.
    let (c, bob_b1_s, err) = run_parley(
        &repo,
        &[
            "--agent", "bob", "brief", "--mode", "full", "--ack", "--format", "json",
        ],
    );
    assert_eq!(c, 0, "bob initial brief failed: {err}");
    let bob_b1: Value = serde_json::from_str(&bob_b1_s).unwrap();
    let unread = bob_b1["unread_messages"].as_array().unwrap();
    assert_eq!(unread.len(), 3);
    assert_eq!(
        unread
            .iter()
            .filter(|m| m["awaits_reply"] == json!(true))
            .count(),
        1,
        "the open question is flagged where it is listed: {bob_b1_s}"
    );

    // Ownership enforcement: Bob cannot correct or retract Alice's messages.
    let (c_bad, _, err_bad) = run_parley(
        &repo,
        &[
            "--agent",
            "bob",
            "msg",
            "--corrects",
            &seq1.to_string(),
            "Spoofed fix",
        ],
    );
    assert_ne!(c_bad, 0, "expected ownership rejection");
    assert!(
        err_bad.contains("only the original sender"),
        "unexpected ownership error: {err_bad}"
    );

    // Alice corrects m1 (by ULID id) and m2 (by seq) with repeatable --corrects and no explicit --to.
    let (c, corr_s, err) = run_parley(
        &repo,
        &[
            "--agent",
            "alice",
            "msg",
            "--corrects",
            &id1,
            "--corrects",
            &seq2.to_string(),
            "--format",
            "json",
            "Corrected repro: use port 9090 with FOO=2",
        ],
    );
    assert_eq!(c, 0, "alice correction failed: {err}");
    let corr: Value = serde_json::from_str(&corr_s).unwrap();
    let corr_seq = corr["seq"].as_i64().unwrap();
    assert_eq!(corr["thread_id"], "repro");
    assert_eq!(corr["corrects"], json!([seq1, seq2]));

    // Alice retracts q1 with no body text.
    let (c, ret_s, err) = run_parley(
        &repo,
        &[
            "--agent",
            "alice",
            "msg",
            "--retracts",
            &q_seq.to_string(),
            "--format",
            "json",
        ],
    );
    assert_eq!(c, 0, "alice retract failed: {err}");
    let ret: Value = serde_json::from_str(&ret_s).unwrap();
    let ret_seq = ret["seq"].as_i64().unwrap();
    assert_eq!(ret["retracts"], json!([q_seq]));

    // Bob (whose cursor already passed the originals) receives both updates in delta brief,
    // and retracted q1 is removed from open_questions.
    let (c, bob_b2_s, err) = run_parley(
        &repo,
        &[
            "--agent", "bob", "brief", "--mode", "delta", "--ack", "--format", "json",
        ],
    );
    assert_eq!(c, 0, "bob delta brief failed: {err}");
    let bob_b2: Value = serde_json::from_str(&bob_b2_s).unwrap();
    let bob_msgs = bob_b2["unread_messages"].as_array().unwrap();
    assert!(
        bob_msgs
            .iter()
            .any(|m| m["seq"] == corr_seq && m["corrects"] == json!([seq1, seq2])),
        "bob missing correction message: {bob_b2}"
    );
    assert!(
        bob_msgs
            .iter()
            .any(|m| m["seq"] == ret_seq && m["retracts"] == json!([q_seq])),
        "bob missing retraction message: {bob_b2}"
    );
    assert!(
        bob_b2
            .get("open_questions")
            .and_then(|v| v.as_array())
            .is_none_or(|arr| arr.iter().all(|q| q["seq"] != q_seq)),
        "retracted question should be excluded from open_questions: {bob_b2}"
    );

    // Fresh peer Carol sees the originals folded away under the correction/retraction.
    let (c, carol_b_s, err) = run_parley(
        &repo,
        &[
            "--agent", "carol", "brief", "--mode", "full", "--ack", "--format", "json",
        ],
    );
    assert_eq!(c, 0, "carol brief failed: {err}");
    let carol_b: Value = serde_json::from_str(&carol_b_s).unwrap();
    let carol_seqs: Vec<i64> = carol_b["unread_messages"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| m["seq"].as_i64().unwrap())
        .collect();
    assert!(
        !carol_seqs.contains(&seq1) && !carol_seqs.contains(&q_seq),
        "expected superseded #seq1 and retracted #q_seq to be folded for fresh peer: {carol_b}"
    );
    assert!(
        carol_seqs.contains(&corr_seq),
        "expected correction seq in fresh peer brief: {carol_b}"
    );

    // `parley watch --once` (JSON + Markdown) exposes links & markers cleanly.
    let (c, watch_json_s, err) = run_parley(&repo, &["--format", "json", "watch", "--once"]);
    assert_eq!(c, 0, "watch json failed: {err}");
    let watch_json: Value = serde_json::from_str(&watch_json_s).unwrap();
    let w_msgs = watch_json["messages"].as_array().unwrap();
    let w_m1 = w_msgs.iter().find(|m| m["seq"] == seq1).unwrap();
    assert_eq!(w_m1["corrected_by"], corr_seq);
    let w_q1 = w_msgs.iter().find(|m| m["seq"] == q_seq).unwrap();
    assert_eq!(w_q1["retracted_by"], ret_seq);

    let (c, watch_md, err) = run_parley(&repo, &["watch", "--once"]);
    assert_eq!(c, 0, "watch md failed: {err}");
    assert!(
        watch_md.contains(&format!("[corrected by #{corr_seq}]")),
        "missing corrected-by marker in watch md: {watch_md}"
    );
    assert!(
        watch_md.contains(&format!("[retracted by #{ret_seq}]")),
        "missing retracted-by marker in watch md: {watch_md}"
    );
    assert!(
        watch_md.contains(&format!("(corrects #{seq1}, #{seq2})")),
        "missing corrects tag in watch md: {watch_md}"
    );

    // MCP `parley_message` supports `corrects` & `retracts` (integer and string targets).
    let mut child = parley_command()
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
                "name": "parley_message",
                "arguments": {
                    "corrects": [corr_seq],
                    "body": "Final MCP fix: port 9091"
                }
            }
        })
    )
    .unwrap();
    stdin.flush().unwrap();
    line.clear();
    reader.read_line(&mut line).unwrap();
    let mcp_corr: Value = serde_json::from_str(&line).unwrap();
    assert_eq!(mcp_corr["result"]["isError"], false, "mcp corr: {mcp_corr}");
    assert_eq!(mcp_json(&mcp_corr)["corrects"], json!([corr_seq]));

    drop(stdin);
    let status = child.wait().unwrap();
    assert!(status.success());
}

#[test]
fn test_mcp_tool_results_default_to_compact_text_with_json_opt_in() {
    let tmp = TempDir::new().unwrap();
    let repo = init_plain_repo(&tmp);
    let (code, _, err) = run_parley(&repo, &["enable"]);
    assert_eq!(code, 0, "enable: {err}");
    let (code, _, err) = run_parley(
        &repo,
        &["--agent", "peer", "claim", "src/**", "--intent", "refactor"],
    );
    assert_eq!(code, 0, "peer claim: {err}");

    let requests = [
        mcp_call(1, "parley_brief", json!({})),
        mcp_call(
            2,
            "parley_claim",
            json!({ "action": "acquire", "globs": ["src/lib.rs"], "intent": "fix" }),
        ),
        mcp_call(
            3,
            "parley_task",
            json!({ "action": "upsert", "id": "T-FMT", "title": "Compact results", "owner": "me" }),
        ),
        mcp_call(4, "parley_task", json!({ "action": "list" })),
        mcp_call(5, "parley_board", json!({})),
        mcp_call(
            6,
            "parley_claim",
            json!({ "action": "acquire", "globs": ["src/lib.rs"], "strict": true }),
        ),
        mcp_call(
            7,
            "parley_task",
            json!({ "action": "list", "format": "json" }),
        ),
        mcp_call(
            8,
            "parley_claim",
            json!({ "action": "acquire", "globs": ["src/lib.rs"], "strict": true, "format": "json" }),
        ),
    ];
    let text_mode = mcp_session(&repo, &["--agent", "me", "mcp"], &requests);
    for resp in &text_mode {
        assert!(
            resp["result"].get("structuredContent").is_none(),
            "one text block only: {resp}"
        );
    }

    let brief = mcp_text(&text_mode[0]);
    assert!(brief.starts_with("## parley brief (`me`"), "{brief}");

    let claim = mcp_text(&text_mode[1]);
    let first = claim.lines().next().unwrap();
    assert!(
        first.starts_with("CONTESTED claim "),
        "a claim over a live one must not read as ok: {claim}"
    );
    assert!(
        first.contains("[exclusive] src/lib.rs — lease 20m (to "),
        "{claim}"
    );
    assert!(
        claim.contains("conflict: peer (exclusive, active) holds src/** as claim "),
        "advisory conflicts stay visible: {claim}"
    );
    assert!(
        !claim.contains('{'),
        "no JSON in the default rendering: {claim}"
    );

    assert_eq!(mcp_text(&text_mode[2]), "ok task T-FMT [open] me\n");
    assert_eq!(
        mcp_text(&text_mode[3]),
        "tasks: 1 shown of 1\n- T-FMT [open] me — Compact results\n"
    );
    assert!(
        mcp_text(&text_mode[4]).starts_with("## parley board ("),
        "{}",
        mcp_text(&text_mode[4])
    );

    assert_eq!(text_mode[5]["result"]["isError"], true);
    let strict = mcp_text(&text_mode[5]);
    assert!(strict.starts_with("error: "), "{strict}");
    assert!(
        strict.contains("\nconflict: peer (exclusive, active)"),
        "{strict}"
    );

    // A per-call `format: "json"` returns the full object as compact JSON, errors included.
    let listed = mcp_json(&text_mode[6]);
    assert_eq!(listed["tasks"][0]["id"], "T-FMT");
    assert_eq!(listed["total"], 1);
    assert!(
        !mcp_text(&text_mode[6]).contains('\n'),
        "compact, not pretty"
    );
    let strict_json = mcp_json(&text_mode[7]);
    assert_eq!(strict_json["conflicts"][0]["owner"], "peer");

    // `--format json` flips the server default; `format: "text"` opts one call back out.
    let json_mode = mcp_session(
        &repo,
        &["--agent", "me", "--format", "json", "mcp"],
        &[
            mcp_call(1, "parley_task", json!({ "action": "list" })),
            mcp_call(
                2,
                "parley_task",
                json!({ "action": "list", "format": "text" }),
            ),
        ],
    );
    assert_eq!(
        mcp_json(&json_mode[0])["tasks"][0]["title"],
        "Compact results"
    );
    assert!(mcp_text(&json_mode[1]).starts_with("tasks: 1 shown of 1\n"));
}

#[test]
fn test_mcp_task_accepts_add_and_update_as_upsert_aliases() {
    let tmp = TempDir::new().unwrap();
    let repo = init_plain_repo(&tmp);
    let (code, _, err) = run_parley(&repo, &["enable"]);
    assert_eq!(code, 0, "enable: {err}");

    let resps = mcp_session(
        &repo,
        &["--agent", "me", "--format", "json", "mcp"],
        &[
            mcp_call(
                1,
                "parley_task",
                json!({ "action": "add", "id": "T-ALIAS", "title": "Created with add" }),
            ),
            mcp_call(
                2,
                "parley_task",
                json!({ "action": "update", "id": "T-ALIAS", "title": "Renamed with update" }),
            ),
            mcp_call(3, "parley_task", json!({ "action": "list" })),
            mcp_call(
                4,
                "parley_task",
                json!({ "action": "create", "id": "T-NOPE", "title": "Not an alias" }),
            ),
        ],
    );

    for resp in &resps[..3] {
        assert_ne!(resp["result"]["isError"], true, "unexpected error: {resp}");
    }
    let listed = mcp_json(&resps[2]);
    assert_eq!(listed["total"], 1, "add and update address one task");
    assert_eq!(listed["tasks"][0]["id"], "T-ALIAS");
    assert_eq!(listed["tasks"][0]["title"], "Renamed with update");

    assert_eq!(resps[3]["result"]["isError"], true);
    assert!(
        mcp_text(&resps[3]).contains("invalid parley_task action `create`"),
        "unknown actions still fail: {}",
        mcp_text(&resps[3])
    );

    // Clients that validate arguments against `tools/list` must see the aliases too.
    let listed_tools = mcp_session(
        &repo,
        &["--agent", "me", "mcp"],
        &[json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/list" })],
    );
    let tools = listed_tools[0]["result"]["tools"]
        .as_array()
        .expect("tools array");
    let task_tool = tools
        .iter()
        .find(|t| t["name"] == "parley_task")
        .expect("parley_task advertised");
    let actions = task_tool["inputSchema"]["properties"]["action"]["enum"]
        .as_array()
        .expect("action enum");
    for alias in ["upsert", "add", "update"] {
        assert!(
            actions.iter().any(|a| a == alias),
            "schema must allow `{alias}`: {actions:?}"
        );
    }
}

#[test]
fn test_claude_pre_tool_hooks_reply_in_json_and_show_each_item_once() {
    let tmp = TempDir::new().unwrap();
    let repo = init_plain_repo(&tmp);
    let (code, _, err) = run_parley(&repo, &["enable"]);
    assert_eq!(code, 0, "enable: {err}");
    std::fs::create_dir_all(repo.join("src")).unwrap();
    std::fs::write(repo.join("src/lib.rs"), "// lib\n").unwrap();
    let target = repo.join("src/lib.rs").to_string_lossy().into_owned();

    let (code, _, err) = run_parley(
        &repo,
        &["--agent", "peer", "claim", "src/**", "--intent", "refactor"],
    );
    assert_eq!(code, 0, "peer claim: {err}");

    let me = ["--agent", "me", "--harness", "claude-code", "hook"];
    let pre_edit = [&me[..], &["pre-edit"]].concat();
    let pre_edit_block = [&me[..], &["pre-edit", "--block"]].concat();
    let pre_tool = [&me[..], &["pre-tool"]].concat();
    let edit = json!({
        "hook_event_name": "PreToolUse", "session_id": "s1",
        "tool_name": "Edit", "tool_input": { "file_path": target }
    });
    let bash = |command: &str| {
        json!({
            "hook_event_name": "PreToolUse", "session_id": "s1",
            "tool_name": "Bash", "tool_input": { "command": command }
        })
    };

    // A conflict reaches the model as additionalContext, without deciding the permission.
    let (code, out, err) = run_hook_with_payload(&repo, &pre_edit, &edit);
    assert_eq!(code, 0, "pre-edit: {err}");
    let reply = hook_reply(&out);
    let specific = &reply["hookSpecificOutput"];
    assert_eq!(specific["hookEventName"], "PreToolUse");
    let context = specific["additionalContext"].as_str().expect("context");
    assert!(
        context.contains("PARLEY CONFLICT")
            && context.contains("peer")
            && context.contains("src/lib.rs"),
        "{context}"
    );
    assert!(specific.get("permissionDecision").is_none(), "{reply}");

    // The same conflict is not repeated on the next edit of the same file.
    let (code, out, err) = run_hook_with_payload(&repo, &pre_edit, &edit);
    assert_eq!(code, 0, "pre-edit repeat: {err}");
    assert!(out.trim().is_empty(), "repeat should be silent: {out}");

    // `--block` refuses the edit in the form Claude Code enforces, every time, with exit 0.
    for _ in 0..2 {
        let (code, out, err) = run_hook_with_payload(&repo, &pre_edit_block, &edit);
        assert_eq!(code, 0, "pre-edit --block: {err}");
        let specific = &hook_reply(&out)["hookSpecificOutput"];
        assert_eq!(specific["permissionDecision"], "deny");
        assert!(
            specific["permissionDecisionReason"]
                .as_str()
                .unwrap()
                .contains("peer"),
            "{specific}"
        );
    }
    // Called by hand (no payload) `--block` keeps its exit code and plain text.
    let (code, out, err) = run_parley(
        &repo,
        &[&me[..], &["pre-edit", "--block", "--file", "src/lib.rs"]].concat(),
    );
    assert_eq!(code, 3, "manual --block: out={out} err={err}");

    // The pre-tool alert reaches the model once: the peer's claim and a direct message.
    peer_msg(&repo, &["--to", "me", "please rebase onto main"]);
    let (code, out, err) = run_hook_with_payload(&repo, &pre_tool, &bash("cargo test"));
    assert_eq!(code, 0, "pre-tool: {err}");
    let reply = hook_reply(&out);
    let context = reply["hookSpecificOutput"]["additionalContext"]
        .as_str()
        .expect("context");
    assert!(
        context.contains("PARLEY PRE-TOOL")
            && context.contains("please rebase onto main")
            && context.contains("src/**"),
        "{context}"
    );
    let (code, out, _) = run_hook_with_payload(&repo, &pre_tool, &bash("cargo test"));
    assert_eq!(code, 0);
    assert!(out.trim().is_empty(), "already shown: {out}");

    // parley's own calls are skipped, and skipping them does not use up the alert.
    peer_msg(&repo, &["--to", "me", "second note"]);
    let own_mcp = json!({
        "hook_event_name": "PreToolUse", "tool_name": "mcp__parley__parley_brief", "tool_input": {}
    });
    for payload in [
        &own_mcp,
        &bash("parley brief --mode delta"),
        &bash("/usr/local/bin/parley msg hi"),
    ] {
        let (code, out, err) = run_hook_with_payload(&repo, &pre_tool, payload);
        assert_eq!(code, 0, "own call: {err}");
        assert!(
            out.trim().is_empty(),
            "own call {payload} should be silent: {out}"
        );
    }
    let other_mcp = json!({
        "hook_event_name": "PreToolUse", "tool_name": "mcp__github__create_issue", "tool_input": {}
    });
    let (_, out, _) = run_hook_with_payload(&repo, &pre_tool, &other_mcp);
    let reply = hook_reply(&out);
    let context = reply["hookSpecificOutput"]["additionalContext"]
        .as_str()
        .expect("context");
    assert!(context.contains("second note"), "{context}");
    assert!(
        !context.contains("please rebase onto main"),
        "only what is new since the last alert: {context}"
    );

    // Showing an alert is not reading: the next brief still lists both messages in full.
    let (code, brief, err) = run_parley(
        &repo,
        &["--agent", "me", "--harness", "claude-code", "brief"],
    );
    assert_eq!(code, 0, "brief: {err}");
    assert!(
        brief.contains("please rebase onto main") && brief.contains("second note"),
        "{brief}"
    );

    // Without a Claude Code payload the hook prints plain text, as before.
    peer_msg(&repo, &["--to", "me", "third note"]);
    let (code, plain, err) = run_parley(&repo, &pre_tool);
    assert_eq!(code, 0, "plain pre-tool: {err}");
    assert!(plain.starts_with("PARLEY PRE-TOOL:"), "{plain}");
}

#[test]
fn test_claude_stop_hook_continues_once_for_unread_direct_items() {
    let tmp = TempDir::new().unwrap();
    let repo = init_plain_repo(&tmp);
    let (code, _, err) = run_parley(&repo, &["enable"]);
    assert_eq!(code, 0, "enable: {err}");

    let stop_args = ["--agent", "me", "--harness", "claude-code", "hook", "stop"];
    let stop = |active: bool| {
        let payload = json!({ "hook_event_name": "Stop", "stop_hook_active": active });
        let (code, out, err) = run_hook_with_payload(&repo, &stop_args, &payload);
        assert_eq!(code, 0, "stop hook: {err}");
        out
    };

    // Nothing waiting: silent.
    assert!(stop(false).trim().is_empty());

    // A broadcast that is not a blocker does not keep the agent going.
    peer_msg(&repo, &["fyi: CI is slow today"]);
    let out = stop(false);
    assert!(
        out.trim().is_empty() || hook_reply(&out).get("decision").is_none(),
        "plain broadcast must not block: {out}"
    );

    // A direct message does, once, with its text.
    peer_msg(&repo, &["--to", "me", "can you review PR 7?"]);
    let reply = hook_reply(&stop(false));
    assert_eq!(reply["decision"], "block");
    let reason = reply["reason"].as_str().expect("reason");
    assert!(
        reason.contains("can you review PR 7?") && reason.contains("peer"),
        "{reason}"
    );
    assert!(
        !reason.contains("CI is slow"),
        "broadcast info is not urgent: {reason}"
    );
    let again = stop(false);
    assert!(
        again.trim().is_empty() || hook_reply(&again).get("decision").is_none(),
        "the same message must not block twice: {again}"
    );

    // While the agent is already continuing from a Stop hook, never block again...
    peer_msg(&repo, &["--kind", "blocker", "main is broken, hold merges"]);
    let active = stop(true);
    assert!(
        active.trim().is_empty() || hook_reply(&active).get("decision").is_none(),
        "stop_hook_active must not block: {active}"
    );
    // ...and the item is still raised on the next real stop. Broadcast blockers count.
    let reply = hook_reply(&stop(false));
    assert_eq!(reply["decision"], "block");
    assert!(
        reply["reason"]
            .as_str()
            .unwrap()
            .contains("main is broken, hold merges"),
        "{reply}"
    );

    // The read cursor is untouched: the brief still has the message.
    let (code, brief, err) = run_parley(
        &repo,
        &[
            "--agent",
            "me",
            "--harness",
            "claude-code",
            "brief",
            "--no-ack",
        ],
    );
    assert_eq!(code, 0, "brief: {err}");
    assert!(brief.contains("can you review PR 7?"), "{brief}");

    // `[hooks] stop_continue = false` turns the continuation into a note for the human.
    let cfg = repo.join(".parley/config.toml");
    std::fs::create_dir_all(cfg.parent().unwrap()).unwrap();
    let mut text = std::fs::read_to_string(&cfg).unwrap_or_default();
    text.push_str("\n[hooks]\nstop_continue = false\n");
    std::fs::write(&cfg, text).unwrap();
    peer_msg(&repo, &["--to", "me", "one more thing"]);
    let reply = hook_reply(&stop(false));
    assert!(reply.get("decision").is_none(), "{reply}");
    assert!(
        reply["systemMessage"]
            .as_str()
            .expect("note for the human")
            .contains("PARLEY INBOX"),
        "{reply}"
    );

    // The note is keyed on the items, not the counts: unchanged inbox, no repeat...
    assert!(stop(false).trim().is_empty(), "same items, no second note");
    // ...but once those are read, a new message with the same count is announced again.
    let (code, _, err) = run_parley(
        &repo,
        &["--agent", "me", "--harness", "claude-code", "brief"],
    );
    assert_eq!(code, 0, "brief: {err}");
    peer_msg(&repo, &["--to", "me", "a different message"]);
    let reply = hook_reply(&stop(false));
    assert!(
        reply["systemMessage"]
            .as_str()
            .expect("new item must be announced")
            .contains("1 unread @you message(s)"),
        "{reply}"
    );

    // Without a Claude Code payload the hook prints the plain inbox hint, as before.
    let (code, plain, err) = run_parley(&repo, &stop_args);
    assert_eq!(code, 0, "plain stop: {err}");
    assert!(plain.starts_with("PARLEY INBOX:"), "{plain}");
}

#[test]
fn test_claude_hook_alerts_fold_corrected_and_retracted_messages() {
    let tmp = TempDir::new().unwrap();
    let repo = init_plain_repo(&tmp);
    let (code, _, err) = run_parley(&repo, &["enable"]);
    assert_eq!(code, 0, "enable: {err}");
    let send = |args: &[&str]| -> String {
        let mut full = vec![
            "--format",
            "json",
            "--agent",
            "peer",
            "msg",
            "--allow-unknown-recipient",
            "--to",
            "me",
        ];
        full.extend_from_slice(args);
        let (code, out, err) = run_parley(&repo, &full);
        assert_eq!(code, 0, "msg {args:?}: {err}");
        let sent: Value = serde_json::from_str(&out).unwrap();
        sent["seq"].as_i64().expect("seq").to_string()
    };

    let wrong = send(&["deploy to staging"]);
    send(&["--corrects", &wrong, "deploy to prod"]);
    let withdrawn = send(&["delete the cache"]);
    send(&["--retracts", &withdrawn, "ignore the cache request"]);

    let superseded_gone = |text: &str| {
        assert!(text.contains("deploy to prod"), "{text}");
        assert!(
            text.contains(&format!("(corrects #{wrong})")),
            "correction must say what it replaces: {text}"
        );
        assert!(!text.contains("deploy to staging"), "superseded: {text}");
        assert!(!text.contains("delete the cache"), "retracted: {text}");
        assert!(text.contains(&format!("(retracts #{withdrawn})")), "{text}");
    };

    let me = ["--agent", "me", "--harness", "claude-code", "hook"];
    let payload = json!({
        "hook_event_name": "PreToolUse", "tool_name": "Bash", "tool_input": { "command": "ls" }
    });
    let (code, out, err) =
        run_hook_with_payload(&repo, &[&me[..], &["pre-tool"]].concat(), &payload);
    assert_eq!(code, 0, "pre-tool: {err}");
    superseded_gone(
        hook_reply(&out)["hookSpecificOutput"]["additionalContext"]
            .as_str()
            .expect("context"),
    );

    let (code, out, err) = run_hook_with_payload(
        &repo,
        &[&me[..], &["stop"]].concat(),
        &json!({ "hook_event_name": "Stop", "stop_hook_active": false }),
    );
    assert_eq!(code, 0, "stop: {err}");
    let reply = hook_reply(&out);
    assert_eq!(reply["decision"], "block");
    superseded_gone(reply["reason"].as_str().expect("reason"));
}

/// Agents whose harness loads tool schemas on demand make the first call from the tool
/// name alone. The parameter names they guess must work instead of costing a retry.
#[test]
fn test_mcp_accepts_guessed_parameter_names() {
    let tmp = TempDir::new().unwrap();
    let repo = init_plain_repo(&tmp);
    let (code, _, err) = run_parley(&repo, &["enable"]);
    assert_eq!(code, 0, "enable: {err}");

    let server = ["--agent", "me", "--format", "json", "mcp"];
    let resps = mcp_session(
        &repo,
        &server,
        &[
            // `paths` instead of `globs`, sent as a JSON array inside a string.
            mcp_call(
                1,
                "parley_claim",
                json!({ "paths": "[\"docs/a.md\"]", "reason": "edit" }),
            ),
            // `message` instead of `body`, and a kind that is not in the enum.
            mcp_call(
                2,
                "parley_message",
                json!({ "message": "the answer is 4.7", "kind": "answer" }),
            ),
            // Evidence given as a plain pointer.
            mcp_call(
                3,
                "parley_fact",
                json!({ "key": "k.one", "statement": "s", "evidence": "docs/a.md" }),
            ),
            mcp_call(
                4,
                "parley_task",
                json!({ "action": "upsert", "kind": "request", "id": "R-1", "title": "review" }),
            ),
            // Answering a request task by its id.
            mcp_call(
                5,
                "parley_message",
                json!({ "body": "cannot review yet", "answers": "R-1" }),
            ),
            mcp_call(6, "parley_claim", json!({ "file": "docs/b.md" })),
        ],
    );
    for resp in &resps {
        assert_ne!(resp["result"]["isError"], true, "guess rejected: {resp}");
    }
    let claim = mcp_json(&resps[0]);
    assert_eq!(claim["claim"]["globs"][0], "docs/a.md", "{claim}");
    let fact = mcp_json(&resps[2]);
    assert_eq!(fact["fact"]["evidence"]["kind"], "inspection", "{fact}");
    assert_eq!(fact["fact"]["doc_refs"][0], "docs/a.md", "{fact}");

    let (code, log, err) = run_parley(&repo, &["--format", "json", "log"]);
    assert_eq!(code, 0, "log: {err}");
    assert!(log.contains("R-1"), "task id kept as a reference: {log}");

    // `release` + `claim_id` releases exactly that claim.
    let claim_id = claim["claim"]["id"].as_str().expect("claim id").to_string();
    let resps = mcp_session(
        &repo,
        &server,
        &[
            mcp_call(
                1,
                "parley_claim",
                json!({ "action": "release", "claim_id": claim_id }),
            ),
            mcp_call(
                2,
                "parley_claim",
                json!({ "action": "release", "claim_id": "01NOTACLAIM" }),
            ),
        ],
    );
    assert_eq!(
        mcp_json(&resps[0])["released_ids"][0],
        claim_id.as_str(),
        "{}",
        resps[0]
    );
    assert_eq!(
        resps[1]["result"]["isError"], true,
        "unknown claim id fails"
    );
    let st = status_json(&repo);
    let active: Vec<&str> = st["claims"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|c| c["status"] == "active")
        .filter_map(|c| c["globs"][0].as_str())
        .collect();
    assert_eq!(active, vec!["docs/b.md"], "only the other claim remains");
}

/// After `parley_leave` the harness still fires idle notifications. They must not bring
/// the session back as blocked.
#[test]
fn test_notification_hook_does_not_revive_a_session_that_left() {
    let tmp = TempDir::new().unwrap();
    let repo = init_plain_repo(&tmp);
    let (code, _, err) = run_parley(&repo, &["enable"]);
    assert_eq!(code, 0, "enable: {err}");
    let me = ["--agent", "me", "--harness", "claude-code"];
    let run = |rest: &[&str]| {
        let mut args = me.to_vec();
        args.extend_from_slice(rest);
        let (code, out, err) = run_parley(&repo, &args);
        assert_eq!(code, 0, "{rest:?}: {err}");
        out
    };
    let notify = || {
        let mut args = me.to_vec();
        args.extend_from_slice(&["hook", "notification"]);
        let payload = json!({ "notification_type": "idle_prompt", "message": "waiting" });
        let (code, _, err) = run_hook_with_payload(&repo, &args, &payload);
        assert_eq!(code, 0, "notification hook: {err}");
    };
    let my_status = || {
        let st = status_json(&repo);
        st["sessions"]
            .as_array()
            .unwrap()
            .iter()
            .find(|s| s["agent_id"] == "me")
            .map(|s| s["status"].as_str().unwrap().to_string())
            .unwrap()
    };

    run(&["brief"]);
    notify();
    assert_eq!(my_status(), "blocked", "a live session is marked blocked");

    run(&["leave"]);
    notify();
    assert_eq!(my_status(), "left", "a session that left stays left");

    // Coming back works as before.
    run(&["brief"]);
    assert_eq!(my_status(), "active");
    notify();
    assert_eq!(my_status(), "blocked");
}

/// MCP clients abort a tool call at about a minute, so one `parley_wait` call answers
/// before that and says how much of the requested timeout is left.
#[test]
fn test_mcp_wait_is_capped_per_call_and_says_to_wait_again() {
    let tmp = TempDir::new().unwrap();
    let repo = init_plain_repo(&tmp);
    let (code, _, err) = run_parley(&repo, &["enable"]);
    assert_eq!(code, 0, "enable: {err}");

    let started = std::time::Instant::now();
    let resps = mcp_session_env(
        &repo,
        &["--agent", "waiter", "mcp"],
        &[("PARLEY_MCP_WAIT_CAP_SECS", "1")],
        &[
            mcp_call(1, "parley_wait", json!({ "timeout_seconds": 120 })),
            mcp_call(
                2,
                "parley_wait",
                json!({ "timeout_seconds": 120, "format": "json" }),
            ),
            mcp_call(3, "parley_wait", json!({ "timeout_seconds": 1 })),
        ],
    );
    assert!(
        started.elapsed() < std::time::Duration::from_secs(30),
        "three capped waits return quickly, took {:?}",
        started.elapsed()
    );
    let text = mcp_text(&resps[0]);
    assert!(
        text.starts_with("timed out") && text.contains("call parley_wait again"),
        "capped wait tells the agent to continue: {text}"
    );
    let val: Value = serde_json::from_str(mcp_text(&resps[1])).unwrap();
    assert_eq!(val["wait_again_seconds"], json!(119), "{val}");
    assert!(
        !mcp_text(&resps[2]).contains("parley_wait again"),
        "a wait inside the cap is a plain timeout: {}",
        mcp_text(&resps[2])
    );
}

/// The human at `parley watch` is not an editor: it must not show up as a session
/// sharing the worktree, and a refused strict claim names tools the agent has.
#[test]
fn test_human_is_not_a_worktree_sharer_and_strict_refusal_names_mcp_options() {
    let tmp = TempDir::new().unwrap();
    let repo = init_plain_repo(&tmp);
    let (code, _, err) = run_parley(&repo, &["enable"]);
    assert_eq!(code, 0, "enable: {err}");
    let (code, _, err) = run_parley(
        &repo,
        &[
            "--agent",
            "human",
            "--harness",
            "human",
            "msg",
            "hello from the human",
        ],
    );
    assert_eq!(code, 0, "human msg: {err}");
    let (code, out, err) = run_parley(&repo, &["--agent", "solo", "brief"]);
    assert_eq!(code, 0, "brief: {err}");
    assert!(
        !out.contains("shared_worktree"),
        "a human session is not a worktree sharer:\n{out}"
    );

    let (code, _, err) = run_parley(&repo, &["--agent", "solo", "claim", "src/a.rs"]);
    assert_eq!(code, 0, "claim: {err}");
    let resps = mcp_session(
        &repo,
        &["--agent", "other", "mcp"],
        &[mcp_call(
            1,
            "parley_claim",
            json!({ "globs": ["src/a.rs"], "strict": true }),
        )],
    );
    let text = mcp_text(&resps[0]);
    assert!(
        text.contains("request_release") && !text.contains("--force"),
        "strict refusal names MCP-usable options: {text}"
    );
}

/// Releasing by claim id ends that claim only, not the caller's other claims that
/// happen to overlap it.
#[test]
fn test_mcp_release_by_claim_id_keeps_overlapping_claims() {
    let tmp = TempDir::new().unwrap();
    let repo = init_plain_repo(&tmp);
    let (code, _, err) = run_parley(&repo, &["enable"]);
    assert_eq!(code, 0, "enable: {err}");
    for glob in ["src/**", "src/foo.rs"] {
        let (code, _, err) = run_parley(&repo, &["--agent", "me", "claim", glob]);
        assert_eq!(code, 0, "claim {glob}: {err}");
    }
    let active = |repo: &Path| -> Vec<(String, String)> {
        status_json(repo)["claims"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|c| c["status"] == "active")
            .map(|c| {
                (
                    c["id"].as_str().unwrap().to_string(),
                    c["globs"][0].as_str().unwrap().to_string(),
                )
            })
            .collect()
    };
    let before = active(&repo);
    assert_eq!(before.len(), 2, "{before:?}");
    let narrow = before
        .iter()
        .find(|(_, g)| g == "src/foo.rs")
        .map(|(id, _)| id.clone())
        .unwrap();

    let resps = mcp_session(
        &repo,
        &["--agent", "me", "mcp"],
        &[mcp_call(
            1,
            "parley_claim",
            json!({ "action": "release", "claim_id": narrow }),
        )],
    );
    assert!(
        mcp_text(&resps[0]).contains("ok released"),
        "{}",
        mcp_text(&resps[0])
    );
    let after = active(&repo);
    assert_eq!(
        after.iter().map(|(_, g)| g.as_str()).collect::<Vec<_>>(),
        vec!["src/**"],
        "the wider claim survives: {after:?}"
    );
}

#[test]
fn test_durable_holds_lifecycle_enforcement_override_blocked_task_and_mcp() {
    let tmp = TempDir::new().unwrap();
    let repo = init_plain_repo(&tmp);

    // 1. Coordinator sets a durable hold on lane:pr-44 + task T-PR44 and then leaves.
    assert_eq!(run_parley(&repo, &["--agent", "coord", "join"]).0, 0);
    assert_eq!(
        run_parley(
            &repo,
            &[
                "--agent",
                "coord",
                "task",
                "add",
                "--id",
                "T-PR44",
                "--title",
                "Accuracy fixes on PR 44",
                "--scope",
                "lane:pr-44",
                "--url",
                "https://github.com/org/repo/pull/44",
            ]
        )
        .0,
        0
    );
    let (code, hold_out, err) = run_parley(
        &repo,
        &[
            "--format",
            "json",
            "--agent",
            "coord",
            "hold",
            "lane:pr-44",
            "--reason",
            "9 of 12 checks failed — do not merge",
            "--until-cleared",
        ],
    );
    assert_eq!(code, 0, "stderr={err}");
    let hold_val: Value = serde_json::from_str(&hold_out).unwrap();
    assert_eq!(hold_val["status"], "active");
    assert_eq!(hold_val["holder"], "coord");
    assert_eq!(hold_val["target"], "lane:pr-44");

    // Coordinator leaves normally; hold remains active and visible in brief, task list, and board.
    assert_eq!(run_parley(&repo, &["--agent", "coord", "leave"]).0, 0);

    let (code, worker_brief_out, err) =
        run_parley(&repo, &["--format", "json", "--agent", "worker", "brief"]);
    assert_eq!(code, 0, "stderr={err}");
    let worker_brief: Value = serde_json::from_str(&worker_brief_out).unwrap();
    assert!(
        worker_brief["holds"]
            .as_array()
            .unwrap()
            .iter()
            .any(|h| h["target"] == "lane:pr-44" && h["holder"] == "coord"),
        "{worker_brief}"
    );
    let (code, brief_md, _) = run_parley(&repo, &["--agent", "worker", "brief"]);
    assert_eq!(code, 0);
    assert!(brief_md.contains("### Active Holds"), "{brief_md}");
    assert!(brief_md.contains("9 of 12 checks failed"), "{brief_md}");

    let (code, task_list_md, _) = run_parley(&repo, &["task", "list"]);
    assert_eq!(code, 0);
    assert!(task_list_md.contains("HELD by @coord"), "{task_list_md}");
    let (code, board_md, _) = run_parley(&repo, &["board"]);
    assert_eq!(code, 0);
    assert!(board_md.contains("HELD by @coord"), "{board_md}");

    // 2. Claiming held target fails by default and notifies @coord.
    let (code, _, err) = run_parley(&repo, &["--agent", "worker", "claim", "lane:pr-44"]);
    assert_ne!(code, 0, "claim on held target must fail without override");
    assert!(err.contains("durable hold"), "err={err}");
    assert!(err.contains("--override-hold"), "err={err}");

    // `act` on held PR fails by default and notifies @coord.
    let (code, _, err) = run_parley(&repo, &["--agent", "worker", "act", "pr-merge", "pr:44"]);
    assert_ne!(code, 0, "act on held target must fail without override");
    assert!(err.contains("durable hold"), "err={err}");
    assert!(err.contains("--override-hold"), "err={err}");

    // 3. Overriding hold on claim & act succeeds with warning AND notifies @coord.
    let (code, claim_ok, err) = run_parley(
        &repo,
        &[
            "--format",
            "json",
            "--agent",
            "worker",
            "claim",
            "lane:pr-44",
            "--override-hold",
        ],
    );
    assert_eq!(code, 0, "stderr={err}");
    let claim_val: Value = serde_json::from_str(&claim_ok).unwrap();
    assert!(
        claim_val["warnings"]
            .as_array()
            .unwrap()
            .iter()
            .any(|w| w.as_str().unwrap().contains("durable hold active")),
        "{claim_val}"
    );

    let (code, act_ok, err) = run_parley(
        &repo,
        &[
            "--format",
            "json",
            "--agent",
            "worker",
            "act",
            "pr-merge",
            "pr:44",
            "--override-hold",
        ],
    );
    assert_eq!(code, 0, "stderr={err}");
    let act_val: Value = serde_json::from_str(&act_ok).unwrap();
    assert!(
        act_val["warnings"]
            .as_array()
            .unwrap()
            .iter()
            .any(|w| w.as_str().unwrap().contains("durable hold overridden")),
        "{act_val}"
    );

    // 4. Moving held task to `review` warns and notifies @coord.
    let (code, task_upd, err) = run_parley(
        &repo,
        &[
            "--format", "json", "--agent", "worker", "task", "update", "T-PR44", "--status",
            "review",
        ],
    );
    assert_eq!(code, 0, "stderr={err}");
    let task_val: Value = serde_json::from_str(&task_upd).unwrap();
    assert!(
        task_val["warnings"]
            .as_array()
            .unwrap()
            .iter()
            .any(|w| w.as_str().unwrap().contains("while held")),
        "{task_val}"
    );

    // Confirm @coord received notifications on rejoin.
    let (code, coord_brief, err) =
        run_parley(&repo, &["--format", "json", "--agent", "coord", "brief"]);
    assert_eq!(code, 0, "stderr={err}");
    let coord_val: Value = serde_json::from_str(&coord_brief).unwrap();
    let unread = coord_val["unread_messages"].as_array().unwrap();
    assert!(
        unread.iter().any(|m| {
            m["body"].as_str().unwrap().contains("attempted")
                || m["body"].as_str().unwrap().contains("overrode")
        }),
        "{coord_val}"
    );
    assert!(
        unread.iter().any(|m| m["body"]
            .as_str()
            .unwrap()
            .contains("moved held task `T-PR44`")),
        "{coord_val}"
    );

    // 5. `task --status blocked --note "..."` automatically creates a durable hold.
    assert_eq!(
        run_parley(
            &repo,
            &[
                "--agent",
                "coord",
                "task",
                "add",
                "--id",
                "T-BLK",
                "--title",
                "Blocked migration",
                "--status",
                "blocked",
                "--note",
                "Waiting for DB review",
            ]
        )
        .0,
        0
    );
    let (code, holds_json, err) = run_parley(&repo, &["--format", "json", "hold", "--list"]);
    assert_eq!(code, 0, "stderr={err}");
    let holds: Value = serde_json::from_str(&holds_json).unwrap();
    assert!(
        holds
            .as_array()
            .unwrap()
            .iter()
            .any(|h| h["target"] == "T-BLK" && h["reason"] == "Waiting for DB review"),
        "{holds}"
    );

    // 6. MCP `parley_hold` set, list, release + `release` unlocks claim.
    let resps = mcp_session(
        &repo,
        &["--agent", "coord", "mcp"],
        &[
            mcp_call(
                1,
                "parley_hold",
                json!({
                    "action": "set",
                    "target": "lane:docs",
                    "reason": "Hold docs until schema settles",
                    "until": "4h"
                }),
            ),
            mcp_call(2, "parley_hold", json!({ "action": "list" })),
            mcp_call(
                3,
                "parley_hold",
                json!({ "action": "release", "target": "lane:pr-44" }),
            ),
        ],
    );
    assert!(mcp_text(&resps[0]).contains("ok hold"), "{}", resps[0]);
    assert!(mcp_text(&resps[1]).contains("lane:docs"), "{}", resps[1]);
    assert!(
        mcp_text(&resps[2]).contains("ok cleared 1 hold"),
        "{}",
        resps[2]
    );

    // Clearing hold on lane:pr-44 allows worker action without --override-hold.
    let (code, _, err) = run_parley(&repo, &["--agent", "worker", "act", "pr-merge", "pr:44"]);
    assert_eq!(code, 0, "act should succeed after hold release: {err}");
}

#[test]
fn test_watch_once_renders_standalone_holds_and_shared_pools() {
    let tmp = TempDir::new().unwrap();
    let root_a = tmp.path().join("repo-a");
    let root_b = tmp.path().join("repo-b");
    let pool_db = tmp.path().join("pools").join("watch-gpu.sqlite");

    for (dir, name) in [(&root_a, "repo-a"), (&root_b, "repo-b")] {
        std::fs::create_dir_all(dir.join("src")).unwrap();
        std::fs::write(dir.join("src/lib.rs"), "pub fn ok() {}\n").unwrap();
        git(dir, &["init", "-b", "main"]);
        git(dir, &["config", "user.email", "test@example.com"]);
        git(dir, &["config", "user.name", "Test"]);
        git(dir, &["add", "."]);
        git(dir, &["commit", "-m", name]);
        let (code, _, err) = run_parley(dir, &["init"]);
        assert_eq!(code, 0, "init {name} stderr={err}");
    }
    write_user_config(&format!(
        "[shared_resources.\"resource:watch-gpu\"]\nstore = {:?}\ncapacity = 1\n",
        pool_db.to_string_lossy().as_ref()
    ));

    assert_eq!(
        run_parley(
            &root_b,
            &[
                "--agent",
                "remote-holder",
                "claim",
                "resource:watch-gpu",
                "--intent",
                "gpu job"
            ]
        )
        .0,
        0
    );
    assert_eq!(
        run_parley(
            &root_a,
            &[
                "--agent",
                "local-waiter",
                "claim",
                "resource:watch-gpu",
                "--intent",
                "queued job"
            ]
        )
        .0,
        5
    );
    let (code, _, err) = run_parley(
        &root_a,
        &[
            "--agent",
            "local-waiter",
            "hold",
            "src/lib.rs",
            "--reason",
            "freeze before tag",
        ],
    );
    assert_eq!(code, 0, "hold stderr={err}");

    let (code, watch_md, err) = run_parley(&root_a, &["watch", "--once"]);
    assert_eq!(code, 0, "watch stderr={err}");
    assert!(watch_md.contains("### Active Holds"), "{watch_md}");
    assert!(watch_md.contains("freeze before tag"), "{watch_md}");
    assert!(watch_md.contains("### Shared Resources"), "{watch_md}");
    assert!(watch_md.contains("resource:watch-gpu"), "{watch_md}");
    assert!(watch_md.contains("remote-holder@"), "{watch_md}");
    assert!(watch_md.contains("local-waiter"), "{watch_md}");
}

/// Test results sent with a handoff over MCP are stored as sent or refused, never dropped.
#[test]
fn test_mcp_handoff_results_are_stored_or_refused() {
    let tmp = TempDir::new().unwrap();
    let repo = init_plain_repo(&tmp);
    assert_eq!(run_parley(&repo, &["--agent", "bob", "join"]).0, 0);
    let server = ["--format", "json", "--agent", "alice", "mcp"];
    let create = |verified: Value| {
        mcp_call(
            1,
            "parley_handoff",
            json!({ "action": "create", "summary": "s", "verified": verified }),
        )
    };
    let cmd = |exit: Value| json!([{ "command": "cargo test", "exit_code": exit }]);

    let accepted = [
        (json!(["cargo test"]), cmd(Value::Null)),
        (json!("cargo test"), cmd(Value::Null)),
        (json!([{ "command": "cargo test" }]), cmd(Value::Null)),
        (
            json!({ "command": "cargo test", "commit": "abc1234", "exit_code": 0 }),
            json!([{ "command": "cargo test", "exit_code": 0, "commit": "abc1234" }]),
        ),
        (
            json!("[{\"command\": \"cargo test\", \"exit_code\": 1}]"),
            cmd(json!(1)),
        ),
        (cmd(json!(0)), cmd(json!(0))),
        (cmd(json!("0")), cmd(json!(0))),
        (
            json!("[ -f Cargo.toml ]"),
            json!([{ "command": "[ -f Cargo.toml ]", "exit_code": null }]),
        ),
        (Value::Null, json!([])),
        (json!([]), json!([])),
    ];
    let reqs: Vec<Value> = accepted.iter().map(|(v, _)| create(v.clone())).collect();
    for (resp, (sent, stored)) in mcp_session(&repo, &server, &reqs).iter().zip(&accepted) {
        assert_ne!(resp["result"]["isError"], true, "{sent}: {resp}");
        assert_eq!(&mcp_json(resp)["handoff"]["verified"], stored, "{sent}");
    }

    let refused = [
        json!([{ "command": "cargo test", "passed": true }]),
        json!([{ "cmd": "cargo test", "exit_code": 1 }]),
        json!([{ "exit_code": 1 }]),
        json!([{ "command": "  ", "exit_code": 1 }]),
        json!([{ "command": "cargo test", "exit_code": "failed" }]),
        json!([{ "command": "cargo test", "exit_code": true }]),
        json!([{ "command": "cargo test", "exit_code": 1.5 }]),
        json!([{ "command": "cargo test", "exit_code": 4294967296i64 }]),
        json!([{ "command": "cargo test", "commit": 7 }]),
        json!(["cargo test", 1]),
        json!(true),
    ];
    let id = mcp_json(&mcp_session(&repo, &server, &[create(cmd(json!(1)))])[0])["handoff"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let amend = |v: &Value| {
        mcp_call(
            1,
            "parley_handoff",
            json!({ "action": "amend", "handoff_id": id, "verified": v }),
        )
    };
    let mut reqs: Vec<Value> = refused.iter().map(|v| create(v.clone())).collect();
    reqs.extend(refused.iter().map(amend));
    for (req, resp) in reqs.iter().zip(mcp_session(&repo, &server, &reqs)) {
        assert_eq!(resp["result"]["isError"], true, "{req}: {resp}");
        assert!(mcp_text(&resp).contains("`verified`"), "{resp}");
        assert!(mcp_text(&resp).contains("exit_code"), "{resp}");
    }

    // Amending keeps, replaces or clears the results; the receiver reads "not reported".
    let resps = mcp_session(
        &repo,
        &server,
        &[
            amend(&Value::Null),
            amend(&json!([])),
            amend(&json!("cargo test")),
        ],
    );
    assert_eq!(mcp_json(&resps[0])["handoff"]["verified"], cmd(json!(1)));
    assert_eq!(mcp_json(&resps[1])["handoff"]["verified"], json!([]));
    let resps = mcp_session(
        &repo,
        &["--agent", "bob", "mcp"],
        &[mcp_call(
            1,
            "parley_handoff",
            json!({ "action": "accept", "handoff_id": id }),
        )],
    );
    let text = mcp_text(&resps[0]);
    assert!(text.contains("cargo test"), "{text}");
    assert!(text.contains("exit code not reported"), "{text}");
}

/// Over MCP a message addresses agents the same way as on the command line.
#[test]
fn test_mcp_messages_and_replies_go_to_the_agent_named() {
    let tmp = TempDir::new().unwrap();
    let repo = init_plain_repo(&tmp);
    for a in ["bob", "carol"] {
        assert_eq!(run_parley(&repo, &["--agent", a, "join"]).0, 0);
    }
    let sent = mcp_session(
        &repo,
        &["--agent", "alice", "mcp"],
        &[
            mcp_call(1, "parley_message", json!({ "body": "@bob ready?" })),
            mcp_call(2, "parley_message", json!({ "body": "@nobodyhere hi" })),
            mcp_call(
                3,
                "parley_message",
                json!({ "body": "who can review?", "kind": "question" }),
            ),
        ],
    );
    assert!(mcp_text(&sent[0]).contains("to @bob"), "{}", sent[0]);
    assert_eq!(sent[1]["result"]["isError"], true, "{}", sent[1]);
    assert!(mcp_text(&sent[1]).contains("#all"), "{}", sent[1]);
    assert!(mcp_text(&sent[2]).contains("to #all"), "{}", sent[2]);
    let seq: String = mcp_text(&sent[2])
        .split('#')
        .nth(1)
        .unwrap()
        .chars()
        .take_while(char::is_ascii_digit)
        .collect();
    let reply = mcp_session(
        &repo,
        &["--agent", "carol", "mcp"],
        &[mcp_call(
            1,
            "parley_message",
            json!({ "body": "I can", "answers": seq }),
        )],
    );
    assert!(mcp_text(&reply[0]).contains("to @alice"), "{}", reply[0]);
}
