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

/// Another project, next to the repository, with one saved fact.
fn other_project(tmp: &tempfile::TempDir) -> std::path::PathBuf {
    let other = tmp.path().join("other");
    git(tmp.path(), &["init", "-q", "-b", "main", "other"]);
    let (code, err) = record_fact(&other, "color", "other-project-fact");
    assert_eq!(code, 0, "{err}");
    other
}

/// The registry of the scratch home, as saved on disk.
fn registry() -> serde_json::Value {
    let raw = std::fs::read_to_string(test_home().join(".parley/registry.json")).unwrap();
    serde_json::from_str(&raw).unwrap()
}

fn registered_roots() -> Vec<String> {
    let projects = registry()["projects"].as_object().unwrap().clone();
    let mut roots: Vec<String> = projects
        .values()
        .map(|p| {
            let root = Path::new(p["repo_root"].as_str().unwrap());
            root.file_name().unwrap().to_string_lossy().into_owned()
        })
        .collect();
    roots.sort();
    roots
}

#[cfg(unix)]
#[test]
fn test_the_live_store_folder_is_never_a_link() {
    use std::os::unix::fs::symlink;
    let tmp = tempfile::tempdir().unwrap();
    let other = other_project(&tmp);
    let other_store = other.join(".git/parley");

    // In a folder without git the live store is `.parley/local`.
    let whole_folder = tmp.path().join("whole-folder");
    std::fs::create_dir_all(whole_folder.join(".parley")).unwrap();
    symlink(&other_store, whole_folder.join(".parley/local")).unwrap();
    let database = tmp.path().join("database");
    std::fs::create_dir_all(database.join(".parley/local")).unwrap();
    symlink(
        other_store.join("state.db"),
        database.join(".parley/local/state.db"),
    )
    .unwrap();
    for dir in [&whole_folder, &database] {
        repo_config(dir, "");
        let (code, err) = record_fact(dir, "color", "changed");
        assert_eq!(code, 2, "{err}");
        assert!(err.contains(".parley/local"), "{err}");
        let (_, out, err) = run_parley(dir, &["log"]);
        assert!(!format!("{out}{err}").contains("other-project-fact"));
        assert_hooks_step_aside(dir);
    }
    assert_eq!(fact_values(&other), ["other-project-fact"]);

    // In a git repository that folder is not a store at all.
    let repo = init_plain_repo(&tmp);
    repo_config(&repo, "");
    symlink(&other_store, repo.join(".parley/local")).unwrap();
    let (_, out, err) = run_parley(&repo, &["log"]);
    assert!(!format!("{out}{err}").contains("other-project-fact"));
    let (code, out, err) = run_parley(&repo, &["discover", "--format", "json"]);
    assert_eq!(code, 0, "{err}");
    let found: serde_json::Value = serde_json::from_str(&out).unwrap();
    for project in found.as_array().unwrap() {
        let store = project["store_dir"].as_str().unwrap();
        assert!(!store.contains("repo/.parley/local"), "{out}");
    }
}

#[cfg(unix)]
#[test]
fn test_the_repo_config_is_ignored_when_it_is_a_link() {
    use std::os::unix::fs::symlink;
    let tmp = tempfile::tempdir().unwrap();
    let repo = init_plain_repo(&tmp);
    let outside = tmp.path().join("outside");
    write(&outside.join("config.toml"), "line-from-another-file\n");

    std::fs::create_dir_all(repo.join(".parley")).unwrap();
    symlink(
        outside.join("config.toml"),
        repo.join(".parley/config.toml"),
    )
    .unwrap();
    let (code, err) = record_fact(&repo, "a", "one");
    assert_eq!(code, 0, "{err}");
    assert!(err.contains(".parley/config.toml"), "{err}");
    assert!(!err.contains("line-from-another-file"), "{err}");

    std::fs::remove_dir_all(repo.join(".parley")).unwrap();
    symlink(&outside, repo.join(".parley")).unwrap();
    let (code, err) = record_fact(&repo, "b", "two");
    assert_eq!(code, 0, "{err}");
    assert!(!err.contains("line-from-another-file"), "{err}");

    // The user's own file may be a link, for example into a dotfiles folder.
    let clean = clone_of(&repo, "clean");
    write(
        &outside.join("own.toml"),
        "[security]\nscan_secrets = false\n",
    );
    std::fs::create_dir_all(test_home().join(".parley")).unwrap();
    symlink(
        outside.join("own.toml"),
        test_home().join(".parley/config.toml"),
    )
    .unwrap();
    let (code, err) = record_fact(&clean, "c", KEY_SHAPED);
    assert_eq!(code, 0, "{err}");
}

