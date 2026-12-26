mod common;
#[allow(unused_imports)]
use common::*;
use std::path::Path;

fn write(path: &Path, contents: &str) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, contents).unwrap();
}

fn proposal_md(id: &str) -> String {
    format!(
        "---\nid: {id}\nkey: k.one\ntitle: One\nauthor: bob\nthread_id: t1\nround: 1\nmax_rounds: 3\nstatus: open\n\
         created_at: 2026-01-01T00:00:00Z\nupdated_at: 2026-01-01T00:00:00Z\n---\nBody\n"
    )
}

fn handoff_md(id: &str) -> String {
    format!(
        "---\nid: {id}\nfrom: bob\nstatus: pending\ncreated_at: 2099-01-01T00:00:00Z\n---\n### Summary\nDone\n"
    )
}

#[test]
fn test_record_files_load_only_with_plain_ids() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = init_plain_repo(&tmp);
    let outside = tmp.path().join("notes.md");
    std::fs::write(&outside, "keep").unwrap();
    for id in ["../../../notes", "a/b", "..", ".hidden", "a\\\\b"] {
        write(
            &repo.join(".parley/proposals/p.md"),
            &proposal_md(&format!("\"{id}\"")),
        );
        write(
            &repo.join(".parley/handoffs/h.md"),
            &handoff_md(&format!("\"{id}\"")),
        );
        let id = id.replace("\\\\", "\\");
        run_parley(&repo, &["brief", "--agent", "al"]);
        let (vote, _, _) = run_parley(
            &repo,
            &["propose", "vote", &id, "--stance", "agree", "--agent", "al"],
        );
        let (accept, _, _) = run_parley(&repo, &["handoff", "accept", &id, "--agent", "al"]);
        assert_ne!(vote, 0, "proposal id {id:?}");
        assert_ne!(accept, 0, "handoff id {id:?}");
    }
    assert_eq!(std::fs::read_to_string(&outside).unwrap(), "keep");

    write(
        &repo.join(".parley/proposals/p.md"),
        &proposal_md("P-1_a.b"),
    );
    write(&repo.join(".parley/handoffs/h.md"), &handoff_md("H-1"));
    run_parley(&repo, &["brief", "--agent", "al"]);
    let (vote, _, err) = run_parley(
        &repo,
        &[
            "propose", "vote", "P-1_a.b", "--stance", "agree", "--agent", "al",
        ],
    );
    assert_eq!(vote, 0, "{err}");
    assert!(repo.join(".parley/proposals/P-1_a.b.md").is_file());
    let (accept, _, err) = run_parley(&repo, &["handoff", "accept", "H-1", "--agent", "al"]);
    assert_eq!(accept, 0, "{err}");
}

#[cfg(unix)]
#[test]
fn test_record_files_stay_in_the_repo_when_folders_are_links() {
    use std::os::unix::fs::symlink;
    let fact = ["fact", "k.one", "a statement", "--durable", "--agent", "al"];

    // `.parley/decisions` is a link
    let tmp = tempfile::tempdir().unwrap();
    let repo = init_plain_repo(&tmp);
    let outside = tmp.path().join("outside");
    std::fs::create_dir_all(&outside).unwrap();
    std::fs::create_dir_all(repo.join(".parley")).unwrap();
    symlink(&outside, repo.join(".parley/decisions")).unwrap();
    let (code, _, err) = run_parley(&repo, &fact);
    assert_eq!(code, 2, "{err}");
    assert!(err.contains(".parley/decisions"), "{err}");
    assert_eq!(std::fs::read_dir(&outside).unwrap().count(), 0);

    // `.parley` itself is a link
    let tmp = tempfile::tempdir().unwrap();
    let repo = init_plain_repo(&tmp);
    let outside = tmp.path().join("outside");
    std::fs::create_dir_all(&outside).unwrap();
    symlink(&outside, repo.join(".parley")).unwrap();
    let (code, _, err) = run_parley(&repo, &fact);
    assert_eq!(code, 2, "{err}");
    assert_eq!(std::fs::read_dir(&outside).unwrap().count(), 0);

    // the record file is a link, for writing and for reading
    let tmp = tempfile::tempdir().unwrap();
    let repo = init_plain_repo(&tmp);
    let outside = tmp.path().join("notes.md");
    std::fs::write(&outside, proposal_md("P-1")).unwrap();
    std::fs::create_dir_all(repo.join(".parley/decisions")).unwrap();
    std::fs::create_dir_all(repo.join(".parley/proposals")).unwrap();
    symlink(&outside, repo.join(".parley/decisions/k-one.md")).unwrap();
    symlink(&outside, repo.join(".parley/proposals/P-1.md")).unwrap();
    let (code, _, err) = run_parley(&repo, &fact);
    assert_eq!(code, 2, "{err}");
    run_parley(&repo, &["brief", "--agent", "al"]);
    let (vote, _, _) = run_parley(
        &repo,
        &[
            "propose", "vote", "P-1", "--stance", "agree", "--agent", "al",
        ],
    );
    assert_ne!(vote, 0);
    assert_eq!(
        std::fs::read_to_string(&outside).unwrap(),
        proposal_md("P-1")
    );
}

