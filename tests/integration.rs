use parley::config::Config;
use parley::store::Store;
use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Write};
use std::path::Path;
use std::process::{Command, Stdio};
use tempfile::TempDir;

fn bin() -> &'static str {
    env!("CARGO_BIN_EXE_parley")
}

fn git(dir: &Path, args: &[&str]) {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .output()
        .expect("run git");
    assert!(
        out.status.success(),
        "git {:?} failed: {}",
        args,
        String::from_utf8_lossy(&out.stderr)
    );
}

fn run_parley(dir: &Path, args: &[&str]) -> (i32, String, String) {
    run_parley_env(dir, args, &[])
}

/// Runs parley with a scrubbed identity environment (so results don't depend on
/// whether the test runner itself is inside an agent harness) plus `envs`.
fn run_parley_env(dir: &Path, args: &[&str], envs: &[(&str, &str)]) -> (i32, String, String) {
    let mut cmd = Command::new(bin());
    cmd.current_dir(dir);
    for k in [
        "PARLEY_AGENT_ID",
        "PARLEY_DIR",
        "PARLEY_HARNESS",
        "CLAUDECODE",
        "CLAUDE_CODE_ENTRYPOINT",
    ] {
        cmd.env_remove(k);
    }
    cmd.envs(envs.iter().copied());
    let out = cmd.args(args).output().expect("run parley");
    (
        out.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

fn setup_repo_with_worktree() -> (TempDir, std::path::PathBuf, std::path::PathBuf) {
    let tmp = TempDir::new().unwrap();
    let main_repo = tmp.path().join("main");
    let wt_auth = tmp.path().join("wt-auth");
    std::fs::create_dir_all(&main_repo).unwrap();
    std::fs::create_dir_all(main_repo.join("src/auth")).unwrap();
    std::fs::write(main_repo.join("README.md"), "# Test Repo\n").unwrap();
    std::fs::write(main_repo.join("src/auth/jwt.rs"), "pub fn sign() {}\n").unwrap();

    git(&main_repo, &["init", "-b", "main"]);
    git(&main_repo, &["config", "user.email", "test@example.com"]);
    git(&main_repo, &["config", "user.name", "Test User"]);
    git(&main_repo, &["add", "."]);
    git(&main_repo, &["commit", "-m", "init"]);

    git(
        &main_repo,
        &[
            "worktree",
            "add",
            "-b",
            "feat/auth",
            wt_auth.to_str().unwrap(),
        ],
    );

    (tmp, main_repo, wt_auth)
}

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
fn test_stdio_mcp_server_end_to_end() {
    let (_tmp, main_repo, _wt_auth) = setup_repo_with_worktree();

    let mut child = Command::new(bin())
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
fn test_project_id_and_shared_sibling_clones() {
    let tmp = TempDir::new().unwrap();
    let fake_home = tmp.path().join("home");
    let clone_a = tmp.path().join("clone-https");
    let clone_b = tmp.path().join("clone-ssh");
    std::fs::create_dir_all(&fake_home).unwrap();
    std::fs::create_dir_all(&clone_a).unwrap();
    std::fs::create_dir_all(&clone_b).unwrap();

    // Clone A uses HTTPS origin + shared storage mode.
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
    std::fs::create_dir_all(clone_a.join(".parley")).unwrap();
    std::fs::write(
        clone_a.join(".parley/config.toml"),
        "schema_version = 2\n\n[storage]\nmode = \"shared\"\n",
    )
    .unwrap();

    // Clone B uses SSH origin + shared storage mode (no shared .git dir!).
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
    std::fs::create_dir_all(clone_b.join(".parley")).unwrap();
    std::fs::write(
        clone_b.join(".parley/config.toml"),
        "schema_version = 2\n\n[storage]\nmode = \"shared\"\n",
    )
    .unwrap();

    // Record a fact in clone_a using HOME=fake_home.
    let out_a = Command::new(bin())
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
    let out_b = Command::new(bin())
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
    assert!(proj_id.starts_with("demorepo-"), "proj_id={proj_id}");
    assert_eq!(brief_b["facts"][0]["key"], "shared.rule");
    assert!(fake_home
        .join(format!(".local/share/parley/projects/{proj_id}/state.db"))
        .is_file());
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

    let mut child = Command::new(bin())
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
    let mut child = Command::new(bin())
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

fn init_plain_repo(tmp: &TempDir) -> std::path::PathBuf {
    let repo = tmp.path().join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    git(&repo, &["init", "-b", "main"]);
    git(&repo, &["config", "user.email", "test@example.com"]);
    git(&repo, &["config", "user.name", "Test User"]);
    std::fs::write(repo.join("README.md"), "# Repo\n").unwrap();
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "-m", "init"]);
    repo
}

fn status_json(repo: &Path) -> Value {
    let (code, out, err) = run_parley(repo, &["--format", "json", "status"]);
    assert_eq!(code, 0, "stderr={err}");
    serde_json::from_str(&out).unwrap()
}

fn active_session_ids(st: &Value) -> Vec<String> {
    st["sessions"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|s| s["status"] == "active")
        .map(|s| s["agent_id"].as_str().unwrap().to_string())
        .collect()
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

fn reality_kinds(brief: &Value) -> Vec<String> {
    brief["reality_warnings"]
        .as_array()
        .unwrap()
        .iter()
        .map(|w| w["kind"].as_str().unwrap().to_string())
        .collect()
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

/// Spawns `parley mcp` in `dir` with no `--harness`, sends `initialize` carrying
/// `clientInfo`, and returns the result object.
/// Parses a `tools/call` response from a server started with `--format json` (or a call that
/// passed `format: "json"`): the result object is compact JSON in the single text block.
fn mcp_json(resp: &Value) -> Value {
    let result = &resp["result"];
    assert!(
        result.get("structuredContent").is_none(),
        "tool results carry one text block only: {resp}"
    );
    let text = result["content"][0]["text"]
        .as_str()
        .unwrap_or_else(|| panic!("missing text content: {resp}"));
    serde_json::from_str(text).unwrap_or_else(|e| panic!("text is not JSON ({e}): {text}"))
}

fn mcp_initialize(dir: &Path, client_name: &str) -> Value {
    let mut child = Command::new(bin())
        .current_dir(dir)
        .env_remove("PARLEY_AGENT_ID")
        .env_remove("PARLEY_DIR")
        .env_remove("PARLEY_HARNESS")
        .env_remove("CLAUDECODE")
        .env_remove("CLAUDE_CODE_ENTRYPOINT")
        .arg("mcp")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn parley mcp");
    let mut stdin = child.stdin.take().unwrap();
    let mut reader = BufReader::new(child.stdout.take().unwrap());
    let req = json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "initialize",
        "params": {
            "protocolVersion": "2024-11-05",
            "capabilities": {},
            "clientInfo": { "name": client_name, "version": "1.0.0" }
        }
    });
    writeln!(stdin, "{}", serde_json::to_string(&req).unwrap()).unwrap();
    stdin.flush().unwrap();
    let mut line = String::new();
    reader.read_line(&mut line).unwrap();
    drop(stdin);
    let _ = child.wait();
    let resp: Value = serde_json::from_str(&line).expect("valid json-rpc response");
    resp["result"].clone()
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
    let mut child = Command::new(bin())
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
    let mut mcp_enable = Command::new(bin())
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

    let mut mcp_root = Command::new(bin())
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
    let mut child = Command::new(bin())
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
    assert_eq!(stats["source"], "live_telemetry");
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
        claude_settings.contains("--no-ack"),
        "expected --no-ack in .claude/settings.json: {claude_settings}"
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
    let mut child = Command::new(bin())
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
    let mut child = Command::new(bin())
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

        let mut child = Command::new(&live_bin)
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
    let mut child = Command::new(bin())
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
    let mut child = Command::new(bin())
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
    assert_eq!(c, 0, "w3 queue failed: {err}");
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
    assert_eq!(c, 0, "w4 queue failed: {err}");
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
    let mut child = std::process::Command::new(bin())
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
        let mut child = std::process::Command::new(bin())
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
    let mut mcp_child = Command::new(bin())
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
fn test_sweep_version_guard_outdated_mcp_warning_and_sweeper_build_events() {
    use rusqlite::Connection;
    use std::io::{BufRead, BufReader, Write};
    use std::process::{Command, Stdio};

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
    let mut mcp_child = Command::new(bin())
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

    // Legacy ~/.claude/settings.json missing Notification hook.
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
    assert_eq!(claude["missing_hooks"], serde_json::json!(["Notification"]));

    let (c, doc_md, _) = run_parley_env(
        &repo,
        &["doctor", "--global", "--home", &fake_home_s],
        &env_home,
    );
    assert_eq!(c, 0);
    assert!(
        doc_md.contains("hooks: partial (missing: Notification)"),
        "expected partial hook line in doctor --global markdown: {doc_md}"
    );

    // 2. parley upgrade flags missing Notification and recommends `parley setup --hooks-only`.
    let (c, upg_s, err) = run_parley_env(&repo, &["--format", "json", "upgrade"], &env_home);
    assert_eq!(c, 0, "upgrade failed: {err}");
    let upg: Value = serde_json::from_str(&upg_s).unwrap();
    assert_eq!(
        upg["missing_claude_hooks"],
        serde_json::json!(["Notification"])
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
fn test_upgrade_notify_20_finished_workers_single_live_server_dry_run_and_cap() {
    use std::io::{BufRead, BufReader, Write};
    use std::process::{Command, Stdio};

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
    let mut mcp_child = Command::new(bin())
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
        md_out.contains("47 older broadcast(s) omitted; run `parley log` to read"),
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
    let mut child = Command::new(bin())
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

/// Sends newline-delimited JSON-RPC requests to a fresh stdio MCP server and returns the
/// responses keyed by request id.
fn mcp_session(dir: &Path, server_args: &[&str], requests: &[Value]) -> Vec<Value> {
    mcp_session_env(dir, server_args, &[], requests)
}

fn mcp_session_env(
    dir: &Path,
    server_args: &[&str],
    envs: &[(&str, &str)],
    requests: &[Value],
) -> Vec<Value> {
    let mut child = Command::new(bin())
        .current_dir(dir)
        .env_remove("PARLEY_AGENT_ID")
        .env_remove("PARLEY_DIR")
        .env_remove("PARLEY_HARNESS")
        .env_remove("CLAUDECODE")
        .env_remove("CLAUDE_CODE_ENTRYPOINT")
        .envs(envs.iter().copied())
        .args(server_args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .expect("spawn parley mcp");
    let mut stdin = child.stdin.take().unwrap();
    let mut reader = BufReader::new(child.stdout.take().unwrap());
    let mut responses = Vec::new();
    for req in requests {
        writeln!(stdin, "{req}").unwrap();
        stdin.flush().unwrap();
        let mut line = String::new();
        reader.read_line(&mut line).unwrap();
        responses.push(serde_json::from_str(&line).expect("valid json-rpc response"));
    }
    drop(stdin);
    assert!(child.wait().unwrap().success());
    responses
}

fn mcp_call(id: u64, tool: &str, arguments: Value) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "method": "tools/call",
        "params": { "name": tool, "arguments": arguments }
    })
}

fn mcp_text(resp: &Value) -> &str {
    resp["result"]["content"][0]["text"]
        .as_str()
        .unwrap_or_else(|| panic!("missing text content: {resp}"))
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

/// Runs a hook the way Claude Code does: one JSON payload on stdin.
fn run_hook_with_payload(dir: &Path, args: &[&str], payload: &Value) -> (i32, String, String) {
    let mut child = Command::new(bin())
        .current_dir(dir)
        .env_remove("PARLEY_AGENT_ID")
        .env_remove("PARLEY_DIR")
        .env_remove("PARLEY_HARNESS")
        .env_remove("CLAUDECODE")
        .env_remove("CLAUDE_CODE_ENTRYPOINT")
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn parley hook");
    child
        .stdin
        .take()
        .unwrap()
        .write_all(payload.to_string().as_bytes())
        .unwrap();
    let out = child.wait_with_output().unwrap();
    (
        out.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

/// Parses a hook's stdout as the single JSON object Claude Code expects.
fn hook_reply(stdout: &str) -> Value {
    serde_json::from_str(stdout.trim())
        .unwrap_or_else(|e| panic!("hook stdout is not one JSON object ({e}): {stdout:?}"))
}

fn peer_msg(repo: &Path, args: &[&str]) {
    let mut full = vec!["--agent", "peer", "msg", "--allow-unknown-recipient"];
    full.extend_from_slice(args);
    let (code, _, err) = run_parley(repo, &full);
    assert_eq!(code, 0, "peer msg {args:?}: {err}");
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
        brief.matches("while you hold an active claim").count(),
        1,
        "one warning for the live overlap:\n{brief}"
    );
    assert!(
        brief.contains("`second` claimed [docs/plan.md]") && brief.contains("fix typo"),
        "{brief}"
    );
    assert!(
        !brief.contains("Your ended claim"),
        "the released claim is history while the owner holds the path again:\n{brief}"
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

#[test]
fn test_shared_resource_pool_cross_project_isolation_capacity_mismatch_and_errors() {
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
    let append_shared_cfg = |dir: &Path, cap: u32, store_path: &Path| {
        let cfg_path = dir.join(".parley").join("config.toml");
        std::fs::create_dir_all(cfg_path.parent().unwrap()).unwrap();
        let existing = std::fs::read_to_string(&cfg_path).unwrap_or_default();
        std::fs::write(
            &cfg_path,
            format!("{existing}\n{}", shared_toml(cap, store_path)),
        )
        .unwrap();
    };
    append_shared_cfg(&root_a, 1, &pool_db);
    append_shared_cfg(&root_b, 1, &pool_db);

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
    assert_eq!(res_a.0, 0, "stderr_a={}", res_a.2);
    assert_eq!(res_b.0, 0, "stderr_b={}", res_b.2);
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
    assert_eq!(code, 0, "stderr={d_q_err}");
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

    // 3. Third root without [shared_resources] uses private local store and is unaffected.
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

    let cfg_b_path = root_b.join(".parley").join("config.toml");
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
        let cfg_path = dir.join(".parley").join("config.toml");
        std::fs::create_dir_all(cfg_path.parent().unwrap()).unwrap();
        std::fs::write(
            &cfg_path,
            format!(
                "[shared_resources.\"resource:watch-gpu\"]\nstore = {:?}\ncapacity = 1\n",
                pool_db.to_string_lossy().as_ref()
            ),
        )
        .unwrap();
    }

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
        0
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
