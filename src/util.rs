use crate::error::AppError;
use chrono::{DateTime, SecondsFormat, Utc};
use globset::Glob;
use std::path::{Component, Path, PathBuf};
use ulid::Ulid;

/// Generates a new Crockford Base32 ULID string.
pub fn new_ulid() -> String {
    Ulid::new().to_string()
}

/// Returns current UTC time.
pub fn now_utc() -> DateTime<Utc> {
    Utc::now()
}

/// Formats a UTC timestamp as RFC3339 with `Z` suffix (`2026-12-01T22:15:00Z`).
pub fn fmt_ts(dt: DateTime<Utc>) -> String {
    dt.to_rfc3339_opts(SecondsFormat::Secs, true)
}

/// Parses an RFC3339 timestamp string into UTC.
pub fn parse_ts(s: &str) -> Result<DateTime<Utc>, AppError> {
    DateTime::parse_from_rfc3339(s)
        .map(|dt| dt.with_timezone(&Utc))
        .map_err(|e| AppError::InvalidInput(format!("invalid timestamp `{s}`: {e}")))
}

/// Formats a past timestamp relative to `now` (e.g., `5m ago`, `20h ago`, `2d ago`).
pub fn format_relative_age(ts: &str, now: DateTime<Utc>) -> String {
    let Ok(parsed) = parse_ts(ts) else {
        return "unknown age".to_string();
    };
    let secs = (now - parsed).num_seconds().max(0);
    if secs < 60 {
        if secs < 5 {
            "just now".to_string()
        } else {
            format!("{secs}s ago")
        }
    } else if secs < 3600 {
        format!("{}m ago", secs / 60)
    } else if secs < 48 * 3600 {
        format!("{}h ago", secs / 3600)
    } else {
        format!("{}d ago", secs / 86400)
    }
}

/// Estimates token count using a deterministic ~4-chars-per-token heuristic.
pub fn estimate_tokens(text: &str) -> usize {
    text.len().div_ceil(4)
}

/// Atomically writes `bytes` to `path` via a sibling temporary file + rename.
/// An existing file keeps its permissions; a link at `path` is replaced.
pub fn atomic_write(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let file_name = path.file_name().and_then(|s| s.to_str()).unwrap_or("file");
    let tmp_name = format!(".{file_name}.{}.tmp", new_ulid());
    let tmp_path = path.with_file_name(tmp_name);
    let permissions = std::fs::symlink_metadata(path)
        .ok()
        .filter(|m| m.is_file())
        .map(|m| m.permissions());
    let written = write_new_file(&tmp_path, bytes, permissions)
        .and_then(|()| std::fs::rename(&tmp_path, path));
    if written.is_err() {
        let _ = std::fs::remove_file(&tmp_path);
    }
    written
}

/// Like [`atomic_write`], but a link at `path` stays and its target is written.
pub fn atomic_write_through_links(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let mut target = path.to_path_buf();
    for _ in 0..40 {
        if !is_link(&target) {
            return atomic_write(&target, bytes);
        }
        let next = std::fs::read_link(&target)?;
        target = target.parent().unwrap_or(Path::new("")).join(next);
    }
    Err(std::io::Error::other(format!(
        "too many links at {}",
        path.display()
    )))
}

pub fn is_link(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_symlink())
}

/// Creates `path` with `permissions` from the start, so that the contents of a
/// private file are never readable for others, not even for a moment.
fn write_new_file(
    path: &Path,
    bytes: &[u8],
    permissions: Option<std::fs::Permissions>,
) -> std::io::Result<()> {
    use std::io::Write;
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    if let Some(p) = &permissions {
        use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
        options.mode(p.mode() & 0o777);
    }
    let mut file = options.open(path)?;
    file.write_all(bytes)?;
    // The umask can take bits away when a file is created
    #[cfg(unix)]
    if let Some(p) = permissions {
        file.set_permissions(p)?;
    }
    #[cfg(not(unix))]
    let _ = permissions;
    Ok(())
}

