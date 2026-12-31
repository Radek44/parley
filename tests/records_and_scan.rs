//! Record files in `.parley/`, the secret scan, and what an MCP answer says about the call.

mod common;
use common::*;

const KEY: &str = "AKIAIOSFODNN7EXAMPLE";

fn ok(dir: &Path, args: &[&str]) -> String {
    let (code, out, err) = run_parley(dir, args);
    assert_eq!(code, 0, "{args:?}: {out}{err}");
    out
}

fn files(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    names
}

fn read(path: &Path) -> String {
    std::fs::read_to_string(path).unwrap()
}

#[test]
fn test_records_with_similar_names_get_their_own_files() {
    let tmp = TempDir::new().unwrap();
    let repo = init_plain_repo(&tmp);
    let dir = repo.join(".parley/decisions");
    ok(&repo, &["fact", "api.dates", "UTC", "--durable"]);
    ok(&repo, &["fact", "api-dates", "ISO 8601", "--durable"]);
    ok(&repo, &["fact", "API dates", "with a zone", "--durable"]);
    let names = files(&dir);
    assert_eq!(names.len(), 3, "{names:?}");
    assert!(names.contains(&"api-dates.md".to_string()), "{names:?}");
    assert!(read(&dir.join("api-dates.md")).contains("UTC"));

    // Later versions go into the file of the same key.
    ok(&repo, &["fact", "api-dates", "RFC 3339", "--durable"]);
    ok(&repo, &["fact", "api.dates", "local time", "--durable"]);
    assert_eq!(files(&dir), names);
    assert!(read(&dir.join("api-dates.md")).contains("local time"));
    std::fs::remove_file(dir.join("api-dates.md")).unwrap();
    ok(&repo, &["fact", "api-dates", "again", "--durable"]);
    assert_eq!(files(&dir).len(), 2, "one file for each key");

    for (id, title) in [("T.1", "first"), ("T-1", "second")] {
        let args = ["task", "add", "--id", id, "--title", title, "--durable"];
        ok(&repo, &args);
    }
    let names = files(&repo.join(".parley/tasks"));
    assert_eq!(names.len(), 2, "{names:?}");
    assert!(read(&repo.join(".parley/tasks/t-1.md")).contains("first"));

    git(&repo, &["add", ".parley"]);
    git(&repo, &["commit", "-qm", "records"]);
    let clone = tmp.path().join("clone");
    git(
        tmp.path(),
        &[
            "clone",
            "-q",
            &repo.to_string_lossy(),
            &clone.to_string_lossy(),
        ],
    );
    for _ in 0..2 {
        let brief = ok(&clone, &["--agent", "cy", "brief"]);
        assert!(
            brief.contains("`api-dates`: again") && brief.contains("`API dates`: with a zone"),
            "{brief}"
        );
    }
    let log = ok(&clone, &["--format", "json", "log"]);
    assert_eq!(
        log.matches("durable.ingested").count(),
        names.len() + 2,
        "read once each: {log}"
    );

    // A file somebody wrote by hand isn't replaced either.
    std::fs::write(dir.join("notes.md"), "my notes\n").unwrap();
    ok(&repo, &["fact", "notes", "a fact", "--durable"]);
    assert_eq!(read(&dir.join("notes.md")), "my notes\n");
}

#[test]
fn test_lists_show_committed_records_in_a_fresh_clone() {
    let tmp = TempDir::new().unwrap();
    let repo = init_plain_repo(&tmp);
    let ann = |args: &[&str]| ok(&repo, &[&["--agent", "ann"], args].concat());
    ann(&[
        "task",
        "add",
        "--id",
        "T-9",
        "--title",
        "Ship it",
        "--durable",
    ]);
    ann(&["handoff", "create", "--summary", "Half done", "--durable"]);
    ann(&[
        "propose",
        "create",
        "--title",
        "Use UTC",
        "--body",
        "Everywhere",
        "--durable",
    ]);
    git(&repo, &["add", ".parley"]);
    git(&repo, &["commit", "-qm", "records"]);

    let clone = |name: &str| {
        let target = tmp.path().join(name);
        let (from, to) = (repo.to_string_lossy(), target.to_string_lossy());
        git(tmp.path(), &["clone", "-q", &from, &to]);
        target
    };
    let lists: [(&[&str], &str); 4] = [
        (&["task", "list"], "Ship it"),
        (&["board"], "Ship it"),
        (&["handoff", "list"], "Half done"),
        (&["propose", "list"], "Use UTC"),
    ];
    for (i, (args, text)) in lists.iter().enumerate() {
        let out = ok(&clone(&format!("cli{i}")), args);
        assert!(out.contains(text), "{args:?}: {out}");
    }
    let calls = [
        ("parley_task", json!({ "action": "list" }), "Ship it"),
        ("parley_board", json!({}), "Ship it"),
        ("parley_propose", json!({ "action": "list" }), "Use UTC"),
    ];
    for (i, (tool, args, text)) in calls.into_iter().enumerate() {
        let dir = clone(&format!("mcp{i}"));
        let resp = mcp_session(&dir, &["--agent", "ben", "mcp"], &[mcp_call(1, tool, args)]);
        assert!(mcp_text(&resp[0]).contains(text), "{tool}: {}", resp[0]);
    }
}