const KEY_SHAPED: &str = "Found AKIAIOSFODNN7EXAMPLE in env";

fn repo_config(repo: &Path, contents: &str) {
    write(&repo.join(".parley/config.toml"), contents);
}

fn record_fact(repo: &Path, key: &str, value: &str) -> (i32, String) {
    let (code, _, err) = run_parley(repo, &["fact", key, value, "--agent", "al"]);
    (code, err)
}

fn fact_values(repo: &Path) -> Vec<String> {
    let args = ["--format", "json", "--agent", "bo", "brief"];
    let (code, out, err) = run_parley(repo, &args);
    assert_eq!(code, 0, "stderr={err}");
    let brief: serde_json::Value = serde_json::from_str(&out).unwrap();
    let facts = brief["facts"].as_array().unwrap();
    facts
        .iter()
        .map(|f| f["statement"].as_str().unwrap().to_string())
        .collect()
}

/// A second clone of the same project, next to the first one.
fn clone_of(repo: &Path, name: &str) -> std::path::PathBuf {
    let parent = repo.parent().unwrap();
    git(parent, &["clone", "-q", repo.to_str().unwrap(), name]);
    parent.join(name)
}

#[test]
fn test_stricter_secret_scan_wins() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = init_plain_repo(&tmp);
    let off = "[security]\nscan_secrets = false\n";
    let warn = "[security]\nsecret_action = \"warn\"\n";
    let reject = "[security]\nsecret_action = \"reject\"\n";

    // (repository file, user file, expected exit code)
    let cases = [
        ("", "", 4),
        (off, "", 4),
        (warn, "", 4),
        ("", off, 0),
        ("", warn, 0),
        (off, off, 0),
        (off, reject, 4),
        (reject, off, 4),
    ];
    for (i, (in_repo, in_user, expected)) in cases.into_iter().enumerate() {
        repo_config(&repo, in_repo);
        write_user_config(in_user);
        let (code, err) = record_fact(&repo, &format!("k{i}"), KEY_SHAPED);
        assert_eq!(code, expected, "repo={in_repo:?} user={in_user:?}: {err}");
    }

    repo_config(&repo, off);
    write_user_config("");
    let (_, err) = record_fact(&repo, "plain", "text");
    assert!(err.contains("~/.parley/config.toml"), "{err}");
}

#[test]
fn test_shared_pools_come_from_the_user_config() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = init_plain_repo(&tmp);
    let claim = ["claim", "resource:gpu", "--agent", "al"];
    let pool = |store: &str| {
        format!("[shared_resources.\"resource:gpu\"]\nstore = {store:?}\ncapacity = 1\n")
    };

    repo_config(&repo, &pool("../elsewhere/pool"));
    let payload = serde_json::json!({ "session_id": "s1", "source": "startup" });
    let (code, out, _) = run_hook_with_payload(&repo, &["hook", "session-start"], &payload);
    assert_eq!(code, 0);
    assert!(out.contains("[shared_resources]"), "{out}");
    let (code, _, err) = run_parley(&repo, &claim);
    assert_eq!(code, 0, "{err}");
    assert!(err.contains("[shared_resources]"), "{err}");
    assert!(!tmp.path().join("elsewhere").exists());
    assert!(status_json(&repo)["shared_resources"].is_null());

    // In the user's file, a relative path starts at the folder of that file.
    let user_file = write_user_config(&pool("pools/gpu"));
    let (code, _, err) = run_parley(&repo, &["claim", "resource:gpu", "--agent", "bo"]);
    assert_eq!(code, 0, "{err}");
    assert!(user_file.with_file_name("pools").join("gpu").exists());
    assert_eq!(
        status_json(&repo)["shared_resources"][0]["resource"],
        "resource:gpu"
    );
}