/// True when writing to `path` changes something in the folder `root` itself:
/// no link on the way leads out of it, into its `.git` folder or nowhere.
pub fn stays_inside(root: &Path, path: &Path) -> bool {
    let Some(existing) = path
        .ancestors()
        .find(|p| std::fs::symlink_metadata(p).is_ok())
    else {
        return false;
    };
    let (Ok(root), Ok(target)) = (root.canonicalize(), existing.canonicalize()) else {
        return false;
    };
    target.strip_prefix(&root).is_ok_and(|rel| {
        !rel.components()
            .any(|c| c.as_os_str().eq_ignore_ascii_case(".git"))
    })
}

/// Returns true when `target` is a virtual claim (`resource:<slug>`, `lane:<slug>`, or `action:<key>`).
pub fn is_virtual_target(target: &str) -> bool {
    target.starts_with("resource:") || target.starts_with("lane:") || target.starts_with("action:")
}

/// Detects an RFC 3986 URL scheme (`^[a-zA-Z][a-zA-Z0-9+.-]*://`) so URLs passed in
/// `--doc-ref` or `--scope` are preserved verbatim instead of being path-normalized.
pub fn is_url(input: &str) -> bool {
    let trimmed = input.trim();
    let Some((scheme, rest)) = trimmed.split_once("://") else {
        return false;
    };
    if rest.is_empty() {
        return false;
    }
    let mut chars = scheme.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    first.is_ascii_alphabetic()
        && chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'))
}

/// Normalizes a task/fact/proposal scope entry: preserves URLs verbatim, otherwise normalizes
/// as a claim target (`resource:<slug>`, `lane:<slug>`, or repo-relative path/glob).
pub fn normalize_scope_target(input: &str, repo_root: Option<&Path>) -> Result<String, AppError> {
    let trimmed = input.trim();
    if is_url(trimmed) {
        return Ok(trimmed.to_string());
    }
    normalize_claim_target(trimmed, repo_root)
}

/// Normalizes a claim target (`resource:<slug>`, `lane:<slug>`, or a repo-relative POSIX path/glob).
pub fn normalize_claim_target(input: &str, repo_root: Option<&Path>) -> Result<String, AppError> {
    let trimmed = input.trim();
    if let Some(rest) = trimmed.strip_prefix("action:") {
        let key = rest.trim().replace('\\', "/").to_ascii_lowercase();
        let valid_segments = !key.is_empty()
            && key.split('/').all(|seg| {
                !seg.is_empty()
                    && seg != "."
                    && seg != ".."
                    && seg.chars().all(|c| {
                        c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '-' | '_' | '.')
                    })
            });
        if !valid_segments {
            return Err(AppError::InvalidInput(format!(
                "invalid action target `{trimmed}`; key segments must match [a-z0-9._-]"
            )));
        }
        return Ok(format!("action:{key}"));
    }
    if let Some((prefix, rest)) = trimmed
        .strip_prefix("resource:")
        .map(|r| ("resource", r))
        .or_else(|| trimmed.strip_prefix("lane:").map(|r| ("lane", r)))
    {
        let slug = rest.trim().to_ascii_lowercase();
        if slug.is_empty()
            || !slug.chars().all(|c| {
                c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '-' | '_' | '.')
            })
        {
            return Err(AppError::InvalidInput(format!(
                "invalid {prefix} target `{trimmed}`; slug must match [a-z0-9._-]+"
            )));
        }
        return Ok(format!("{prefix}:{slug}"));
    }
    normalize_repo_path(trimmed, repo_root)
}

/// Normalizes a repo-relative POSIX path or glob pattern and rejects traversal outside the repo.
fn canonicalize_best_effort(path: &Path) -> PathBuf {
    if let Ok(canon) = std::fs::canonicalize(path) {
        return canon;
    }
    let mut missing: Vec<std::ffi::OsString> = Vec::new();
    let mut cur = path;
    while let Some(name) = cur.file_name() {
        missing.push(name.to_os_string());
        let Some(parent) = cur.parent() else {
            return path.to_path_buf();
        };
        if let Ok(mut base) = std::fs::canonicalize(parent) {
            for part in missing.iter().rev() {
                base.push(part);
            }
            return base;
        }
        cur = parent;
    }
    path.to_path_buf()
}

