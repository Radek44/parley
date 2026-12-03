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

/// Detects Git repository and worktree context from `cwd`.
pub fn detect_git_context(cwd: &Path) -> Option<GitContext> {
    let top = run_git(cwd, &["rev-parse", "--show-toplevel"])?;
    let common_raw = run_git(cwd, &["rev-parse", "--git-common-dir"])?;

    let worktree_root = PathBuf::from(&top);
    let worktree_root = std::fs::canonicalize(&worktree_root).unwrap_or(worktree_root);

    let common_candidate = PathBuf::from(&common_raw);
    let common_abs = if common_candidate.is_absolute() {
        common_candidate
    } else {
        cwd.join(common_candidate)
    };
    let common_dir = std::fs::canonicalize(&common_abs).unwrap_or(common_abs);

    let branch = run_git(&worktree_root, &["symbolic-ref", "--short", "HEAD"])
        .or_else(|| run_git(&worktree_root, &["rev-parse", "--short", "HEAD"]));
    let head_commit = run_git(&worktree_root, &["rev-parse", "--short", "HEAD"]);
    let origin_url = run_git(&worktree_root, &["config", "--get", "remote.origin.url"])
        .and_then(|u| normalize_origin_url(&u));
    let root_commit = run_git(&worktree_root, &["rev-list", "--max-parents=0", "HEAD"])
        .and_then(|s| s.lines().next().map(|l| l.trim().to_string()))
        .filter(|s| !s.is_empty());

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
        let https = normalize_origin_url("https://github.com/Radek44/Untamed.git").unwrap();
        let ssh = normalize_origin_url("git@github.com:radek44/untamed.git").unwrap();
        let ssh_url = normalize_origin_url("ssh://git@github.com/Radek44/untamed").unwrap();
        let token_https =
            normalize_origin_url("https://x-access-token:ghp_123@github.com/radek44/untamed.git")
                .unwrap();

        assert_eq!(https, "github.com/radek44/untamed");
        assert_eq!(ssh, https);
        assert_eq!(ssh_url, https);
        assert_eq!(token_https, https);
    }
}
