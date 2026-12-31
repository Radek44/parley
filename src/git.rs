use std::path::{Path, PathBuf};
use std::process::Command;

#[derive(Debug, Clone)]
pub struct GitContext {
    pub repo_root: PathBuf,
    pub common_dir: PathBuf,
    pub worktree_root: PathBuf,
    pub branch: Option<String>,
    pub head_commit: Option<String>,
    pub origin_url: Option<String>,
    pub root_commit: Option<String>,
}

#[derive(Debug, Clone)]
pub struct WorktreeInfo {
    pub path: PathBuf,
    pub head: Option<String>,
    pub branch: Option<String>,
    pub bare: bool,
}

fn run_git(dir: &Path, args: &[&str]) -> Option<String> {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let s = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if s.is_empty() {
        None
    } else {
        Some(s)
    }
}

/// The folder `core.hooksPath` names, if it is set.
pub fn configured_hooks_dir(worktree_root: &Path) -> Option<PathBuf> {
    let set = run_git(
        worktree_root,
        &["config", "--type=path", "--get", "core.hooksPath"],
    )?;
    Some(worktree_root.join(set))
}

/// The files the next commit adds, changes or deletes, relative to the root of the repository.
/// A renamed file counts under both names.
pub fn staged_files(worktree_root: &Path) -> std::io::Result<Vec<String>> {
    let out = Command::new("git")
        .arg("-C")
        .arg(worktree_root)
        .args(["-c", "diff.relative=false", "diff", "--cached"])
        .args(["--name-only", "--no-renames", "--no-ext-diff", "-z"])
        .output()?;
    if !out.status.success() {
        return Err(std::io::Error::other(format!(
            "git diff --cached failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        )));
    }
    Ok(out
        .stdout
        .split(|b| *b == 0)
        .filter(|name| !name.is_empty())
        .map(|name| String::from_utf8_lossy(name).into_owned())
        .collect())
}

/// Normalizes SSH, SCP-style, or HTTPS git remote URLs into lowercase `host/org/repo`
/// so sibling clones using different protocols share the exact same canonical identity.
pub fn normalize_origin_url(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }

    let host_and_path = if let Some(rest) = trimmed
        .strip_prefix("https://")
        .or_else(|| trimmed.strip_prefix("http://"))
        .or_else(|| trimmed.strip_prefix("ssh://"))
        .or_else(|| trimmed.strip_prefix("git://"))
    {
        // Strip optional `user:pass@` or `user@`
        let after_at = match rest.split_once('/') {
            Some((authority, path)) => {
                let host = authority.rsplit('@').next().unwrap_or(authority);
                format!("{host}/{path}")
            }
            None => return None,
        };
        after_at
    } else if let Some((left, path)) = trimmed.split_once(':') {
        // SCP-style: `git@github.com:org/repo.git`
        if !left.contains('/') {
            let host = left.rsplit('@').next().unwrap_or(left);
            format!("{host}/{path}")
        } else {
            trimmed.to_string()
        }
    } else {
        trimmed.to_string()
    };

    let cleaned = host_and_path
        .trim_end_matches('/')
        .trim_end_matches(".git")
        .trim_end_matches('/')
        .to_ascii_lowercase();

    if cleaned.is_empty() {
        None
    } else {
        Some(cleaned)
    }
}

/// Reads `remote.origin.url` directly from `<common_dir>/config` without spawning `git`.
/// Returns `(url, needs_git_fallback)` where `needs_git_fallback` is true if `[include]` /
/// `[includeIf]` directives are present.
fn read_origin_url_from_git_config(common_dir: &Path) -> (Option<String>, bool) {
    let config_path = common_dir.join("config");
    let Ok(raw) = std::fs::read_to_string(&config_path) else {
        return (None, false);
    };
    let mut in_origin = false;
    let mut has_include = false;
    let mut found_url: Option<String> = None;

    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') || trimmed.starts_with(';') {
            continue;
        }
        if trimmed.starts_with('[') && trimmed.ends_with(']') {
            let lower = trimmed.to_ascii_lowercase();
            if lower.starts_with("[include]") || lower.starts_with("[includeif ") {
                has_include = true;
                in_origin = false;
            } else {
                in_origin = lower == "[remote \"origin\"]";
            }
            continue;
        }
        if in_origin {
            if let Some((k, v)) = trimmed.split_once('=') {
                if k.trim().eq_ignore_ascii_case("url") {
                    let val = v.trim();
                    if !val.is_empty() {
                        found_url = normalize_origin_url(val);
                    }
                }
            }
        }
    }

    if has_include && found_url.is_none() {
        (None, true)
    } else {
        (found_url, false)
    }
}