pub fn normalize_repo_path(input: &str, repo_root: Option<&Path>) -> Result<String, AppError> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return Err(AppError::InvalidInput(
            "empty path/glob is not allowed".into(),
        ));
    }
    let slash_norm = trimmed.replace('\\', "/");

    let candidate = if Path::new(&slash_norm).is_absolute() {
        if let Some(root) = repo_root {
            let abs = PathBuf::from(&slash_norm);
            let canonical_root = canonicalize_best_effort(root);
            let canonical_abs = canonicalize_best_effort(&abs);
            let rel = abs
                .strip_prefix(root)
                .or_else(|_| abs.strip_prefix(&canonical_root))
                .or_else(|_| canonical_abs.strip_prefix(&canonical_root))
                .map_err(|_| {
                    AppError::InvalidInput(format!(
                        "path `{trimmed}` is outside repository root `{}`",
                        root.display()
                    ))
                })?;
            rel.to_string_lossy().replace('\\', "/")
        } else {
            return Err(AppError::InvalidInput(format!(
                "absolute path `{trimmed}` is not allowed without a repository root"
            )));
        }
    } else {
        slash_norm
    };

    let mut parts: Vec<String> = Vec::new();
    for comp in Path::new(&candidate).components() {
        match comp {
            Component::CurDir => {}
            Component::Normal(os) => {
                let s = os.to_string_lossy();
                if !s.is_empty() {
                    parts.push(s.into_owned());
                }
            }
            Component::ParentDir => {
                return Err(AppError::InvalidInput(format!(
                    "path traversal `..` is not allowed in `{trimmed}`"
                )));
            }
            Component::RootDir | Component::Prefix(_) => {
                return Err(AppError::InvalidInput(format!(
                    "invalid path root in `{trimmed}`"
                )));
            }
        }
    }

    if parts.is_empty() {
        return Ok("**".to_string());
    }
    Ok(parts.join("/"))
}

fn has_glob_meta(s: &str) -> bool {
    s.contains('*') || s.contains('?') || s.contains('[') || s.contains('{')
}

/// Extracts static leading path segments before the first glob metacharacter.
fn static_prefix_segments(pattern: &str) -> Vec<&str> {
    let mut out = Vec::new();
    for seg in pattern.split('/') {
        if seg.is_empty() || has_glob_meta(seg) {
            break;
        }
        out.push(seg);
    }
    out
}

/// Tells for many files whether they match any of a set of normalized globs/paths.
pub struct PathMatcher {
    /// Each target, the folder it stands for if any, and its compiled pattern.
    targets: Vec<(String, Option<String>, Option<globset::GlobMatcher>)>,
}

impl PathMatcher {
    pub fn new(globs: &[String]) -> Self {
        let targets = globs
            .iter()
            .filter(|g| !is_virtual_target(g))
            .map(|g| {
                let g = g.trim_end_matches('/');
                // The name of a folder can contain `[` too, as in `app/[id]/**`.
                let folder = match g.strip_suffix("/**") {
                    Some(dir) => Some(format!("{dir}/")),
                    None if has_glob_meta(g) => None,
                    None => Some(format!("{g}/")),
                };
                let pattern = Glob::new(g).ok().map(|c| c.compile_matcher());
                (g.to_string(), folder, pattern)
            })
            .collect();
        Self { targets }
    }

    pub fn matches(&self, path: &str) -> bool {
        let path = path.trim_start_matches("./").trim_end_matches('/');
        self.targets.iter().any(|(g, folder, pattern)| {
            g == path
                || g == "**"
                || folder.as_deref().is_some_and(|f| path.starts_with(f))
                || pattern.as_ref().is_some_and(|p| p.is_match(path))
        })
    }
}

/// Checks if a normalized file path matches any of the given normalized globs/paths.
pub fn path_matches_any_glob(path: &str, globs: &[String]) -> bool {
    PathMatcher::new(globs).matches(path)
}