#[cfg(unix)]
#[test]
fn test_the_pre_commit_check_blocks_only_on_a_claim_conflict() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = init_plain_repo(&tmp);
    let (code, _, err) = run_parley(&repo, &["init", "--hooks"]);
    assert_eq!(code, 0, "{err}");
    let bin_dir = Path::new(bin()).parent().unwrap();
    let path = format!(
        "{}:{}",
        bin_dir.display(),
        std::env::var("PATH").unwrap_or_default()
    );
    let hook = repo.join(".git/hooks/pre-commit");
    write(&repo.join("README.md"), "# Changed\n");
    git(&repo, &["add", "README.md"]);
    let run_hook = || {
        let mut cmd = parley_command_for(&hook);
        let out = cmd.current_dir(&repo).env("PATH", &path).output().unwrap();
        let err = String::from_utf8_lossy(&out.stderr).into_owned();
        (out.status.code().unwrap(), err)
    };

    repo_config(&repo, "<<<<<<< HEAD\n");
    let (code, err) = run_hook();
    assert_eq!(code, 0, "{err}");
    assert!(err.contains("claim check skipped"), "{err}");

    repo_config(&repo, "[claims]\nenforcement = \"strict\"\n");
    let (code, err) = run_hook();
    assert_eq!(code, 0, "{err}");
    assert!(!err.contains("skipped"), "{err}");
    let claim = ["claim", "README.md", "--agent", "someone-else"];
    let (code, _, err) = run_parley(&repo, &claim);
    assert_eq!(code, 0, "{err}");
    let (code, err) = run_hook();
    assert_ne!(code, 0, "a strict claim conflict still blocks: {err}");
}

#[test]
fn test_projects_with_the_same_id_are_registered_side_by_side() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = init_plain_repo(&tmp);
    let second = tmp.path().join("second");
    git(tmp.path(), &["init", "-q", "-b", "main", "second"]);
    for dir in [&repo, &second] {
        repo_config(dir, "project_id = \"same\"\n");
        let (code, _, err) = run_parley(dir, &["enable"]);
        assert_eq!(code, 0, "{err}");
        let (code, _, err) = run_parley(dir, &["brief", "--agent", "al"]);
        assert_eq!(code, 0, "{err}");
    }
    assert_eq!(registered_roots(), ["repo", "second"]);
    // Entries stay addressable by project id for older versions reading the same file.
    assert!(registry()["projects"]["same"].is_object());

    let (code, out, err) = run_parley(tmp.path(), &["discover", "--format", "json"]);
    assert_eq!(code, 0, "{err}");
    let found: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert_eq!(found.as_array().unwrap().len(), 2, "{out}");

    // Switching one off removes only that one, also when its config can't be read.
    repo_config(&second, "<<<<<<< HEAD\n");
    let (code, _, err) = run_parley(&second, &["disable"]);
    assert_eq!(code, 0, "{err}");
    assert_eq!(registered_roots(), ["repo"]);
}

#[test]
fn test_purging_the_home_folder_keeps_the_users_own_settings() {
    let home = test_home();
    git(&home, &["init", "-q", "-b", "main"]);
    let own = write_user_config("[security]\nsecret_action = \"warn\"\n");
    let contents = std::fs::read_to_string(&own).unwrap();
    let (code, _, err) = run_parley(&home, &["init", "--durable"]);
    assert_eq!(code, 0, "{err}");
    let (code, _, err) = run_parley(&home, &["brief", "--agent", "al"]);
    assert_eq!(code, 0, "{err}");
    assert!(!err.contains("warning"), "{err}");

    let (code, out, err) = run_parley(&home, &["init", "--uninstall", "--purge"]);
    assert_eq!(code, 0, "{err}");
    assert!(out.contains("keep"), "{out}");
    assert_eq!(std::fs::read_to_string(&own).unwrap(), contents);
    assert!(home.join(".parley/registry.json").is_file());
    assert!(!home.join(".git/parley/state.db").exists());
}