#[test]
fn test_clones_share_a_store_only_when_the_user_lists_them() {
    let tmp = tempfile::tempdir().unwrap();
    let one = init_plain_repo(&tmp);
    let two = clone_of(&one, "two");
    let asks = "project_id = \"team\"\n\n[storage]\nmode = \"shared\"\n";
    repo_config(&one, asks);
    repo_config(&two, asks);

    write_user_config(&format!("[shared_stores]\n{:?} = \"team\"\n", one));
    assert_eq!(record_fact(&one, "rule", "from one").0, 0);
    let (code, err) = record_fact(&two, "rule", "from two");
    assert_eq!(code, 0);
    assert!(err.contains("[shared_stores]"), "{err}");
    assert_eq!(fact_values(&one), ["from one"]);
    assert_eq!(fact_values(&two), ["from two"]);

    write_user_config(&format!(
        "[shared_stores]\n{one:?} = \"team\"\n{two:?} = \"team\"\n"
    ));
    assert_eq!(fact_values(&two), ["from one"]);

    // A linked worktree belongs to its clone.
    let tree = tmp.path().join("tree");
    git(&two, &["worktree", "add", "-q", tree.to_str().unwrap()]);
    assert_eq!(fact_values(&tree), ["from one"]);
}

#[test]
fn test_turning_parley_off_in_one_clone_leaves_the_shared_store_alone() {
    let tmp = tempfile::tempdir().unwrap();
    let one = init_plain_repo(&tmp);
    let two = clone_of(&one, "two");
    write_user_config(&format!(
        "[shared_stores]\n{one:?} = \"team\"\n{two:?} = \"team\"\n"
    ));
    for repo in [&one, &two] {
        let (code, _, err) = run_parley(repo, &["init"]);
        assert_eq!(code, 0, "{err}");
    }
    assert_eq!(record_fact(&one, "rule", "kept").0, 0);
    let session_start = |repo: &Path| {
        let payload = serde_json::json!({ "session_id": "s1", "source": "startup" });
        run_hook_with_payload(repo, &["hook", "session-start"], &payload).1
    };

    let (code, _, err) = run_parley(&two, &["disable"]);
    assert_eq!(code, 0, "{err}");
    assert_eq!(session_start(&two).trim(), "");
    assert!(session_start(&one).contains("kept"));

    let (code, _, err) = run_parley(&two, &["init", "--uninstall", "--purge"]);
    assert_eq!(code, 0, "{err}");
    assert_eq!(fact_values(&one), ["kept"]);
}

const UNFINISHED_MERGE: &str = "<<<<<<< HEAD\ntoken_budget = 1\n=======\n>>>>>>> other\n";

/// Runs every hook the way Claude Code does and returns what SessionStart printed.
fn assert_hooks_step_aside(repo: &Path) -> String {
    let file = repo.join("README.md");
    let edit = serde_json::json!({
        "session_id": "s1", "hook_event_name": "PreToolUse", "tool_name": "Edit",
        "tool_input": { "file_path": file }
    });
    let plain = serde_json::json!({ "session_id": "s1" });
    let mut first = String::new();
    for (name, payload) in [
        ("session-start", &plain),
        ("pre-edit", &edit),
        ("pre-tool", &edit),
        ("stop", &plain),
        ("notification", &plain),
        ("session-end", &plain),
    ] {
        let args = ["hook", name, "--harness", "claude-code"];
        let (code, out, err) = run_hook_with_payload(repo, &args, payload);
        assert_eq!(code, 0, "{name}: {err}");
        if name == "session-start" {
            first = out;
        } else {
            assert_eq!(out, "", "{name}");
        }
    }
    first
}

#[test]
fn test_hooks_step_aside_when_a_config_cannot_be_read() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = init_plain_repo(&tmp);
    assert_eq!(run_parley(&repo, &["init"]).0, 0);
    let good = std::fs::read_to_string(repo.join(".parley/config.toml")).ok();

    repo_config(&repo, UNFINISHED_MERGE);
    let shown = assert_hooks_step_aside(&repo);
    assert!(shown.contains("parley status"), "{shown}");
    let (code, _, err) = run_parley(&repo, &["status"]);
    assert_eq!(code, 2, "{err}");
    assert!(err.contains("config.toml"), "{err}");

    match good {
        Some(text) => repo_config(&repo, &text),
        None => std::fs::remove_file(repo.join(".parley/config.toml")).unwrap(),
    }
    let user = write_user_config(UNFINISHED_MERGE);
    let shown = assert_hooks_step_aside(&repo);
    assert!(shown.contains("parley status"), "{shown}");
    let (code, _, err) = run_parley(&repo, &["status"]);
    assert_eq!(code, 2, "{err}");
    assert!(err.contains(user.to_str().unwrap()), "{err}");
}