#[test]
fn test_the_secret_scan_covers_every_text_of_a_record() {
    let tmp = TempDir::new().unwrap();
    let repo = init_plain_repo(&tmp);
    let command = format!("curl -H {KEY}");
    let link = "https://ann:hunter2@example.com/doc";
    let commands: [&[&str]; 12] = [
        &["msg", "hello", "--ref", link],
        &["task", "add", "--id", "T-1", "--title", "t", "--url", link],
        &["act", "push", link],
        &["claim", "a.txt", "--intent", &command],
        &[
            "with-lock",
            "resource:x",
            "--intent",
            &command,
            "--",
            "true",
        ],
        &["join", "--summary", &command],
        &["brief", "--summary", &command],
        &["leave", "--summary", &command],
        &[
            "fact",
            "a",
            "b",
            "--evidence-kind",
            "test",
            "--evidence-cmd",
            &command,
        ],
        &["fact", "a", "b", "--doc-ref", link],
        &[
            "task",
            "add",
            "--id",
            "T-1",
            "--title",
            "t",
            "--doc-ref",
            link,
        ],
        &[
            "handoff",
            "create",
            "--summary",
            "s",
            "--verified-cmd",
            &command,
        ],
    ];
    for args in commands {
        let args = [&["--agent", "ann"], args].concat();
        let (code, out, err) = run_parley(&repo, &args);
        assert_eq!(code, 4, "{args:?}: {out}{err}");
        let log = ok(&repo, &["--format", "json", "log"]);
        assert!(!log.contains(KEY) && !log.contains("hunter2"), "{args:?}");

        let at = args.iter().position(|a| *a == "--").unwrap_or(args.len());
        let mut allowed = args.clone();
        allowed.insert(at, "--allow-secret-like");
        ok(&repo, &allowed);
        // For the next round everything is new again.
        std::fs::remove_dir_all(repo.join(".git/parley")).unwrap();
    }
}

#[test]
fn test_with_lock_runs_a_command_with_a_key_and_records_it_without() {
    let tmp = TempDir::new().unwrap();
    let repo = init_plain_repo(&tmp);
    let out = ok(
        &repo,
        &["with-lock", "resource:x", "--", "echo", "use", KEY],
    );
    assert!(out.contains(KEY) || out.is_empty(), "{out}");
    let log = ok(&repo, &["--format", "json", "log"]);
    assert!(log.contains("REDACTED") && !log.contains(KEY), "{log}");
}