#[test]
fn test_the_users_settings_alone_do_not_enable_the_home_folder() {
    let home = test_home();
    git(&home, &["init", "-q", "-b", "main"]);
    write_user_config("[security]\nsecret_action = \"warn\"\n");
    assert_eq!(assert_hooks_step_aside(&home), "");
    assert!(!home.join(".git/parley/state.db").exists());
}

#[test]
fn test_ignored_settings_are_shown_in_the_mcp_brief() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = init_plain_repo(&tmp);
    repo_config(&repo, "[security]\nscan_secrets = false\n");
    let (code, _, err) = run_parley(&repo, &["enable"]);
    assert_eq!(code, 0, "{err}");

    let call = mcp_call(1, "parley_brief", serde_json::json!({}));
    let replies = mcp_session(&repo, &["mcp"], &[call]);
    let text = mcp_text(&replies[0]);
    assert!(text.contains("looser secret scan"), "{text}");

    let payload = serde_json::json!({ "session_id": "s1" });
    let args = ["hook", "session-start", "--harness", "claude-code"];
    let (code, out, err) = run_hook_with_payload(&repo, &args, &payload);
    assert_eq!(code, 0, "{err}");
    assert_eq!(out.matches("looser secret scan").count(), 1, "{out}");
}

#[test]
fn test_ignored_settings_are_shown_when_the_brief_is_full() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = init_plain_repo(&tmp);
    repo_config(
        &repo,
        "[security]\nscan_secrets = false\n\n[brief]\ndefault_max_tokens = 1\n",
    );
    let (code, _, err) = run_parley(&repo, &["enable"]);
    assert_eq!(code, 0, "{err}");

    let payload = serde_json::json!({ "session_id": "s1" });
    let args = ["hook", "session-start", "--harness", "claude-code"];
    let (code, out, err) = run_hook_with_payload(&repo, &args, &payload);
    assert_eq!(code, 0, "{err}");
    assert!(out.contains("looser secret scan"), "{out}");
}

#[cfg(unix)]
#[test]
fn test_hooks_step_aside_when_their_folder_is_gone() {
    let tmp = tempfile::tempdir().unwrap();
    let gone = tmp.path().join("gone");
    let run = |args: &str| {
        std::fs::create_dir_all(&gone).unwrap();
        let mut cmd = parley_command_for(Path::new("/bin/sh"));
        let script = format!("rmdir \"$PWD\" && exec \"$0\" {args} </dev/null");
        cmd.current_dir(&gone).args(["-c", &script, bin()]);
        let out = cmd.output().unwrap();
        let err = String::from_utf8_lossy(&out.stderr).into_owned();
        (out.status.code().unwrap(), err)
    };
    let (code, err) = run("hook pre-edit --harness claude-code");
    assert_eq!(code, 0, "{err}");
    assert!(err.contains("current directory"), "{err}");
    let (code, err) = run("status");
    assert_eq!(code, 1, "{err}");
}

#[test]
fn test_a_relative_home_is_not_used() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = init_plain_repo(&tmp);
    repo_config(&repo, "[security]\nscan_secrets = false\n");
    for envs in [
        [("HOME", "."), ("PARLEY_HOME", "")],
        [("HOME", ""), ("PARLEY_HOME", ".")],
    ] {
        let args = ["fact", "k", KEY_SHAPED, "--agent", "al"];
        let (code, _, err) = run_parley_env(&repo, &args, &envs);
        assert_eq!(code, 4, "{envs:?}: {err}");
        assert!(!repo.join(".parley/registry.json").exists());
    }
}

/// Makes `dir` read-only until dropped. `None` when that doesn't stop this user (root).
#[cfg(unix)]
struct ReadOnly(std::path::PathBuf);

#[cfg(unix)]
impl ReadOnly {
    fn new(dir: &Path) -> Option<Self> {
        let guard = Self(dir.to_path_buf());
        guard.set_mode(0o555);
        let probe = dir.join("probe");
        if std::fs::write(&probe, "").is_ok() {
            std::fs::remove_file(probe).unwrap();
            return None;
        }
        Some(guard)
    }

    fn set_mode(&self, mode: u32) {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&self.0, std::fs::Permissions::from_mode(mode)).unwrap();
    }
}

#[cfg(unix)]
impl Drop for ReadOnly {
    fn drop(&mut self) {
        self.set_mode(0o755);
    }
}