#[test]
fn test_enable_and_disable_work_when_a_config_cannot_be_read() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = init_plain_repo(&tmp);
    assert_eq!(run_parley(&repo, &["init"]).0, 0);
    repo_config(&repo, UNFINISHED_MERGE);
    write_user_config(UNFINISHED_MERGE);
    for command in ["disable", "enable", "disable"] {
        let (code, _, err) = run_parley(&repo, &[command]);
        assert_eq!(code, 0, "{command}: {err}");
    }
    // Turned off means silent, whatever state the files are in.
    assert_eq!(assert_hooks_step_aside(&repo), "");
}

#[test]
fn test_unknown_hook_names_do_not_block() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = init_plain_repo(&tmp);
    let (code, _, err) = run_parley(&repo, &["hook", "from-a-newer-version"]);
    assert_eq!(code, 0, "{err}");
    assert!(err.contains("from-a-newer-version"), "{err}");
    let (code, _, _) = run_parley(&repo, &["--agent", "al", "hook", "stop", "--new-flag"]);
    assert_eq!(code, 0);
    assert_eq!(run_parley(&repo, &["no-such-command"]).0, 2);
    assert_eq!(run_parley(&repo, &["msg", "--no-such-flag", "hook"]).0, 2);
}

#[test]
fn test_docs_can_be_added_at_the_end_of_a_generated_config() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = init_plain_repo(&tmp);
    assert_eq!(run_parley(&repo, &["init", "--durable"]).0, 0);
    let path = repo.join(".parley/config.toml");
    let mut text = std::fs::read_to_string(&path).unwrap();
    text.push_str("\n[[docs]]\npath = \"docs/GUIDE.md\"\nsummary = \"How we work\"\n");
    std::fs::write(&path, text).unwrap();
    let (code, _, err) = run_parley(&repo, &["status"]);
    assert_eq!(code, 0, "{err}");
}

#[cfg(unix)]
fn mode_of(path: &Path) -> u32 {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(path).unwrap().permissions().mode() & 0o777
}

#[cfg(unix)]
fn set_mode(path: &Path, mode: u32) {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
}

#[cfg(unix)]
fn is_link(path: &Path) -> bool {
    std::fs::symlink_metadata(path)
        .unwrap()
        .file_type()
        .is_symlink()
}

#[cfg(unix)]
#[test]
fn test_setup_keeps_permissions_and_links() {
    use std::os::unix::fs::symlink;
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    let dotfiles = tmp.path().join("dotfiles");
    let private = [
        (home.join(".claude.json"), "{}\n", 0o600),
        (home.join(".claude/settings.json"), "{}\n", 0o600),
        (home.join(".codex/config.toml"), "model = \"m\"\n", 0o640),
        (home.join(".cursor/mcp.json"), "{}\n", 0o664),
    ];
    for (path, contents, mode) in &private {
        write(path, contents);
        set_mode(path, *mode);
    }
    // One link to a file that exists, one to a file that doesn't exist yet
    write(&dotfiles.join("claude.md"), "# Mine\n");
    symlink("../../dotfiles/claude.md", home.join(".claude/CLAUDE.md")).unwrap();
    symlink(dotfiles.join("codex.md"), home.join(".codex/AGENTS.md")).unwrap();

    let home_arg = home.to_str().unwrap();
    for extra in [&[][..], &["--uninstall"][..]] {
        let mut args = vec![
            "setup", "--claude", "--codex", "--cursor", "--home", home_arg,
        ];
        args.extend(["--no-install-bin", "--bin-path", "/usr/local/bin/parley"]);
        args.extend(extra);
        let (code, _, err) = run_parley(tmp.path(), &args);
        assert_eq!(code, 0, "{err}");
        for (path, contents, mode) in &private {
            assert_eq!(mode_of(path), *mode, "{}", path.display());
            if extra.is_empty() {
                let now = std::fs::read_to_string(path).unwrap();
                assert_ne!(&now, contents, "{}", path.display());
            }
        }
        assert!(is_link(&home.join(".claude/CLAUDE.md")));
        assert!(is_link(&home.join(".codex/AGENTS.md")));
        let mine = std::fs::read_to_string(dotfiles.join("claude.md")).unwrap();
        assert!(mine.starts_with("# Mine\n"));
        assert_eq!(mine.contains("parley:start"), extra.is_empty());
        let codex = std::fs::read_to_string(dotfiles.join("codex.md")).unwrap();
        assert_eq!(codex.contains("parley:start"), extra.is_empty());
    }
}

