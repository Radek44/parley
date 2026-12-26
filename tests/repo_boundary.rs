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