/// An opted-in repo whose store folder can't be created, because a file has its name.
fn repo_without_a_usable_store(tmp: &tempfile::TempDir) -> std::path::PathBuf {
    let repo = init_plain_repo(tmp);
    repo_config(&repo, "");
    std::fs::write(repo.join(".git/parley"), "in the way").unwrap();
    std::fs::canonicalize(repo).unwrap()
}

fn assert_store_error(err: &str, store: &Path) {
    assert!(err.contains(store.to_str().unwrap()), "{err}");
    assert!(err.contains("can't write"), "{err}");
    assert!(err.contains("did not start a separate store"), "{err}");
}

#[test]
fn test_an_unusable_store_is_reported_and_never_replaced() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = repo_without_a_usable_store(&tmp);
    let store = repo.join(".git/parley");
    for args in [
        &["claim", "README.md", "--strict", "--agent", "ben"][..],
        &["brief", "--agent", "ben"],
        &["status"],
        &["enable"],
        &["disable"],
        &["init"],
        &["init", "--uninstall"],
    ] {
        let (code, _, err) = run_parley(&repo, args);
        assert_eq!(code, 1, "{args:?}: {err}");
        assert_store_error(&err, &store);
    }
    assert!(!repo.join(".parley/local").exists());
    assert!(!repo.join("AGENTS.md").exists());
    let shown = assert_hooks_step_aside(&repo);
    assert!(shown.contains("parley status"), "{shown}");
    assert!(!repo.join(".parley/local").exists());
}

#[cfg(unix)]
#[test]
fn test_claims_are_not_granted_while_the_store_is_read_only() {
    let (_tmp, repo, tree) = setup_repo_with_worktree();
    let repo = std::fs::canonicalize(repo).unwrap();
    let store = repo.join(".git/parley");
    let held = [
        "claim",
        "README.md",
        "resource:gpu",
        "--strict",
        "--agent",
        "ada",
    ];
    assert_eq!(run_parley(&repo, &held).0, 0);
    assert_eq!(run_parley(&repo, &["enable"]).0, 0);
    let Some(read_only) = ReadOnly::new(&store) else {
        return;
    };
    for dir in [&repo, &tree] {
        let args = ["claim", "README.md", "--strict", "--agent", "ben"];
        let (code, _, err) = run_parley(dir, &args);
        assert_eq!(code, 1, "{err}");
        assert_store_error(&err, &store);
        let lock = ["--agent", "ben", "with-lock", "resource:gpu", "--"];
        let (code, _, err) = run_parley(dir, &[&lock[..], &["touch", "ran.txt"]].concat());
        assert_eq!(code, 1, "{err}");
        assert_store_error(&err, &store);
        assert!(!dir.join("ran.txt").exists());
        let (code, _, err) = run_parley(dir, &["log"]);
        assert_eq!(code, 1, "{err}");
        assert_store_error(&err, &store);
        let shown = assert_hooks_step_aside(dir);
        assert!(shown.contains("parley status"), "{shown}");
        assert!(!dir.join(".parley").exists());
    }

    drop(read_only);
    let args = ["claim", "README.md", "--strict", "--agent", "ben"];
    assert_eq!(run_parley(&repo, &args).0, 3);
}

#[test]
fn test_an_unusable_shared_store_is_reported_and_never_replaced() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = init_plain_repo(&tmp);
    write_user_config(&format!("[shared_stores]\n{repo:?} = \"team\"\n"));
    let projects = test_home().join(".local/share/parley/projects");
    std::fs::create_dir_all(&projects).unwrap();
    let store = projects.join("team");
    std::fs::write(&store, "in the way").unwrap();

    let args = ["claim", "README.md", "--strict", "--agent", "ben"];
    let (code, _, err) = run_parley(&repo, &args);
    assert_eq!(code, 1, "{err}");
    assert_store_error(&err, &store);
    assert!(!repo.join(".git/parley/state.db").exists());

    // Turning parley off only needs the clone's own folder.
    for args in [&["disable"][..], &["init", "--uninstall"]] {
        let (code, _, err) = run_parley(&repo, args);
        assert_eq!(code, 0, "{args:?}: {err}");
    }
}