#[test]
fn test_a_refused_durable_record_changes_nothing() {
    let tmp = TempDir::new().unwrap();
    let repo = init_plain_repo(&tmp);
    let ann = |args: &[&str]| run_parley(&repo, &[&["--agent", "ann"], args].concat());
    ok(
        &repo,
        &["--agent", "ann", "handoff", "create", "--summary", "first"],
    );
    ok(
        &repo,
        &[
            "--agent", "ann", "task", "add", "--id", "T-1", "--title", "t",
        ],
    );
    let before = ok(&repo, &["--format", "json", "handoff", "list"]);

    let text = format!("use {KEY}");
    let handoff = [
        "handoff",
        "create",
        "--summary",
        "s",
        "--remaining",
        KEY,
        "--allow-secret-like",
    ];
    let commands: [&[&str]; 4] = [
        &[&handoff[..], &["--durable"]].concat(),
        &["fact", "k", &text, "--durable", "--allow-secret-like"],
        &[
            "task",
            "add",
            "--id",
            "T-2",
            "--title",
            "t",
            "--repro-cmd",
            &text,
            "--durable",
            "--allow-secret-like",
        ],
        &[
            "propose",
            "create",
            "--title",
            "t",
            "--body",
            &text,
            "--durable",
            "--allow-secret-like",
        ],
    ];
    for args in commands {
        let (code, out, err) = ann(args);
        assert_eq!(code, 4, "{args:?}: {out}{err}");
    }
    assert_eq!(ok(&repo, &["--format", "json", "handoff", "list"]), before);
    let log = ok(&repo, &["--format", "json", "log"]);
    for kind in ["fact.recorded", "proposal.", "T-2", "superseded"] {
        assert!(!log.contains(kind), "{kind}: {log}");
    }

    // In a batch only the refused line fails.
    let lines = format!(
        "{}\n{}\n",
        json!({ "key": "bad", "statement": text, "durable": true, "allow_secret_like": true }),
        json!({ "key": "good", "statement": "fine", "durable": true })
    );
    let file = tmp.path().join("facts.jsonl");
    std::fs::write(&file, lines).unwrap();
    let (_, out, err) = ann(&[
        "--format",
        "json",
        "fact",
        "--file",
        &file.to_string_lossy(),
    ]);
    let report: Value = serde_json::from_str(&out).unwrap_or_else(|_| panic!("{out}{err}"));
    assert_eq!(
        (&report["succeeded"], &report["failed"]),
        (&json!(1), &json!(1)),
        "{report}"
    );
    assert_eq!(files(&repo.join(".parley/decisions")), ["good.md"]);
    assert!(!ok(&repo, &["--format", "json", "log"]).contains("bad"));
}

#[test]
fn test_a_committed_handoff_with_key_like_text_can_still_be_accepted() {
    let tmp = TempDir::new().unwrap();
    let repo = init_plain_repo(&tmp);
    ok(
        &repo,
        &[
            "--agent",
            "ann",
            "handoff",
            "create",
            "--summary",
            "s",
            "--remaining",
            "x",
            "--durable",
        ],
    );
    let dir = repo.join(".parley/handoffs");
    let path = dir.join(&files(&dir)[0]);
    std::fs::write(&path, read(&path).replace("- x", &format!("- {KEY}"))).unwrap();
    let id = path.file_stem().unwrap().to_string_lossy().into_owned();
    ok(&repo, &["handoff", "list"]);
    ok(&repo, &["--agent", "ben", "handoff", "accept", &id]);
    let text = read(&path);
    assert!(text.contains("accepted") && text.contains(KEY), "{text}");
}

#[test]
fn test_mcp_accepts_other_parameter_names_without_a_note() {
    let tmp = TempDir::new().unwrap();
    let repo = init_plain_repo(&tmp);
    ok(
        &repo,
        &[
            "--agent", "ben", "task", "add", "--id", "R-1", "--title", "q", "--kind", "request",
        ],
    );
    let mut calls = Vec::new();
    for name in [
        "globs", "paths", "path", "files", "file", "glob", "patterns",
    ] {
        calls.push(("parley_claim", json!({ name: ["a.txt"] })));
    }
    for name in ["body", "message", "text", "content"] {
        calls.push(("parley_message", json!({ "to": ["@ben"], name: "hi" })));
    }
    calls.push(("parley_message", json!({ "body": "x", "answers": "R-1" })));
    calls.push(("parley_message", json!({ "body": "x", "reply_to": "R-1" })));
    calls.push((
        "parley_fact",
        json!({ "key": "k", "statement": "s", "evidence": "seen" }),
    ));
    calls.push((
        "parley_task",
        json!({ "action": "add", "id": "T-1", "title": "t" }),
    ));
    let requests: Vec<Value> = calls
        .iter()
        .enumerate()
        .map(|(i, (tool, args))| mcp_call(i as u64, tool, args.clone()))
        .collect();
    let resp = mcp_session(&repo, &["--agent", "ann", "mcp"], &requests);
    for (call, resp) in calls.iter().zip(&resp) {
        let text = mcp_text(resp);
        assert_eq!(resp["result"]["isError"], false, "{call:?}: {text}");
        assert!(!text.contains("didn't use"), "{call:?}: {text}");
    }
}