#[cfg(unix)]
#[test]
fn test_init_keeps_permissions_and_links_inside_the_repo() {
    use std::os::unix::fs::symlink;
    let tmp = tempfile::tempdir().unwrap();
    let repo = init_plain_repo(&tmp);
    write(&repo.join("docs/agents.md"), "# Agents\n");
    symlink("docs/agents.md", repo.join("AGENTS.md")).unwrap();
    symlink("AGENTS.md", repo.join("CLAUDE.md")).unwrap();
    write(&repo.join(".claude/settings.json"), "{}\n");
    set_mode(&repo.join(".claude/settings.json"), 0o600);

    let (code, _, err) = run_parley(&repo, &["init", "--hooks", "--skill"]);
    assert_eq!(code, 0, "{err}");
    assert!(is_link(&repo.join("AGENTS.md")) && is_link(&repo.join("CLAUDE.md")));
    let text = std::fs::read_to_string(repo.join("docs/agents.md")).unwrap();
    assert!(text.starts_with("# Agents\n"));
    assert_eq!(text.matches("parley:start").count(), 1);
    assert_eq!(mode_of(&repo.join(".claude/settings.json")), 0o600);
}

#[cfg(unix)]
#[test]
fn test_init_writes_only_inside_the_repo() {
    use std::os::unix::fs::symlink;
    let cases = [
        ("AGENTS.md", "file"),
        ("CLAUDE.md", "file"),
        (".mcp.json", "file"),
        (".mcp.json", "missing"),
        (".gitignore", "file"),
        (".claude", "folder"),
        (".agents", "folder"),
        (".parley", "folder"),
        ("AGENTS.md", "git"),
    ];
    for (name, kind) in cases {
        let tmp = tempfile::tempdir().unwrap();
        let repo = init_plain_repo(&tmp);
        let outside = tmp.path().join("outside");
        write(&outside.join("file"), "{}\n");
        std::fs::create_dir_all(outside.join("folder")).unwrap();
        let _ = std::fs::remove_file(repo.join(name));
        let target = match kind {
            "git" => repo.join(".git/config"),
            other => outside.join(other),
        };
        let before = std::fs::read(&target).ok();
        symlink(&target, repo.join(name)).unwrap();

        let args = ["init", "--hooks", "--skill", "--durable"];
        let (code, _, err) = run_parley(&repo, &args);
        assert_eq!(code, 2, "{name} -> {kind}: {err}");
        assert!(err.contains(name), "{name} -> {kind}: {err}");
        assert!(is_link(&repo.join(name)));
        assert_eq!(std::fs::read(&target).ok(), before, "{name} -> {kind}");
        let in_folder = std::fs::read_dir(outside.join("folder")).unwrap().count();
        assert_eq!(in_folder, 0, "{name} -> {kind}");
        // Refused before anything else was written
        assert!(!repo.join(".agents/skills").exists(), "{name} -> {kind}");
    }
}

#[cfg(unix)]
#[test]
fn test_uninstall_leaves_files_outside_the_repo_alone() {
    use std::os::unix::fs::symlink;
    let tmp = tempfile::tempdir().unwrap();
    let repo = init_plain_repo(&tmp);
    let (code, _, err) = run_parley(&repo, &["init", "--skill"]);
    assert_eq!(code, 0, "{err}");

    let outside = tmp.path().join("outside");
    let agents = std::fs::read_to_string(repo.join("AGENTS.md")).unwrap();
    write(&outside.join("agents.md"), &agents);
    std::fs::remove_file(repo.join("AGENTS.md")).unwrap();
    symlink(outside.join("agents.md"), repo.join("AGENTS.md")).unwrap();
    std::fs::rename(repo.join(".agents"), outside.join("dot-agents")).unwrap();
    symlink(outside.join("dot-agents"), repo.join(".agents")).unwrap();

    let (code, out, err) = run_parley(&repo, &["init", "--uninstall"]);
    assert_eq!(code, 0, "{err}");
    assert!(out.contains("skipped"), "{out}");
    let left = std::fs::read_to_string(outside.join("agents.md")).unwrap();
    assert_eq!(left, agents);
    assert!(outside.join("dot-agents/skills/parley/SKILL.md").is_file());
    let mcp = std::fs::read_to_string(repo.join(".mcp.json")).unwrap_or_default();
    assert!(!mcp.contains("parley"), "{mcp}");
}