#[test]
fn test_doctor_shows_an_unusable_store() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = repo_without_a_usable_store(&tmp);
    let store = repo.join(".git/parley");
    let (code, out, _) = run_parley(&repo, &["doctor"]);
    assert_eq!(code, 1, "{out}");
    assert!(out.contains("Store OK: `false`"), "{out}");
    assert_store_error(&out, &store);

    let (code, out, _) = run_parley(&repo, &["--format", "json", "doctor"]);
    assert_eq!(code, 1, "{out}");
    let report: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert_eq!(report["ok"], false);
    assert_eq!(report["store_dir"], store.to_str().unwrap());
    assert_store_error(report["store_error"].as_str().unwrap(), &store);
    assert!(!repo.join(".parley/local").exists());
}

#[test]
fn test_the_mcp_server_reports_an_unusable_store() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = repo_without_a_usable_store(&tmp);
    let store = repo.join(".git/parley");
    let hello = mcp_initialize(&repo, "codex");
    assert_store_error(hello["instructions"].as_str().unwrap_or_default(), &store);

    let args = serde_json::json!({ "action": "acquire", "globs": ["README.md"] });
    let replies = mcp_session(&repo, &["mcp"], &[mcp_call(1, "parley_claim", args)]);
    let text = replies[0].to_string();
    assert_store_error(&text, &store);
    assert!(!repo.join(".parley/local").exists());
}

#[test]
fn test_a_store_picked_on_purpose_works_when_the_default_one_does_not() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = repo_without_a_usable_store(&tmp);
    let picked = repo.join(".parley/local");
    let dir = picked.to_str().unwrap();
    let env = [("PARLEY_DIR", dir)];
    let claim = |agent| ["claim", "README.md", "--strict", "--agent", agent];
    let (code, _, err) = run_parley_env(&repo, &claim("ada"), &env);
    assert_eq!(code, 0, "{err}");
    let with_flag = [&["--store", dir][..], &claim("ben")].concat();
    let (code, _, err) = run_parley(&repo, &with_flag);
    assert_eq!(code, 3, "{err}");
    let (code, out, _) = run_parley_env(&repo, &["doctor"], &env);
    assert_eq!(code, 0, "{out}");
    assert!(out.contains("Store OK: `true`"), "{out}");
    assert!(!out.contains("WARNING: another store"), "{out}");

    // One that can't be written to is reported like any other.
    let blocked = tmp.path().join("blocked");
    std::fs::write(&blocked, "in the way").unwrap();
    let env = [("PARLEY_DIR", blocked.to_str().unwrap())];
    let (code, _, err) = run_parley_env(&repo, &claim("cleo"), &env);
    assert_eq!(code, 1, "{err}");
    assert_store_error(&err, &blocked);
}

#[test]
fn test_a_store_left_in_the_project_folder_is_pointed_out_and_not_read() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = init_plain_repo(&tmp);
    repo_config(&repo, "");
    let left = repo.join(".parley/local");
    let args = ["fact", "k", "left-behind", "--agent", "ben"];
    let with_flag = [&["--store", left.to_str().unwrap()][..], &args].concat();
    assert_eq!(run_parley(&repo, &with_flag).0, 0);
    std::fs::write(left.join("disabled"), "").unwrap();

    let (code, out, err) = run_parley(&repo, &["log"]);
    assert_eq!(code, 0, "{err}");
    assert!(!out.contains("fact"), "{out}");
    let (_, out, _) = run_parley(&repo, &["discover", "--format", "json"]);
    assert!(!out.contains(".parley/local"), "{out}");
    assert!(out.contains("repo/.git/parley"), "{out}");
    let (code, out, err) = run_parley(&repo, &["doctor"]);
    assert_eq!(code, 0, "{err}");
    assert!(out.contains("WARNING: another store"), "{out}");
    assert!(out.contains(".parley/local"), "{out}");
    assert!(left.join("state.db").is_file());
}

#[test]
fn test_a_folder_without_git_keeps_its_store_inside() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("plain");
    std::fs::create_dir_all(&dir).unwrap();
    let (code, _, err) = run_parley(&dir, &["claim", "a.txt", "--strict", "--agent", "ada"]);
    assert_eq!(code, 0, "{err}");
    let (code, _, _) = run_parley(&dir, &["claim", "a.txt", "--strict", "--agent", "ben"]);
    assert_eq!(code, 3);
    assert!(dir.join(".parley/local/state.db").is_file());
    let (code, out, _) = run_parley(&dir, &["doctor"]);
    assert_eq!(code, 0, "{out}");
    assert!(!out.contains("another store"), "{out}");
}