fn literal_seg_prefix(seg: &str) -> &str {
    match seg.find(['*', '?', '[', '{']) {
        Some(idx) => &seg[..idx],
        None => seg,
    }
}

fn literal_seg_suffix(seg: &str) -> &str {
    match seg.rfind(['*', '?', '[', ']', '{', '}']) {
        Some(idx) => &seg[idx + 1..],
        None => seg,
    }
}

fn segments_disjoint(a: &str, b: &str) -> bool {
    let pa = literal_seg_prefix(a);
    let pb = literal_seg_prefix(b);
    if !pa.starts_with(pb) && !pb.starts_with(pa) {
        return true;
    }
    let sa = literal_seg_suffix(a);
    let sb = literal_seg_suffix(b);
    !sa.ends_with(sb) && !sb.ends_with(sa)
}

/// Checks if a normalized file path matches any of the given normalized globs/paths
/// while not matching any excluded globs/paths.
pub fn path_matches_globs_with_exclusions(
    path: &str,
    globs: &[String],
    exclusions: &[String],
) -> bool {
    path_matches_any_glob(path, globs) && !path_matches_any_glob(path, exclusions)
}

/// Returns true when every target covered by `narrower` is also covered by `broader`.
pub fn glob_covers(broader: &str, narrower: &str) -> bool {
    let b = broader.trim_end_matches('/');
    let n = narrower.trim_end_matches('/');
    if b == n {
        return true;
    }
    if is_url(b) || is_url(n) || is_virtual_target(b) || is_virtual_target(n) {
        return false;
    }
    if b == "**" {
        return true;
    }
    if !has_glob_meta(b) && (n == b || n.starts_with(&format!("{b}/"))) {
        return true;
    }
    if let Some(b_dir) = b.strip_suffix("/**").or_else(|| (b == "**").then_some("")) {
        if let Some(n_dir) = n.strip_suffix("/**").or_else(|| (n == "**").then_some("")) {
            if b_dir.is_empty() || n_dir == b_dir || n_dir.starts_with(&format!("{b_dir}/")) {
                return true;
            }
        }
        if !has_glob_meta(n)
            && (b_dir.is_empty() || n == b_dir || n.starts_with(&format!("{b_dir}/")))
        {
            return true;
        }
    }
    if !has_glob_meta(n) {
        if let Ok(gb) = Glob::new(b) {
            if gb.compile_matcher().is_match(n) {
                return true;
            }
        }
    }
    false
}

/// Computes overlapping globs from `globs_a` against `globs_b`, factoring out
/// carve-out `excl_a` and `excl_b` exclusions.
pub fn globs_overlap_with_exclusions(
    globs_a: &[String],
    excl_a: &[String],
    globs_b: &[String],
    excl_b: &[String],
) -> Vec<String> {
    let mut overlapping = Vec::new();
    for a in globs_a {
        for b in globs_b {
            if !globs_overlap(a, b) {
                continue;
            }
            if excl_a.iter().any(|e| glob_covers(e, b)) || excl_b.iter().any(|e| glob_covers(e, a))
            {
                continue;
            }
            overlapping.push(a.clone());
        }
    }
    overlapping.sort();
    overlapping.dedup();
    overlapping
}