/// Detects Git repository and worktree context from `cwd`.
pub fn detect_git_context(cwd: &Path) -> Option<GitContext> {
    let (top, common_raw, branch, head_commit) = if let Some(combined) = run_git(
        cwd,
        &[
            "rev-parse",
            "--show-toplevel",
            "--git-common-dir",
            "--abbrev-ref",
            "HEAD",
            "--short",
            "HEAD",
        ],
    ) {
        let mut lines = combined.lines().map(str::trim);
        let top = lines.next()?.to_string();
        let common_raw = lines.next()?.to_string();
        let abbrev = lines.next().filter(|s| !s.is_empty());
        let short_head = lines.next().filter(|s| !s.is_empty()).map(str::to_string);
        let branch = match abbrev {
            Some("HEAD") | None => short_head.clone(),
            Some(name) => Some(name.to_string()),
        };
        (top, common_raw, branch, short_head)
    } else {
        // Fallback for unborn HEAD (fresh `git init` with no commits) or non-git directories.
        let combined = run_git(cwd, &["rev-parse", "--show-toplevel", "--git-common-dir"])?;
        let mut lines = combined.lines().map(str::trim);
        let top = lines.next()?.to_string();
        let common_raw = lines.next()?.to_string();
        (top, common_raw, None, None)
    };

    let worktree_root = PathBuf::from(&top);
    let worktree_root = std::fs::canonicalize(&worktree_root).unwrap_or(worktree_root);

    let common_candidate = PathBuf::from(&common_raw);
    let common_abs = if common_candidate.is_absolute() {
        common_candidate
    } else {
        cwd.join(common_candidate)
    };
    let common_dir = std::fs::canonicalize(&common_abs).unwrap_or(common_abs);

    let (parsed_origin, needs_git_fallback) = read_origin_url_from_git_config(&common_dir);
    let origin_url = if needs_git_fallback {
        run_git(&worktree_root, &["config", "--get", "remote.origin.url"])
            .and_then(|u| normalize_origin_url(&u))
    } else {
        parsed_origin
    };
    let root_commit = if origin_url.is_none() && head_commit.is_some() {
        run_git(&worktree_root, &["rev-list", "--max-parents=0", "HEAD"])
            .and_then(|s| s.lines().next().map(|l| l.trim().to_string()))
            .filter(|s| !s.is_empty())
    } else {
        None
    };

    Some(GitContext {
        repo_root: worktree_root.clone(),
        common_dir,
        worktree_root,
        branch,
        head_commit,
        origin_url,
        root_commit,
    })
}

/// Lists all registered git worktrees via `git worktree list --porcelain`.
pub fn list_worktrees(repo_root: &Path) -> Vec<WorktreeInfo> {
    let Some(raw) = run_git(repo_root, &["worktree", "list", "--porcelain"]) else {
        return Vec::new();
    };
    let mut result = Vec::new();
    let mut current: Option<WorktreeInfo> = None;

    for line in raw.lines() {
        if line.is_empty() {
            if let Some(wt) = current.take() {
                result.push(wt);
            }
            continue;
        }
        if let Some(path_str) = line.strip_prefix("worktree ") {
            if let Some(wt) = current.take() {
                result.push(wt);
            }
            let p = PathBuf::from(path_str.trim());
            let path = std::fs::canonicalize(&p).unwrap_or(p);
            current = Some(WorktreeInfo {
                path,
                head: None,
                branch: None,
                bare: false,
            });
        } else if let Some(wt) = current.as_mut() {
            if let Some(head) = line.strip_prefix("HEAD ") {
                wt.head = Some(head.trim().to_string());
            } else if let Some(branch) = line.strip_prefix("branch ") {
                let short = branch
                    .trim()
                    .strip_prefix("refs/heads/")
                    .unwrap_or(branch.trim())
                    .to_string();
                wt.branch = Some(short);
            } else if line.trim() == "bare" {
                wt.bare = true;
            }
        }
    }
    if let Some(wt) = current.take() {
        result.push(wt);
    }
    result
}

