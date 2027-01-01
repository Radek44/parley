//! Settings that do nothing, the hooks of `setup` and `init --hooks`, and the git check.

mod common;
use common::*;

fn ok(dir: &Path, args: &[&str]) -> String {
    let (code, out, err) = run_parley(dir, args);
    assert_eq!(code, 0, "{args:?}: {out}{err}");
    out
}

fn write(path: &Path, contents: &str) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, contents).unwrap();
}

fn repo_config(repo: &Path, contents: &str) {
    write(&repo.join(".parley/config.toml"), contents);
}

fn doctor(dir: &Path) -> Value {
    serde_json::from_str(&ok(dir, &["--format", "json", "doctor"])).unwrap()
}

#[test]
fn test_settings_without_effect_are_reported_and_stop_nothing() {
    let tmp = TempDir::new().unwrap();
    let repo = init_plain_repo(&tmp);
    repo_config(
        &repo,
        "[claims]\nenforcement = \"stirct\"\nenforcment = \"strict\"\n",
    );
    let (code, out, err) = run_parley(&repo, &["--format", "json", "status"]);
    assert_eq!(code, 0, "{err}");
    assert!(serde_json::from_str::<Value>(&out).is_ok(), "{out}");
    assert!(err.contains("`claims.enforcment`"), "{err}");
    assert!(
        err.contains("`stirct`") && err.contains("advisory, strict"),
        "{err}"
    );

    let report = doctor(&repo);
    assert_eq!(report["claim_mode"], "advisory");
    assert_eq!(report["config_warnings"].as_array().unwrap().len(), 2);
    let brief = ok(&repo, &["brief", "--agent", "ann"]);
    assert!(brief.contains("claims.enforcment"), "{brief}");

    // The user's own file is checked too.
    repo_config(&repo, "[claims]\nenforcement = \"strict\"\n");
    write_user_config("[claims]\nenforcement = \"strict\"\n[secruity]\nscan_secrets = true\n");
    let (_, _, err) = run_parley(&repo, &["status"]);
    assert!(err.contains("~/.parley/config.toml"), "{err}");
    assert!(
        err.contains("`secruity`") && err.contains("`claims`"),
        "{err}"
    );
    assert_eq!(doctor(&repo)["claim_mode"], "strict");
}

#[test]
fn test_init_writes_only_settings_that_do_something() {
    let tmp = TempDir::new().unwrap();
    let repo = init_plain_repo(&tmp);
    ok(&repo, &["init", "--durable"]);
    let written = std::fs::read_to_string(repo.join(".parley/config.toml")).unwrap();
    assert!(written.contains("enforcement"), "{written}");
    assert!(!written.contains("sync") && !written.contains("schema_version"));

    // Files from earlier versions have both, and stay quiet.
    let old = format!("schema_version = 2\n{written}\n[sync]\norphan_branch = \"x\"\n");
    repo_config(&repo, &old);
    let (code, _, err) = run_parley(&repo, &["status"]);
    assert_eq!((code, err.as_str()), (0, ""));
}

fn hook_commands(settings: &Path) -> Vec<String> {
    let val: Value = serde_json::from_str(&std::fs::read_to_string(settings).unwrap()).unwrap();
    let mut out = Vec::new();
    for (event, entries) in val["hooks"].as_object().unwrap() {
        for entry in entries.as_array().unwrap() {
            for item in entry["hooks"].as_array().unwrap() {
                let matcher = entry["matcher"].as_str().unwrap_or("-");
                out.push(format!(
                    "{event} {matcher} {}",
                    item["command"].as_str().unwrap()
                ));
            }
        }
    }
    out.sort();
    out
}