/// Determines whether two normalized claim targets (paths, globs, `resource:*`, or `lane:*`) overlap.
pub fn globs_overlap(a: &str, b: &str) -> bool {
    if is_url(a) || is_url(b) {
        return a == b;
    }
    if is_virtual_target(a) || is_virtual_target(b) {
        return a == b;
    }

    let a = a.trim_end_matches('/');
    let b = b.trim_end_matches('/');
    if a == b || a == "**" || b == "**" {
        return true;
    }

    let a_meta = has_glob_meta(a);
    let b_meta = has_glob_meta(b);

    if !a_meta && !b_meta {
        return a == b || a.starts_with(&format!("{b}/")) || b.starts_with(&format!("{a}/"));
    }

    if let Ok(ga) = Glob::new(a) {
        let ma = ga.compile_matcher();
        if ma.is_match(b) {
            return true;
        }
        if !b_meta && ma.is_match(format!("{b}/__probe__")) {
            return true;
        }
    }
    if let Ok(gb) = Glob::new(b) {
        let mb = gb.compile_matcher();
        if mb.is_match(a) {
            return true;
        }
        if !a_meta && mb.is_match(format!("{a}/__probe__")) {
            return true;
        }
    }

    let pa = static_prefix_segments(a);
    let pb = static_prefix_segments(b);
    let min_len = pa.len().min(pb.len());
    if pa[..min_len] != pb[..min_len] {
        return false;
    }

    let ext_a = literal_extension(a);
    let ext_b = literal_extension(b);
    if let (Some(ea), Some(eb)) = (ext_a, ext_b) {
        if ea != eb {
            return false;
        }
    }

    if !a.contains("**") && !b.contains("**") {
        let sa: Vec<&str> = a.split('/').collect();
        let sb: Vec<&str> = b.split('/').collect();
        if sa.len() != sb.len() {
            return false;
        }
        for (xa, xb) in sa.iter().zip(sb.iter()) {
            if segments_disjoint(xa, xb) {
                return false;
            }
        }
    } else if let (Some(la), Some(lb)) = (a.rsplit('/').next(), b.rsplit('/').next()) {
        if la != "**"
            && lb != "**"
            && has_glob_meta(la)
            && has_glob_meta(lb)
            && segments_disjoint(la, lb)
        {
            return false;
        }
    }

    true
}

/// Canonicalizes a path string if possible on disk, falling back to `p`.
pub fn canonical_str(p: &str) -> String {
    std::fs::canonicalize(p)
        .map(|c| c.to_string_lossy().into_owned())
        .unwrap_or_else(|_| p.to_string())
}

fn literal_extension(pattern: &str) -> Option<&str> {
    let last = pattern.rsplit('/').next()?;
    let dot_idx = last.rfind('.')?;
    let ext = &last[dot_idx + 1..];
    if ext.is_empty() || has_glob_meta(ext) {
        None
    } else {
        Some(ext)
    }
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct UntrackedMcpProcess {
    pub pid: u32,
    pub started_at: String,
    pub command: String,
    pub status: String,
}

/// Parses POSIX `ps` `etime` strings (`[[dd-]hh:]mm:ss`) into elapsed seconds.
pub fn parse_ps_etime_seconds(s: &str) -> Option<u64> {
    let trimmed = s.trim();
    if trimmed.is_empty() {
        return None;
    }
    let (days, rest) = match trimmed.split_once('-') {
        Some((d, r)) => (d.trim().parse::<u64>().ok()?, r),
        None => (0, trimmed),
    };
    let parts: Vec<&str> = rest.split(':').collect();
    match parts.as_slice() {
        [mm, ss] => {
            let m: u64 = mm.parse().ok()?;
            let sec: u64 = ss.parse().ok()?;
            Some(days * 86400 + m * 60 + sec)
        }
        [hh, mm, ss] => {
            let h: u64 = hh.parse().ok()?;
            let m: u64 = mm.parse().ok()?;
            let sec: u64 = ss.parse().ok()?;
            Some(days * 86400 + h * 3600 + m * 60 + sec)
        }
        _ => None,
    }
}

/// When a process started, as an opaque token: a pid alone can be reused. Asks the system
/// directly, because this runs in hooks and in sandboxes that can't start `ps`. `None` when
/// the process is gone or the system doesn't say.
pub fn process_started(pid: u32) -> Option<String> {
    #[cfg(target_os = "linux")]
    {
        // Field 22, counted after the command name, which may contain spaces and brackets.
        let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
        let after_name = &stat[stat.rfind(')')? + 1..];
        after_name.split_whitespace().nth(19).map(str::to_string)
    }
    #[cfg(target_os = "macos")]
    {
        let pid = i32::try_from(pid).ok()?;
        // SAFETY: `info` is a plain C struct of integers, and the call writes at most
        // `size` bytes into it.
        let info = unsafe {
            let mut info: libc::proc_bsdinfo = std::mem::zeroed();
            let size = std::mem::size_of::<libc::proc_bsdinfo>() as i32;
            let target = std::ptr::addr_of_mut!(info).cast();
            if libc::proc_pidinfo(pid, libc::PROC_PIDTBSDINFO, 0, target, size) != size {
                return None;
            }
            info
        };
        Some(format!(
            "{}.{:06}",
            info.pbi_start_tvsec, info.pbi_start_tvusec
        ))
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        let _ = pid;
        None
    }
}

/// True when `pid` runs and, as far as the system says, is still the process that started
/// at `started`.
pub fn is_same_process_alive(pid: u32, started: Option<&str>) -> bool {
    match (process_started(pid), started) {
        (Some(now), Some(then)) => now == then,
        (Some(_), None) => true,
        #[cfg(unix)]
        (None, _) => i32::try_from(pid).is_ok_and(|pid| {
            // SAFETY: signal 0 only asks whether the process exists.
            pid > 0
                && (unsafe { libc::kill(pid, 0) } == 0
                    || std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM))
        }),
        #[cfg(not(unix))]
        (None, _) => true,
    }
}