/// Returns dirty repo-relative POSIX paths (excluding gitignored files) in `wt_path`.
pub fn worktree_dirty_paths(wt_path: &Path) -> Vec<String> {
    let out = match Command::new("git")
        .arg("-C")
        .arg(wt_path)
        .args(["status", "--porcelain=v1", "-unormal"])
        .output()
    {
        Ok(o) if o.status.success() => o,
        _ => return Vec::new(),
    };

    let raw = String::from_utf8_lossy(&out.stdout);
    let mut paths = Vec::new();
    for line in raw.lines() {
        if line.len() < 4 {
            continue;
        }
        let rest = line[3..].trim();
        let target = if let Some((_, rhs)) = rest.split_once(" -> ") {
            rhs.trim()
        } else {
            rest
        };
        let cleaned = unquote_git_path(target).replace('\\', "/");
        if !cleaned.is_empty() {
            paths.push(cleaned);
        }
    }
    paths.sort();
    paths.dedup();
    paths
}

fn unquote_git_path(s: &str) -> String {
    if s.starts_with('"') && s.ends_with('"') && s.len() >= 2 {
        s[1..s.len() - 1]
            .replace("\\\"", "\"")
            .replace("\\\\", "\\")
    } else {
        s.to_string()
    }
}

/// Lists files changed between `commit` and `HEAD`.
pub fn changed_files_since_commit(repo_root: &Path, commit: &str) -> Option<Vec<String>> {
    let range = format!("{commit}..HEAD");
    let out = Command::new("git")
        .arg("-C")
        .arg(repo_root)
        .args(["diff", "--name-only", &range])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let files = String::from_utf8_lossy(&out.stdout)
        .lines()
        .map(|l| l.trim().replace('\\', "/"))
        .filter(|l| !l.is_empty())
        .collect();
    Some(files)
}

#[cfg(test)]
mod tests {
    use super::normalize_origin_url;

    #[test]
    fn test_normalize_origin_url_equivalence() {
        let https = normalize_origin_url("https://github.com/Acme/Meadows.git").unwrap();
        let ssh = normalize_origin_url("git@github.com:acme/meadows.git").unwrap();
        let ssh_url = normalize_origin_url("ssh://git@github.com/Acme/meadows").unwrap();
        let token_https =
            normalize_origin_url("https://x-access-token:ghp_123@github.com/acme/meadows.git")
                .unwrap();

        assert_eq!(https, "github.com/acme/meadows");
        assert_eq!(ssh, https);
        assert_eq!(ssh_url, https);
        assert_eq!(token_https, https);
    }

    #[test]
    fn test_read_origin_url_from_git_config() {
        let tmp = tempfile::TempDir::new().unwrap();
        let cfg = tmp.path().join("config");
        std::fs::write(
            &cfg,
            r#"[core]
	repositoryformatversion = 0
[remote "upstream"]
	url = https://github.com/Other/Repo.git
[remote "origin"]
	url = git@github.com:Acme/Parley.git
	fetch = +refs/heads/*:refs/remotes/origin/*
"#,
        )
        .unwrap();
        let (url, fallback) = super::read_origin_url_from_git_config(tmp.path());
        assert_eq!(url.as_deref(), Some("github.com/acme/parley"));
        assert!(!fallback);

        std::fs::write(
            &cfg,
            "[includeIf \"gitdir:~/work/\"]\n\tpath = ~/.gitconfig-work\n",
        )
        .unwrap();
        let (url, fallback) = super::read_origin_url_from_git_config(tmp.path());
        assert!(url.is_none());
        assert!(fallback);
    }
}