#[test]
fn test_init_and_setup_install_the_same_hooks() {
    let tmp = TempDir::new().unwrap();
    let repo = init_plain_repo(&tmp);
    let shared = repo.join(".claude/settings.json");
    let old = json!({ "hooks": {
        "SessionStart": [{ "hooks": [{ "type": "command",
            "command": "parley brief --harness claude-code --format md --no-ack" }] }],
        "SessionEnd": [{ "hooks": [{ "type": "command",
            "command": "parley leave --harness claude-code" }] }]
    }});
    write(&shared, &old.to_string());
    assert_eq!(doctor(&repo)["repo_claude_hooks"], "partial");
    ok(&repo, &["init", "--hooks"]);
    let commands = hook_commands(&shared);
    assert_eq!(commands.len(), 6, "{commands:#?}");
    assert!(
        commands.iter().all(|c| c.contains(" parley hook ")),
        "{commands:#?}"
    );
    assert!(
        commands.iter().any(|c| c.contains("NotebookEdit")),
        "{commands:#?}"
    );
    let report = doctor(&repo);
    assert_eq!(report["repo_claude_hooks"], "configured");
    assert_eq!(report["home_claude_hooks"], "missing");
    assert_eq!(report["claude_hooks_configured"], true);
    assert_eq!(report["git_check"], "installed");
    assert!(report.get("hooks_warning").is_none(), "{report}");

    let home = test_home();
    let home_str = home.to_string_lossy().into_owned();
    let args = [
        "setup",
        "--hooks-only",
        "--home",
        &home_str,
        "--bin-path",
        "/opt/parley",
    ];
    ok(&repo, &args);
    let own = hook_commands(&home.join(".claude/settings.json"));
    let plain: Vec<String> = own
        .iter()
        .map(|c| c.replace("/opt/parley", "parley"))
        .collect();
    assert_eq!(plain, commands);
    assert_eq!(doctor(&repo)["home_claude_hooks"], "configured");

    // A second run changes nothing, and uninstall takes out only what is parley's.
    let before = std::fs::read_to_string(&shared).unwrap();
    ok(&repo, &["init", "--hooks"]);
    assert_eq!(std::fs::read_to_string(&shared).unwrap(), before);
    ok(&repo, &["init", "--uninstall"]);
    assert!(hook_commands(&shared).is_empty());
}

/// Starts the same hook twice at the same moment, like Claude Code does when the user's
/// settings and the repository's both have it.
fn both_at_once(dir: &Path, hook: &str, payload: &Value) -> Vec<String> {
    let mut children: Vec<_> = (0..2)
        .map(|_| {
            let mut child = parley_command()
                .current_dir(dir)
                .args(["hook", hook, "--harness", "claude-code"])
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .unwrap();
            child
                .stdin
                .take()
                .unwrap()
                .write_all(payload.to_string().as_bytes())
                .unwrap();
            child
        })
        .collect();
    children
        .drain(..)
        .map(|c| {
            let out = c.wait_with_output().unwrap();
            assert!(out.status.success());
            String::from_utf8(out.stdout).unwrap()
        })
        .filter(|out| !out.is_empty())
        .collect()
}