/// Returns the OS process start-time token (`ps -p <pid> -o lstart=`) when `pid` is live.
pub fn process_start_token(pid: u32) -> Option<String> {
    if pid == 0 {
        return None;
    }
    #[cfg(unix)]
    {
        let out = std::process::Command::new("ps")
            .args(["-p", &pid.to_string(), "-o", "lstart="])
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
    #[cfg(not(unix))]
    {
        let _ = pid;
        None
    }
}

/// Returns true iff `pid` is alive and (when `expected_start` is known) shares that start token.
pub fn is_process_alive_with_start(pid: u32, expected_start: Option<&str>) -> bool {
    if pid == 0 {
        return false;
    }
    #[cfg(unix)]
    {
        let Some(current) = process_start_token(pid) else {
            return false;
        };
        if let Some(exp) = expected_start.map(str::trim).filter(|s| !s.is_empty()) {
            return current == exp;
        }
        true
    }
    #[cfg(not(unix))]
    {
        let _ = (pid, expected_start);
        true
    }
}

fn is_parley_mcp_command(args: &str) -> bool {
    let tokens: Vec<&str> = args.split_whitespace().collect();
    if tokens.is_empty() {
        return false;
    }
    let bin_idx = tokens.iter().position(|tok| {
        let name = std::path::Path::new(tok)
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or(tok);
        name == "parley"
    });
    let Some(idx) = bin_idx else {
        return false;
    };
    tokens[idx + 1..].contains(&"mcp")
}

/// Finds running `parley mcp` processes not present in `tracked_pids` whose start time precedes
/// `bin_mtime`, reporting them as `pre-tracking`.
pub fn find_untracked_parley_mcp_processes(
    bin_mtime: Option<std::time::SystemTime>,
    tracked_pids: &std::collections::HashSet<u32>,
    _store_dir: &std::path::Path,
) -> Vec<UntrackedMcpProcess> {
    #[cfg(unix)]
    {
        let Ok(out) = std::process::Command::new("ps")
            .args(["-eo", "pid=,etime=,args="])
            .output()
        else {
            return Vec::new();
        };
        if !out.status.success() {
            return Vec::new();
        }
        let self_pid = std::process::id();
        let now_sys = std::time::SystemTime::now();
        let now_dt = chrono::Utc::now();
        let stdout = String::from_utf8_lossy(&out.stdout);
        let mut results = Vec::new();
        for line in stdout.lines() {
            let trimmed = line.trim_start();
            if trimmed.is_empty() {
                continue;
            }
            let Some((pid_s, rest)) = trimmed.split_once(char::is_whitespace) else {
                continue;
            };
            let Ok(pid) = pid_s.parse::<u32>() else {
                continue;
            };
            if pid == 0 || pid == self_pid || tracked_pids.contains(&pid) {
                continue;
            }
            let rest = rest.trim_start();
            let Some((etime_s, cmd)) = rest.split_once(char::is_whitespace) else {
                continue;
            };
            let cmd = cmd.trim();
            if !is_parley_mcp_command(cmd) {
                continue;
            }
            let Some(elapsed_secs) = parse_ps_etime_seconds(etime_s) else {
                continue;
            };
            let Some(started_sys) =
                now_sys.checked_sub(std::time::Duration::from_secs(elapsed_secs))
            else {
                continue;
            };
            if bin_mtime.is_some_and(|bm| started_sys < bm) {
                let started_dt = now_dt - chrono::Duration::seconds(elapsed_secs as i64);
                results.push(UntrackedMcpProcess {
                    pid,
                    started_at: fmt_ts(started_dt),
                    command: cmd.to_string(),
                    status: "pre-tracking".to_string(),
                });
            }
        }
        results
    }
    #[cfg(not(unix))]
    {
        let _ = (bin_mtime, tracked_pids);
        Vec::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    #[test]
    fn test_normalize_repo_path() {
        let root = Path::new("/tmp/repo");
        assert_eq!(
            normalize_repo_path("./src\\auth\\jwt.ts", Some(root)).unwrap(),
            "src/auth/jwt.ts"
        );
        assert_eq!(
            normalize_repo_path("/tmp/repo/src/main.rs", Some(root)).unwrap(),
            "src/main.rs"
        );
        assert!(normalize_repo_path("../secret.txt", Some(root)).is_err());
        assert!(normalize_repo_path("/etc/passwd", Some(root)).is_err());
    }

    #[test]
    fn test_virtual_claim_targets() {
        assert_eq!(
            normalize_claim_target("resource:Full-Gate", None).unwrap(),
            "resource:full-gate"
        );
        assert_eq!(
            normalize_claim_target("lane:quest_data", None).unwrap(),
            "lane:quest_data"
        );
        assert!(normalize_claim_target("resource:", None).is_err());
        assert!(normalize_claim_target("resource:bad/slash", None).is_err());
        assert_eq!(
            normalize_claim_target("action:Merge-Queue/PR-42", None).unwrap(),
            "action:merge-queue/pr-42"
        );
        assert!(normalize_claim_target("action:", None).is_err());
        assert!(normalize_claim_target("action:a//b", None).is_err());
        assert!(normalize_claim_target("action:a/../b", None).is_err());

        assert!(globs_overlap("resource:full-gate", "resource:full-gate"));
        assert!(globs_overlap(
            "action:merge-queue/pr-42",
            "action:merge-queue/pr-42"
        ));
        assert!(!globs_overlap("action:merge-queue/pr-42", "**"));
        assert!(!globs_overlap("resource:full-gate", "resource:godot-gpu"));
        assert!(!globs_overlap("resource:full-gate", "**"));
        assert!(!globs_overlap("lane:quest-data", "src/**"));
    }

    #[test]
    fn test_globs_overlap_cases() {
        assert!(globs_overlap("src/auth/**", "src/auth/jwt.ts"));
        assert!(globs_overlap("src/**/*.ts", "src/auth/jwt.ts"));
        assert!(globs_overlap("src/auth", "src/auth/jwt.ts"));
        assert!(!globs_overlap("src/auth", "src/auth2/jwt.ts"));
        assert!(!globs_overlap("src/auth/**", "src/billing/**"));
        assert!(!globs_overlap("src/**/*.rs", "src/**/*.md"));
        assert!(globs_overlap("src/**/*.rs", "src/auth/**"));
        assert!(!globs_overlap(
            "tests/maps*.test.js",
            "tests/engine*.test.js"
        ));
        assert!(!globs_overlap("src/*foo.rs", "src/*bar.rs"));
        assert!(!globs_overlap("src/**/maps*.rs", "src/**/engine*.rs"));
        assert!(globs_overlap(
            "tests/maps*.test.js",
            "tests/maps_edge*.test.js"
        ));
    }

    #[test]
    fn test_path_matches_any_glob() {
        let globs = vec![
            "src/auth/**".to_string(),
            "Cargo.toml".to_string(),
            "resource:full-gate".to_string(),
        ];
        assert!(path_matches_any_glob("src/auth/refresh.rs", &globs));
        assert!(path_matches_any_glob("Cargo.toml", &globs));
        assert!(!path_matches_any_glob("src/billing/tax.rs", &globs));
    }

    #[test]
    fn test_is_url_and_scope_preservation() {
        assert!(is_url("https://github.com/o/r/pull/1"));
        assert!(is_url("http://localhost:8080/a?x=1#sec"));
        assert!(!is_url("src/main.rs"));
        assert!(!is_url("lane:auth"));
        assert!(!is_url("https://"));

        assert_eq!(
            normalize_scope_target("  https://example.com/a/b?q=1#frag  ", None).unwrap(),
            "https://example.com/a/b?q=1#frag"
        );
        assert!(globs_overlap(
            "https://example.com/a/b",
            "https://example.com/a/b"
        ));
        assert!(!globs_overlap(
            "https://example.com/a/b",
            "https://example.com/a/c"
        ));
    }

    #[test]
    fn test_globs_overlap_with_exclusions() {
        let globs_a = vec!["work/trial/**".to_string()];
        let excl_a = vec![
            "work/trial/a.py".to_string(),
            "work/trial/sub/**".to_string(),
        ];

        assert!(globs_overlap_with_exclusions(
            &globs_a,
            &excl_a,
            &["work/trial/a.py".to_string()],
            &[],
        )
        .is_empty());
        assert!(globs_overlap_with_exclusions(
            &globs_a,
            &excl_a,
            &["work/trial/sub/helper.py".to_string()],
            &[],
        )
        .is_empty());
        assert_eq!(
            globs_overlap_with_exclusions(&globs_a, &excl_a, &["work/trial/b.py".to_string()], &[]),
            vec!["work/trial/**".to_string()]
        );
        assert!(!path_matches_globs_with_exclusions(
            "work/trial/a.py",
            &globs_a,
            &excl_a
        ));
        assert!(path_matches_globs_with_exclusions(
            "work/trial/b.py",
            &globs_a,
            &excl_a
        ));
    }

    #[test]
    fn test_parse_ps_etime_seconds() {
        assert_eq!(parse_ps_etime_seconds("00:45"), Some(45));
        assert_eq!(parse_ps_etime_seconds("12:30"), Some(12 * 60 + 30));
        assert_eq!(
            parse_ps_etime_seconds("02:15:10"),
            Some(2 * 3600 + 15 * 60 + 10)
        );
        assert_eq!(
            parse_ps_etime_seconds("3-01:02:03"),
            Some(3 * 86400 + 3600 + 2 * 60 + 3)
        );
        assert_eq!(parse_ps_etime_seconds(""), None);
    }

    #[cfg(unix)]
    #[test]
    fn test_normalize_repo_path_through_symlinked_root() {
        let dir = tempfile::TempDir::new().unwrap();
        let real_repo = dir.path().join("real-repo");
        std::fs::create_dir_all(real_repo.join("src")).unwrap();
        let existing = real_repo.join("src/lib.rs");
        std::fs::write(&existing, "// lib\n").unwrap();

        let alias_repo = dir.path().join("alias-repo");
        std::os::unix::fs::symlink(&real_repo, &alias_repo).unwrap();

        let canon_root = std::fs::canonicalize(&real_repo).unwrap();
        assert_eq!(
            normalize_repo_path(
                &alias_repo.join("src/lib.rs").to_string_lossy(),
                Some(&canon_root),
            )
            .unwrap(),
            "src/lib.rs"
        );
        assert_eq!(
            normalize_repo_path(
                &alias_repo.join("src/new_dir/new_file.rs").to_string_lossy(),
                Some(&canon_root),
            )
            .unwrap(),
            "src/new_dir/new_file.rs"
        );
    }
}
