//! The git pre-commit check: what it does (`parley hook pre-commit`) is in `hook.rs`, and this
//! puts it into a repository's `pre-commit` hook and takes it out again.

use crate::error::AppError;
use crate::git::GitContext;
use crate::util::atomic_write_through_links;
use std::path::{Path, PathBuf};

const START: &str = "# parley:start";
const END: &str = "# parley:end";
/// Never ends the script except to stop the commit, so lines around it run as usual. Only exit
/// code 3 stops: a parley that is missing, older or broken must not get in the way.
const BLOCK: &str = r#"# parley:start
# Compares the files of the commit with the claims of other agents.
if command -v parley >/dev/null 2>&1; then
  parley hook pre-commit || [ $? -ne 3 ] || exit 3
fi
# parley:end"#;
/// The same check as one line, for a hook that somebody else manages.
pub const CHECK_LINE: &str = "parley hook pre-commit || [ $? -ne 3 ] || exit 3";

const OLD_MARKER: &str = "# parley:managed";
/// Every line of the scripts that earlier versions installed.
const OLD_LINES: [&str; 18] = [
    "#!/usr/bin/env sh",
    OLD_MARKER,
    "# Advisory/strict claim check against staged files.",
    "if ! command -v parley >/dev/null 2>&1; then",
    "exit 0",
    "fi",
    "STAGED=$(git diff --cached --name-only)",
    "if [ -z \"$STAGED\" ]; then",
    "if [ \"${PARLEY_FORCE:-0}\" = \"1\" ]; then",
    "# shellcheck disable=SC2086",
    "parley claim --check-only $STAGED",
    "STATUS=$?",
    "# Only a claim conflict in strict mode (exit code 3) blocks the commit.",
    "if [ \"$STATUS\" -eq 3 ]; then",
    "exit 3",
    "if [ \"$STATUS\" -ne 0 ]; then",
    "echo \"parley: claim check skipped (exit code $STATUS)\" >&2",
    "",
];

enum Found {
    Nothing,
    /// Our block, with the text before and after it.
    Block(String, String),
    /// A script of an earlier version, as it was installed.
    Old,
    /// A script of an earlier version that somebody changed.
    OldEdited,
    /// Somebody else's hook that already runs the check.
    CallsCheck,
    /// Somebody else's hook.
    Foreign,
}

fn look_at(path: &Path) -> Result<Found, AppError> {
    if !path.is_file() {
        return Ok(Found::Nothing);
    }
    let Ok(text) = String::from_utf8(std::fs::read(path)?) else {
        return Ok(Found::Foreign);
    };
    if let (Some(start), Some(end)) = (text.find(START), text.find(END)) {
        if start < end {
            return Ok(Found::Block(
                text[..start].to_string(),
                text[end + END.len()..].to_string(),
            ));
        }
    }
    Ok(if text.contains(OLD_MARKER) {
        if text.lines().all(|l| OLD_LINES.contains(&l.trim())) {
            Found::Old
        } else {
            Found::OldEdited
        }
    } else if text.contains("parley hook pre-commit") {
        Found::CallsCheck
    } else {
        Found::Foreign
    })
}

/// The `pre-commit` file git runs, and whether `core.hooksPath` put it somewhere else than in
/// the repository's own `hooks` folder. That folder is often committed or shared by several
/// repositories, so parley doesn't write there.
fn hook_file(git: &GitContext) -> (PathBuf, bool) {
    let own = git.common_dir.join("hooks");
    let canonical = |p: &Path| std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
    match crate::git::configured_hooks_dir(&git.worktree_root) {
        Some(dir) if canonical(&dir) != canonical(&own) => (dir.join("pre-commit"), true),
        _ => (own.join("pre-commit"), false),
    }
}

