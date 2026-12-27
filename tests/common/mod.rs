#![allow(dead_code, unused_imports)]

pub use parley::config::Config;
pub use parley::store::Store;
pub use serde_json::{json, Value};
pub use std::io::{BufRead, BufReader, Write};
pub use std::path::Path;
pub use std::process::{Command, Stdio};
pub use tempfile::TempDir;

pub fn bin() -> &'static str {
    env!("CARGO_BIN_EXE_parley")
}

thread_local! {
    /// One scratch home per test: every test runs on its own thread, and the folder is
    /// removed when that thread ends.
    static TEST_HOME: TempDir = TempDir::new().expect("create scratch home");
}

/// The home folder that parley sees in the current test. Threads that a test starts itself
/// get a home of their own; pass `HOME` explicitly where they have to share one.
pub fn test_home() -> std::path::PathBuf {
    TEST_HOME.with(|home| home.path().to_path_buf())
}

/// Writes the user's own `~/.parley/config.toml` in the scratch home of this test.
pub fn write_user_config(contents: &str) -> std::path::PathBuf {
    let dir = test_home().join(".parley");
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("config.toml");
    std::fs::write(&path, contents).unwrap();
    path
}

/// A parley command that never sees the contributor's home folder, agent identity or
/// project overrides. Anything set on it afterwards still wins.
pub fn parley_command() -> Command {
    parley_command_for(Path::new(bin()))
}

pub fn parley_command_for(program: &Path) -> Command {
    let mut cmd = Command::new(program);
    for key in [
        "PARLEY_AGENT_ID",
        "PARLEY_DIR",
        "PARLEY_HARNESS",
        "PARLEY_HOME",
        "PARLEY_PROJECT",
        "CLAUDECODE",
        "CLAUDE_CODE_ENTRYPOINT",
        "CLAUDE_CODE_SESSION_ID",
        "CLAUDE_PID",
    ] {
        cmd.env_remove(key);
    }
    cmd.env("HOME", test_home());
    cmd
}

pub fn git(dir: &Path, args: &[&str]) {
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

pub fn run_parley(dir: &Path, args: &[&str]) -> (i32, String, String) {
    run_parley_env(dir, args, &[])
}

/// Runs parley with a scrubbed identity environment (so results don't depend on
/// whether the test runner itself is inside an agent harness) plus `envs`.
pub fn run_parley_env(dir: &Path, args: &[&str], envs: &[(&str, &str)]) -> (i32, String, String) {
    let mut cmd = parley_command();
    cmd.current_dir(dir);
    cmd.envs(envs.iter().copied());
    let out = cmd.args(args).output().expect("run parley");
    (
        out.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

pub fn setup_repo_with_worktree() -> (TempDir, std::path::PathBuf, std::path::PathBuf) {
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

pub fn init_plain_repo(tmp: &TempDir) -> std::path::PathBuf {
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

pub fn status_json(repo: &Path) -> Value {
    let (code, out, err) = run_parley(repo, &["--format", "json", "status"]);
    assert_eq!(code, 0, "stderr={err}");
    serde_json::from_str(&out).unwrap()
}

pub fn active_session_ids(st: &Value) -> Vec<String> {
    st["sessions"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|s| s["status"] == "active")
        .map(|s| s["agent_id"].as_str().unwrap().to_string())
        .collect()
}

pub fn reality_kinds(brief: &Value) -> Vec<String> {
    brief["reality_warnings"]
        .as_array()
        .unwrap()
        .iter()
        .map(|w| w["kind"].as_str().unwrap().to_string())
        .collect()
}

/// Spawns `parley mcp` in `dir` with no `--harness`, sends `initialize` carrying
/// `clientInfo`, and returns the result object.
/// Parses a `tools/call` response from a server started with `--format json` (or a call that
/// passed `format: "json"`): the result object is compact JSON in the single text block.
pub fn mcp_json(resp: &Value) -> Value {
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

pub fn mcp_initialize(dir: &Path, client_name: &str) -> Value {
    let mut child = parley_command()
        .current_dir(dir)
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

/// Sends newline-delimited JSON-RPC requests to a fresh stdio MCP server and returns the
/// responses keyed by request id.
pub fn mcp_session(dir: &Path, server_args: &[&str], requests: &[Value]) -> Vec<Value> {
    mcp_session_env(dir, server_args, &[], requests)
}

pub fn mcp_session_env(
    dir: &Path,
    server_args: &[&str],
    envs: &[(&str, &str)],
    requests: &[Value],
) -> Vec<Value> {
    let mut child = parley_command()
        .current_dir(dir)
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

pub fn mcp_call(id: u64, tool: &str, arguments: Value) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "method": "tools/call",
        "params": { "name": tool, "arguments": arguments }
    })
}

pub fn mcp_text(resp: &Value) -> &str {
    resp["result"]["content"][0]["text"]
        .as_str()
        .unwrap_or_else(|| panic!("missing text content: {resp}"))
}

/// Runs a hook the way Claude Code does: one JSON payload on stdin.
pub fn run_hook_with_payload(dir: &Path, args: &[&str], payload: &Value) -> (i32, String, String) {
    let mut child = parley_command()
        .current_dir(dir)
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
pub fn hook_reply(stdout: &str) -> Value {
    serde_json::from_str(stdout.trim())
        .unwrap_or_else(|e| panic!("hook stdout is not one JSON object ({e}): {stdout:?}"))
}

pub fn peer_msg(repo: &Path, args: &[&str]) {
    let mut full = vec!["--agent", "peer", "msg", "--allow-unknown-recipient"];
    full.extend_from_slice(args);
    let (code, _, err) = run_parley(repo, &full);
    assert_eq!(code, 0, "peer msg {args:?}: {err}");
}