#[test]
fn test_with_both_hook_files_everything_is_shown_once() {
    let tmp = TempDir::new().unwrap();
    let repo = init_plain_repo(&tmp);
    ok(&repo, &["init"]);
    let start = |source: &str| json!({ "hook_event_name": "SessionStart", "session_id": "s1", "source": source });
    for source in ["startup", "compact", "resume", "compact"] {
        let shown = both_at_once(&repo, "session-start", &start(source));
        assert_eq!(shown.len(), 1, "{source}: {shown:#?}");
        assert!(shown[0].contains("parley brief"), "{shown:#?}");
    }
    // Started from a script whose input stays open, it still prints and ends.
    let mut child = parley_command()
        .current_dir(&repo)
        .args(["hook", "session-start", "--harness", "claude-code"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let open = child.stdin.take();
    let out = child.wait_with_output().unwrap();
    drop(open);
    assert!(String::from_utf8_lossy(&out.stdout).contains("parley brief"));
    // By hand it prints every time.
    for _ in 0..2 {
        let out = ok(
            &repo,
            &["hook", "session-start", "--harness", "claude-code"],
        );
        assert!(out.contains("parley brief"), "{out}");
    }

    let me = active_session_ids(&status_json(&repo));
    assert_eq!(me.len(), 1, "{me:?}");
    let to = format!("@{}", me[0]);
    for (hook, event) in [("pre-tool", "PreToolUse"), ("stop", "Stop")] {
        for round in 0..3 {
            let text = format!("{hook} message {round}");
            ok(&repo, &["msg", "--agent", "ben", "--to", &to, &text]);
            let payload = json!({ "hook_event_name": event, "session_id": "s1",
                "tool_name": "Bash", "tool_input": { "command": "ls" } });
            let shown = both_at_once(&repo, hook, &payload);
            assert_eq!(shown.len(), 1, "{hook} {round}: {shown:#?}");
            assert!(shown[0].contains(&text), "{hook} {round}: {shown:#?}");
        }
    }
}

#[test]
fn test_edits_to_notebooks_are_checked() {
    let tmp = TempDir::new().unwrap();
    let repo = init_plain_repo(&tmp);
    ok(&repo, &["init"]);
    ok(&repo, &["claim", "analysis.ipynb", "--agent", "ben"]);
    let payload = json!({ "hook_event_name": "PreToolUse", "tool_name": "NotebookEdit",
        "tool_input": { "notebook_path": repo.join("analysis.ipynb") } });
    let args = ["hook", "pre-edit", "--harness", "claude-code"];
    let (code, out, err) = run_hook_with_payload(&repo, &args, &payload);
    assert_eq!(code, 0, "{err}");
    assert!(
        out.contains("PARLEY CONFLICT") && out.contains("ben"),
        "{out}"
    );
}

#[test]
fn test_hooks_work_in_a_folder_without_git() {
    let tmp = TempDir::new().unwrap();
    let dir = tmp.path().join("notes");
    std::fs::create_dir_all(dir.join("sub")).unwrap();
    let start = ["hook", "session-start", "--harness", "claude-code"];
    for hook in [
        "session-start",
        "pre-tool",
        "stop",
        "pre-commit",
        "session-end",
    ] {
        let args = ["hook", hook, "--harness", "claude-code"];
        assert_eq!(ok(&dir, &args), "", "{hook}");
    }
    assert!(!dir.join(".parley").exists(), "hooks leave no trace");

    ok(&dir, &["enable"]);
    assert!(ok(&dir, &start).contains("parley brief"));
    assert_eq!(doctor(&dir)["enabled"], true);
    assert_eq!(ok(&dir.join("sub"), &start), "", "only the folder itself");
    ok(&dir, &["disable"]);
    assert_eq!(ok(&dir, &start), "");
    assert_eq!(doctor(&dir)["enabled_reason"], "disabled_marker");

    let other = tmp.path().join("other");
    std::fs::create_dir_all(&other).unwrap();
    ok(&other, &["init"]);
    assert!(ok(&other, &start).contains("parley brief"));
}

#[cfg(unix)]
mod git_check {
    use super::*;

    const RUNS_CHECK: &str = "parley hook pre-commit";

    /// `git …` with this build of parley in the search path.
    fn git_with(dir: &Path, envs: &[(&str, &str)], args: &[&str]) -> (bool, String) {
        let bin_dir = Path::new(bin()).parent().unwrap();
        let path = std::env::var("PATH").unwrap_or_default();
        let out = parley_command_for(Path::new("git"))
            .current_dir(dir)
            .env("PATH", format!("{}:{path}", bin_dir.display()))
            .envs(envs.iter().copied())
            .args(args)
            .output()
            .unwrap();
        let text = String::from_utf8_lossy(&out.stderr).into_owned()
            + &String::from_utf8_lossy(&out.stdout);
        (out.status.success(), text)
    }

    fn commit(dir: &Path, envs: &[(&str, &str)]) -> (bool, String) {
        git_with(dir, envs, &["commit", "-m", "change"])
    }

    fn strict_repo(tmp: &TempDir) -> std::path::PathBuf {
        let repo = init_plain_repo(tmp);
        ok(&repo, &["init", "--hooks"]);
        repo_config(&repo, "[claims]\nenforcement = \"strict\"\n");
        repo
    }

    fn change(repo: &Path, name: &str) {
        write(&repo.join(name), "changed\n");
        git(repo, &["add", "--", name]);
    }

    #[test]
    fn test_file_names_are_taken_as_they_are() {
        let tmp = TempDir::new().unwrap();
        let repo = strict_repo(&tmp);
        for name in [
            "two words.txt",
            "zażółć.md",
            "app/[id]/page.tsx",
            "status",
            "-n",
        ] {
            let target = format!("./{name}");
            let claim = ["claim", "--agent", "ben", "--", &target];
            ok(&repo, &claim);
            change(&repo, name);
            let (done, text) = commit(&repo, &[]);
            assert!(!done, "{name}: {text}");
            assert!(
                text.contains("ben (active)") && text.contains(name),
                "{text}"
            );
            ok(&repo, &["release", "--agent", "ben", "--all"]);
            let (done, text) = commit(&repo, &[]);
            assert!(done && !text.contains("claimed"), "{name}: {text}");
        }

        // A name with `[` is not a pattern that covers other files.
        ok(&repo, &["claim", "--agent", "ben", "app/i/page.tsx"]);
        write(&repo.join("app/[id]/page.tsx"), "again\n");
        git(&repo, &["add", "."]);
        let (done, text) = commit(&repo, &[]);
        assert!(done, "{text}");

        // A renamed file counts under its old name too.
        ok(&repo, &["claim", "--agent", "ben", "README.md"]);
        git(&repo, &["mv", "README.md", "INTRO.md"]);
        let (done, text) = commit(&repo, &[]);
        assert!(!done && text.contains("README.md"), "{text}");
        let (done, text) = commit(&repo, &[("PARLEY_FORCE", "1")]);
        assert!(done, "{text}");
    }

    #[test]
    fn test_only_the_files_of_the_commit_count() {
        let tmp = TempDir::new().unwrap();
        let repo = strict_repo(&tmp);
        ok(&repo, &["claim", "--agent", "ben", "a.txt"]);
        change(&repo, "a.txt");
        change(&repo, "b.txt");
        let args = ["commit", "-m", "only b", "--", "b.txt"];
        let (done, text) = git_with(&repo, &[], &args);
        assert!(done, "{text}");
        assert!(!commit(&repo, &[]).0);

        // In advisory mode it says so and goes on; where parley is off it is silent.
        repo_config(&repo, "[claims]\nenforcement = \"advisory\"\n");
        let (done, text) = commit(&repo, &[]);
        assert!(done && text.contains("ben (active): a.txt"), "{text}");
        ok(&repo, &["disable"]);
        change(&repo, "a.txt");
        write(&repo.join("a.txt"), "once more\n");
        let (done, text) = git_with(&repo, &[], &["commit", "-am", "off"]);
        assert!(done && !text.contains("ben"), "{text}");
    }

    #[test]
    fn test_commits_from_a_linked_worktree_or_a_subfolder_are_checked() {
        let (_tmp, main, worktree) = setup_repo_with_worktree();
        ok(&main, &["init", "--hooks"]);
        repo_config(&worktree, "[claims]\nenforcement = \"strict\"\n");
        ok(&main, &["claim", "--agent", "ben", "src/auth/jwt.rs"]);
        write(&worktree.join("src/auth/jwt.rs"), "changed\n");
        write(&worktree.join("src/auth/other.rs"), "new\n");
        let sub = worktree.join("src/auth");
        git(&sub, &["add", "."]);
        let (done, text) = commit(&sub, &[]);
        assert!(
            !done && text.contains("ben (active): src/auth/jwt.rs"),
            "{text}"
        );
        git(&sub, &["reset", "-q", "jwt.rs"]);
        let (done, text) = commit(&sub, &[]);
        assert!(done && !text.contains("ben"), "{text}");
    }

    #[test]
    fn test_a_commit_without_a_name_mentions_the_claims_of_the_only_agent() {
        let tmp = TempDir::new().unwrap();
        let repo = strict_repo(&tmp);
        let claim = ["claim", "--agent", "ann", "--harness", "codex", "a.txt"];
        ok(&repo, &claim);
        change(&repo, "a.txt");
        let (done, text) = commit(&repo, &[]);
        assert!(done, "the agent has to be able to commit: {text}");
        assert!(text.contains("`ann`") && text.contains("a.txt"), "{text}");

        write(&repo.join("a.txt"), "more\n");
        git(&repo, &["add", "."]);
        let (done, text) = commit(&repo, &[("PARLEY_AGENT_ID", "ann")]);
        assert!(done && !text.contains("`ann`"), "{text}");
    }

    #[test]
    fn test_own_lines_in_the_hook_stay_and_run() {
        let tmp = TempDir::new().unwrap();
        let repo = init_plain_repo(&tmp);
        let hook = repo.join(".git/hooks/pre-commit");
        ok(&repo, &["init", "--hooks"]);
        let installed = std::fs::read_to_string(&hook).unwrap();
        let with_own =
            installed.replace("#!/bin/sh\n", "#!/bin/sh\nset -e\necho first\n") + "echo last\n";
        std::fs::write(&hook, &with_own).unwrap();
        ok(&repo, &["init", "--hooks"]);
        assert_eq!(std::fs::read_to_string(&hook).unwrap(), with_own);
        change(&repo, "a.txt");
        let (done, text) = commit(&repo, &[]);
        assert!(
            done && text.contains("first") && text.contains("last"),
            "{text}"
        );

        ok(&repo, &["init", "--uninstall"]);
        let left = std::fs::read_to_string(&hook).unwrap();
        assert_eq!(left, "#!/bin/sh\nset -e\necho first\necho last\n");
        ok(&repo, &["init", "--hooks"]);
        assert_eq!(std::fs::read_to_string(&hook).unwrap(), left);
    }

    #[test]
    fn test_hooks_that_parley_did_not_write_stay_as_they_are() {
        let tmp = TempDir::new().unwrap();
        let repo = init_plain_repo(&tmp);
        let hook = repo.join(".git/hooks/pre-commit");
        let old = "#!/usr/bin/env sh\n# parley:managed\nif ! command -v parley >/dev/null 2>&1; then\n  exit 0\nfi\nSTAGED=$(git diff --cached --name-only)\n# shellcheck disable=SC2086\nparley claim --check-only $STAGED\n";
        let edited = old.replace(
            "# parley:managed\n",
            "# parley:managed\ncargo fmt --check\n",
        );
        for text in ["#!/bin/sh\necho mine\n", edited.as_str()] {
            write(&hook, text);
            let out = ok(&repo, &["init", "--hooks"]);
            assert!(out.contains("skipped") && out.contains(RUNS_CHECK), "{out}");
            ok(&repo, &["init", "--uninstall"]);
            assert_eq!(std::fs::read_to_string(&hook).unwrap(), text);
        }
        assert_eq!(doctor(&repo)["git_check"], "outdated");

        // An unchanged one of an earlier version is replaced, and removed again.
        write(&hook, old);
        ok(&repo, &["init", "--hooks"]);
        assert!(std::fs::read_to_string(&hook).unwrap().contains(RUNS_CHECK));
        assert_eq!(doctor(&repo)["git_check"], "installed");
        ok(&repo, &["init", "--uninstall"]);
        assert!(!hook.exists());
    }

    #[test]
    fn test_a_hooks_folder_of_another_tool_is_left_alone() {
        let tmp = TempDir::new().unwrap();
        let repo = init_plain_repo(&tmp);
        ok(&repo, &["init", "--hooks"]);
        git(&repo, &["config", "core.hooksPath", ".husky"]);
        assert_eq!(doctor(&repo)["git_check"], "not used");
        let out = ok(&repo, &["init", "--hooks"]);
        assert!(
            out.contains("core.hooksPath") && out.contains(RUNS_CHECK),
            "{out}"
        );
        assert!(!repo.join(".husky").exists());

        // The line it names works.
        let line = out.lines().find(|l| l.contains("add this line")).unwrap();
        let line = &line[line.find(RUNS_CHECK).unwrap()..];
        let theirs = repo.join(".husky/pre-commit");
        write(&theirs, &format!("#!/bin/sh\n{line}\necho after\n"));
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&theirs, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(doctor(&repo)["git_check"], "installed");
        ok(&repo, &["claim", "--agent", "ben", "a.txt"]);
        change(&repo, "a.txt");
        let (done, text) = commit(&repo, &[]);
        assert!(
            done && text.contains("ben") && text.contains("after"),
            "{text}"
        );
        repo_config(&repo, "[claims]\nenforcement = \"strict\"\n");
        write(&repo.join("a.txt"), "more\n");
        let (done, text) = git_with(&repo, &[], &["commit", "-am", "again"]);
        assert!(!done && !text.contains("after"), "{text}");
    }
}

const STRICT: &str = "[claims]\nenforcement = \"strict\"\n";
const PRE_EDIT: [&str; 4] = ["hook", "pre-edit", "--harness", "claude-code"];

fn edit_payload(path: &Path) -> Value {
    json!({ "hook_event_name": "PreToolUse", "tool_name": "Edit",
        "tool_input": { "file_path": path } })
}

/// The reason for which Claude Code would refuse the edit.
fn refusal(repo: &Path, args: &[&str], path: &Path) -> String {
    let (code, out, err) = run_hook_with_payload(repo, args, &edit_payload(path));
    assert_eq!(code, 0, "{out}{err}");
    let reply = hook_reply(&out);
    let reply = &reply["hookSpecificOutput"];
    assert_eq!(reply["permissionDecision"], "deny", "{out}{err}");
    reply["permissionDecisionReason"]
        .as_str()
        .unwrap()
        .to_string()
}

/// Asserts that the edit goes through, and returns what the hook says on stderr.
fn let_through(repo: &Path, args: &[&str], path: &Path) -> String {
    let (code, out, err) = run_hook_with_payload(repo, args, &edit_payload(path));
    assert_eq!((code, out.as_str()), (0, ""), "{err}");
    err
}

#[test]
fn test_strict_mode_refuses_edits_when_the_repository_config_is_broken() {
    let tmp = TempDir::new().unwrap();
    let repo = init_plain_repo(&tmp);
    ok(&repo, &["init"]);
    let file = repo.join("src/a.rs");
    repo_config(&repo, STRICT);
    assert_eq!(let_through(&repo, &PRE_EDIT, &file), "");

    repo_config(&repo, &format!("{STRICT}[leases\n"));
    let reason = refusal(&repo, &PRE_EDIT, &file);
    for part in ["`src/a.rs`", "strict claims", "config.toml"] {
        assert!(reason.contains(part), "{part}: {reason}");
    }
    let by_hand = ["hook", "pre-edit", "--file", "src/a.rs"];
    let (code, _, err) = run_parley(&repo, &by_hand);
    assert_eq!(code, 3, "{err}");
    assert!(err.contains("strict claims"), "{err}");

    // The file can be repaired, and files elsewhere are none of parley's business.
    let config = repo.join(".parley/config.toml");
    assert!(let_through(&repo, &PRE_EDIT, &config).contains("skipped"));
    assert_eq!(
        let_through(&repo, &PRE_EDIT, &tmp.path().join("notes.md")),
        ""
    );

    // The other hooks never hold up an agent.
    for hook in ["pre-tool", "stop", "session-end"] {
        let args = ["hook", hook, "--harness", "claude-code"];
        let (code, out, _) = run_hook_with_payload(&repo, &args, &json!({}));
        assert_eq!((code, out.as_str()), (0, ""), "{hook}");
    }

    ok(&repo, &["disable"]);
    assert_eq!(let_through(&repo, &PRE_EDIT, &file), "");
}

#[test]
fn test_strict_mode_refuses_edits_on_other_errors_too() {
    let tmp = TempDir::new().unwrap();
    let repo = init_plain_repo(&tmp);
    ok(&repo, &["init"]);
    repo_config(&repo, STRICT);
    let file = repo.join("src/a.rs");

    // An option that this version doesn't have.
    let newer = [&PRE_EDIT[..], &["--from-a-newer-version"]].concat();
    assert!(refusal(&repo, &newer, &file).contains("--from-a-newer-version"));

    // The user's own file. It can name a shared store, also when this clone has no store.
    let user_config = write_user_config("[shared_stores\n");
    assert!(refusal(&repo, &PRE_EDIT, &file).contains("config.toml"));
    let clone = tmp.path().join("clone");
    std::fs::create_dir_all(&clone).unwrap();
    git(&clone, &["init", "-q"]);
    repo_config(&clone, STRICT);
    refusal(&clone, &PRE_EDIT, &clone.join("a.rs"));
    std::fs::remove_file(user_config).unwrap();
    assert_eq!(let_through(&clone, &PRE_EDIT, &clone.join("a.rs")), "");

    // A store that can't be read.
    let db = repo.join(".git/parley/state.db");
    for extra in ["-wal", "-shm"] {
        let _ = std::fs::remove_file(format!("{}{extra}", db.display()));
    }
    std::fs::write(&db, "not a database, and long enough to be noticed").unwrap();
    refusal(&repo, &PRE_EDIT, &file);
    repo_config(&repo, "[claims]\nenforcement = \"advisory\"\n");
    assert!(let_through(&repo, &PRE_EDIT, &file).contains("skipped"));
    let blocking = [&PRE_EDIT[..], &["--block"]].concat();
    assert!(refusal(&repo, &blocking, &file).contains("--block"));
    for args in [["--block", "--newer"], ["--newer", "--block"]] {
        let args = [&PRE_EDIT[..], &args].concat();
        assert!(refusal(&repo, &args, &file).contains("with `--block`"));
    }
    let by_hand = ["hook", "pre-edit", "--block", "--file", "a.rs", "--newer"];
    let (code, _, err) = run_parley(&repo, &by_hand);
    assert_eq!(code, 3, "{err}");
}

#[test]
fn test_errors_stop_no_edits_without_strict_mode() {
    let tmp = TempDir::new().unwrap();
    let repo = init_plain_repo(&tmp);
    let file = repo.join("src/a.rs");
    let newer = [&PRE_EDIT[..], &["--from-a-newer-version"]].concat();
    let skipped = |args: &[&str]| {
        let err = let_through(&repo, args, &file);
        assert!(err.contains("parley hook skipped"), "{err}");
    };

    // Where parley is off, a broken file of the user is not even mentioned.
    let user_config = write_user_config("[shared_stores\n");
    assert_eq!(let_through(&repo, &PRE_EDIT, &file), "");
    skipped(&newer);
    std::fs::remove_file(&user_config).unwrap();

    ok(&repo, &["init"]);
    skipped(&newer);
    for broken in [
        "[claims]\nenforcement = \"advisory\"\n[leases\n",
        "[claims]\nenforcement = \"advisory\" # or \"strict\"\n[leases\n",
        "[leases\n",
    ] {
        repo_config(&repo, broken);
        skipped(&PRE_EDIT);
    }
    repo_config(&repo, "");
    write_user_config("[shared_stores\n");
    skipped(&PRE_EDIT);
}

#[test]
fn test_blocking_without_parley_is_only_set_up_on_request() {
    let tmp = TempDir::new().unwrap();
    let repo = init_plain_repo(&tmp);
    let shared = repo.join(".claude/settings.json");
    let on_failure = || -> Vec<Value> {
        let text = std::fs::read_to_string(&shared).unwrap();
        let settings: Value = serde_json::from_str(&text).unwrap();
        let entries = settings["hooks"].as_object().unwrap().values();
        entries
            .flat_map(|list| list.as_array().unwrap())
            .flat_map(|entry| entry["hooks"].as_array().unwrap())
            .filter(|item| item.get("onFailure").is_some())
            .cloned()
            .collect()
    };
    let block = ["init", "--hooks", "--on-hook-failure", "block"];

    // Not where claims only warn, and then nothing is written.
    let (code, _, err) = run_parley(&repo, &block);
    assert_eq!(code, 2, "{err}");
    assert!(err.contains("strict"), "{err}");
    assert!(!shared.exists() && !repo.join("AGENTS.md").exists());

    repo_config(&repo, STRICT);
    ok(&repo, &["init", "--hooks"]);
    assert!(on_failure().is_empty(), "strict mode alone doesn't ask");
    assert_eq!(doctor(&repo)["edit_hook_on_failure"], "continue");
    assert!(ok(&repo, &["doctor"]).contains("--on-hook-failure block"));

    ok(&repo, &block);
    let found = on_failure();
    assert_eq!(found.len(), 1, "{found:#?}");
    assert_eq!(found[0]["onFailure"], "block");
    assert!(found[0]["command"].as_str().unwrap().contains("pre-edit"));
    assert_eq!(doctor(&repo)["edit_hook_on_failure"], "block");
    assert!(ok(&repo, &["doctor"]).contains("edits are refused"));
    ok(&repo, &["init", "--hooks"]);
    assert_eq!(on_failure().len(), 1, "an update keeps the choice");

    // `setup` writes for every repository, so it never asks for it.
    let home = test_home().to_string_lossy().into_owned();
    let setup = ["setup", "--hooks-only", "--home", &home, "--bin-path", "/p"];
    ok(&repo, &setup);
    let own = std::fs::read_to_string(test_home().join(".claude/settings.json")).unwrap();
    assert!(
        own.contains("pre-edit") && !own.contains("onFailure"),
        "{own}"
    );

    repo_config(&repo, "[claims]\nenforcement = \"advisory\"\n");
    assert!(ok(&repo, &["doctor"]).contains("--on-hook-failure continue"));
    ok(&repo, &["init", "--hooks", "--on-hook-failure", "continue"]);
    assert!(on_failure().is_empty());

    repo_config(&repo, STRICT);
    ok(&repo, &block);
    ok(&repo, &["init", "--uninstall"]);
    let left = std::fs::read_to_string(&shared).unwrap_or_default();
    assert!(
        !left.contains("parley") && !left.contains("onFailure"),
        "{left}"
    );
}