#[test]
fn test_mcp_answers_say_what_was_not_used_or_looks_like_a_key() {
    let tmp = TempDir::new().unwrap();
    let repo = init_plain_repo(&tmp);
    let intent = format!("use {KEY}");
    let claim = |extra: Value| {
        let mut args = json!({ "action": "acquire", "globs": ["a.txt"] });
        let extra = extra.as_object().unwrap().clone();
        args.as_object_mut().unwrap().extend(extra);
        args
    };
    let server = ["--agent", "ann", "mcp"];
    let calls = [
        mcp_call(
            1,
            "parley_claim",
            claim(json!({ "ttl": 60, "strickt": true })),
        ),
        mcp_call(
            2,
            "parley_claim",
            claim(json!({ "ttl_seconds": 60, "format": "text" })),
        ),
        mcp_call(
            3,
            "parley_claim",
            claim(json!({ "ttl": 60, "format": "json" })),
        ),
        mcp_call(4, "parley_message", json!({ "txt": "hello" })),
        mcp_call(5, "parley_claim", claim(json!({ "intent": intent }))),
        mcp_call(
            6,
            "parley_claim",
            claim(json!({ "intent": intent, "allow_secret_like": true })),
        ),
        mcp_call(7, "parley_act", json!({ "action": "list" })),
    ];
    let resp = mcp_session(&repo, &server, &calls);
    let text = |i: usize| mcp_text(&resp[i]);
    assert!(text(0).starts_with("ok claim"), "{}", text(0));
    assert!(
        text(0).contains("`strickt`") && text(0).contains("`ttl`"),
        "{}",
        text(0)
    );
    assert!(!text(1).contains("note:"), "{}", text(1));
    let val: Value = serde_json::from_str(text(2)).unwrap();
    assert!(
        val["call_notes"][0].as_str().unwrap().contains("`ttl`"),
        "{val}"
    );
    assert_eq!(resp[3]["result"]["isError"], true);
    assert!(text(3).contains("`txt`"), "{}", text(3));
    assert_eq!(resp[4]["result"]["isError"], true, "{}", text(4));
    assert_eq!(resp[5]["result"]["isError"], false, "{}", text(5));
    assert!(!text(6).contains("note:"), "{}", text(6));

    write_user_config("[security]\nsecret_action = \"warn\"\n");
    let calls = [
        mcp_call(1, "parley_claim", claim(json!({ "intent": intent }))),
        mcp_call(2, "parley_board", json!({})),
    ];
    let resp = mcp_session(&repo, &server, &calls);
    let first = mcp_text(&resp[0]);
    assert!(
        first.contains("note: possible AWS Access Key") && first.contains("`intent`"),
        "{first}"
    );
    assert!(!mcp_text(&resp[1]).contains("note: possible"));
}

#[test]
fn test_the_mcp_token_is_not_shown_and_not_empty() {
    let tmp = TempDir::new().unwrap();
    let repo = init_plain_repo(&tmp);
    let token = [("PARLEY_MCP_TOKEN", "my-token-value")];
    let (code, out, _) = run_parley_env(&repo, &["mcp", "--help"], &token);
    assert_eq!(code, 0);
    assert!(
        out.contains("PARLEY_MCP_TOKEN") && !out.contains("my-token-value"),
        "{out}"
    );

    let mut child = parley_command()
        .current_dir(&repo)
        .env("PARLEY_MCP_TOKEN", " ")
        .args(["mcp", "--http", "127.0.0.1:0"])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    for _ in 0..100 {
        if let Some(status) = child.try_wait().unwrap() {
            assert_eq!(status.code(), Some(2));
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    child.kill().unwrap();
    panic!("the server started with an empty token");
}

#[cfg(unix)]
#[test]
fn test_a_new_store_folder_is_private_and_an_existing_one_unchanged() {
    use std::os::unix::fs::PermissionsExt;
    let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
    let tmp = TempDir::new().unwrap();
    let repo = init_plain_repo(&tmp);
    let store = repo.join(".git/parley");
    ok(&repo, &["enable"]);
    assert_eq!(mode(&store), 0o700);
    std::fs::set_permissions(&store, std::fs::Permissions::from_mode(0o755)).unwrap();
    ok(&repo, &["claim", "a.txt"]);
    assert_eq!(mode(&store), 0o755);

    let plain = tmp.path().join("plain");
    std::fs::create_dir_all(&plain).unwrap();
    let before = mode(&plain);
    ok(&plain, &["claim", "a.txt"]);
    assert_eq!(mode(&plain.join(".parley/local")), 0o700);
    assert_eq!(mode(&plain), before);
}