pub fn install(git: &GitContext, dry_run: bool, actions: &mut Vec<String>) -> Result<(), AppError> {
    let (path, elsewhere) = hook_file(git);
    let found = look_at(&path)?;
    if matches!(found, Found::CallsCheck) {
        return Ok(());
    }
    if elsewhere {
        if !matches!(found, Found::Block(..)) {
            actions.push(format!(
                "skipped the git check: git runs the hooks in {} (core.hooksPath). To use it, add this line to {}: {CHECK_LINE}",
                path.parent().unwrap_or(&path).display(),
                path.display()
            ));
        }
        return Ok(());
    }
    let text = match found {
        Found::Block(before, after) => format!("{before}{BLOCK}{after}"),
        Found::Foreign => {
            actions.push(format!(
                "skipped the git check: {} belongs to something else. To use it, add this line there: {CHECK_LINE}",
                path.display()
            ));
            return Ok(());
        }
        Found::OldEdited => {
            actions.push(format!(
                "skipped the git check: {} has an older version of it with changes of your own. Replace parley's part with this line: {CHECK_LINE}",
                path.display()
            ));
            return Ok(());
        }
        Found::Nothing | Found::Old | Found::CallsCheck => format!("#!/bin/sh\n{BLOCK}\n"),
    };
    if std::fs::read_to_string(&path).is_ok_and(|now| now == text) && is_executable(&path) {
        return Ok(());
    }
    if !dry_run {
        write_hook(&path, &text)?;
    }
    actions.push(format!("install git pre-commit hook {}", path.display()));
    Ok(())
}

pub fn uninstall(
    git: &GitContext,
    dry_run: bool,
    actions: &mut Vec<String>,
) -> Result<(), AppError> {
    let (active, elsewhere) = hook_file(git);
    if elsewhere && matches!(look_at(&active)?, Found::CallsCheck | Found::Block(..)) {
        actions.push(format!(
            "keep {}: remove the line with `parley hook pre-commit` there yourself",
            active.display()
        ));
    }
    let path = git.common_dir.join("hooks").join("pre-commit");
    match look_at(&path)? {
        Found::Block(before, after) => {
            let rest = format!("{}{}", before, after.trim_start_matches('\n'));
            let is_empty = rest
                .lines()
                .all(|l| l.trim().is_empty() || l.starts_with("#!"));
            if is_empty {
                if !dry_run {
                    std::fs::remove_file(&path)?;
                }
                actions.push(format!("remove managed git hook {}", path.display()));
            } else {
                if !dry_run {
                    write_hook(&path, &rest)?;
                }
                actions.push(format!(
                    "remove the parley check from {} and keep the rest",
                    path.display()
                ));
            }
        }
        Found::Old => {
            if !dry_run {
                std::fs::remove_file(&path)?;
            }
            actions.push(format!("remove managed git hook {}", path.display()));
        }
        Found::OldEdited => actions.push(format!(
            "keep {}: it has changes of your own, so remove parley's part there yourself",
            path.display()
        )),
        Found::CallsCheck if !elsewhere => actions.push(format!(
            "keep {}: remove the line with `parley hook pre-commit` there yourself",
            path.display()
        )),
        Found::Nothing | Found::CallsCheck | Found::Foreign => {}
    }
    Ok(())
}

/// How the check stands in this repository: `installed`, `outdated`, `not installed`, or
/// `not used` when it is installed but git looks for hooks somewhere else.
pub fn status(git: &GitContext) -> &'static str {
    let (path, elsewhere) = hook_file(git);
    match look_at(&path) {
        Ok(Found::Block(..) | Found::CallsCheck) => return "installed",
        Ok(Found::Old | Found::OldEdited) => return "outdated",
        _ => {}
    }
    let own = git.common_dir.join("hooks").join("pre-commit");
    if elsewhere && matches!(look_at(&own), Ok(Found::Block(..) | Found::Old)) {
        "not used"
    } else {
        "not installed"
    }
}

fn write_hook(path: &Path, text: &str) -> Result<(), AppError> {
    atomic_write_through_links(path, text.as_bytes())?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut perms = std::fs::metadata(path)?.permissions();
        perms.set_mode(perms.mode() | 0o755);
        std::fs::set_permissions(path, perms)?;
    }
    Ok(())
}

#[cfg(unix)]
fn is_executable(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(path).is_ok_and(|m| m.permissions().mode() & 0o111 != 0)
}

#[cfg(not(unix))]
fn is_executable(_path: &Path) -> bool {
    true
}
