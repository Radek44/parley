use crate::config::{repo_config_path, Config};
use crate::git::detect_git_context;
use crate::model::StoppedPeerSummary;
#[cfg(not(test))]
use crate::store::resolve_home_dir;
use crate::store::{
    derive_project_id, folder_store_dir, resolve_existing_store_dir, resolve_store_dir,
};
use crate::util::{atomic_write, fmt_ts, format_relative_age, now_utc, parse_ts};
use chrono::Duration;
use rusqlite::{Connection, OpenFlags};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RegistryEntry {
    pub project_id: String,
    pub repo_root: String,
    pub store_dir: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    pub active_peers: usize,
    pub open_proposals: usize,
    pub open_tasks: usize,
    pub latest_seq: i64,
    pub updated_at: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct GlobalRegistry {
    #[serde(default)]
    projects: BTreeMap<String, RegistryEntry>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DiscoveredProject {
    /// `"current"` | `"child"` | `"ancestor"` | `"other"`
    pub relation: String,
    pub project_id: String,
    pub repo_root: String,
    pub store_dir: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    pub active_peers: usize,
    pub open_proposals: usize,
    pub open_tasks: usize,
    pub latest_seq: i64,
    pub updated_at: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub stopped_peers: Vec<StoppedPeerSummary>,
}

pub fn resolve_registry_home(home_override: Option<&Path>) -> Option<PathBuf> {
    if let Some(h) = home_override {
        return Some(h.to_path_buf());
    }
    #[cfg(test)]
    return Some(unit_test_home());
    #[cfg(not(test))]
    registry_home_from_env()
}

/// Unit tests run inside this process, so they get a scratch home instead of the
/// contributor's own.
#[cfg(test)]
fn unit_test_home() -> PathBuf {
    thread_local! {
        static HOME: tempfile::TempDir = tempfile::TempDir::new().expect("create scratch home");
    }
    HOME.with(|home| home.path().to_path_buf())
}

#[cfg(not(test))]
fn registry_home_from_env() -> Option<PathBuf> {
    if let Ok(env_home) = std::env::var("PARLEY_HOME") {
        let home = PathBuf::from(env_home.trim());
        if home.is_absolute() {
            return Some(home);
        }
    }
    resolve_home_dir(None)
}

fn registry_path(home_override: Option<&Path>) -> Option<PathBuf> {
    resolve_registry_home(home_override).map(|h| h.join(".parley").join("registry.json"))
}

/// What tells projects apart: their store. Two repositories can carry the same project id.
fn store_key(store_dir: &Path) -> String {
    canonical(store_dir).to_string_lossy().into_owned()
}

fn canonical(path: &Path) -> PathBuf {
    std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

/// The registered projects by [`store_key`], whatever keys the file uses.
fn load_registry(path: &Path) -> GlobalRegistry {
    let stored: GlobalRegistry = std::fs::read_to_string(path)
        .ok()
        .and_then(|raw| serde_json::from_str(&raw).ok())
        .unwrap_or_default();
    let mut projects: BTreeMap<String, RegistryEntry> = BTreeMap::new();
    for entry in stored.projects.into_values() {
        let key = store_key(Path::new(&entry.store_dir));
        let is_newer = projects
            .get(&key)
            .is_none_or(|known| known.updated_at < entry.updated_at);
        if is_newer {
            projects.insert(key, entry);
        }
    }
    GlobalRegistry { projects }
}

/// Writes the registry with project ids as keys, as every version reads it. When an id is
/// taken, the store folder is added to the key.
fn save_registry(path: &Path, reg: GlobalRegistry) {
    let mut projects = BTreeMap::new();
    for entry in reg.projects.into_values() {
        let mut key = entry.project_id.clone();
        if projects.contains_key(&key) {
            key = format!("{key}@{}", entry.store_dir);
        }
        projects.insert(key, entry);
    }
    if let Ok(bytes) = serde_json::to_vec_pretty(&GlobalRegistry { projects }) {
        let _ = atomic_write(path, &bytes);
    }
}

/// Best-effort atomic update to `~/.parley/registry.json` (never fails caller operations).
pub fn touch_registry_entry(home_override: Option<&Path>, entry: RegistryEntry) {
    let Some(path) = registry_path(home_override) else {
        return;
    };
    let mut reg = load_registry(&path);
    let key = store_key(Path::new(&entry.store_dir));
    let now = now_utc();
    let cutoff = now - Duration::days(7);

    let before_len = reg.projects.len();
    reg.projects.retain(|_, existing| {
        let root_ok = Path::new(&existing.repo_root).is_dir();
        let fresh = parse_ts(&existing.updated_at).is_ok_and(|ts| ts >= cutoff);
        root_ok && (fresh || existing.active_peers > 0)
    });
    let pruned = reg.projects.len() != before_len;

    if !pruned {
        if let Some(prev) = reg.projects.get(&key) {
            let unchanged = prev.project_id == entry.project_id
                && prev.repo_root == entry.repo_root
                && prev.store_dir == entry.store_dir
                && prev.branch == entry.branch
                && prev.active_peers == entry.active_peers
                && prev.open_proposals == entry.open_proposals
                && prev.open_tasks == entry.open_tasks
                && prev.latest_seq == entry.latest_seq;
            let recent =
                parse_ts(&prev.updated_at).is_ok_and(|ts| now - ts < Duration::seconds(60));
            if unchanged && recent {
                return;
            }
        }
    }

    reg.projects.insert(key, entry);
    save_registry(&path, reg);
}

/// Removes a repository from `~/.parley/registry.json` (e.g. on `parley disable`).
pub fn remove_registry_entry(home_override: Option<&Path>, repo_root: &Path, store_dir: &Path) {
    let Some(path) = registry_path(home_override) else {
        return;
    };
    let mut reg = load_registry(&path);
    let before_len = reg.projects.len();
    let (root, key) = (canonical(repo_root), store_key(store_dir));
    reg.projects
        .retain(|known, entry| *known != key && canonical(Path::new(&entry.repo_root)) != root);
    if reg.projects.len() != before_len {
        save_registry(&path, reg);
    }
}

fn is_entry_enabled(repo_root: &Path, store_dir: &Path) -> bool {
    let marker_in = |dir: &Path| {
        if dir.join(crate::init::DISABLED_MARKER).exists() {
            Some(false)
        } else if dir.join(crate::init::ENABLED_MARKER).exists() {
            Some(true)
        } else {
            None
        }
    };
    let folder_store = folder_store_dir(repo_root).ok();
    if folder_store.is_none() && store_dir == repo_root.join(".parley").join("local") {
        return false;
    }
    // A clone that uses a shared store keeps its markers in its own store folder.
    marker_in(store_dir)
        .or_else(|| {
            let git = detect_git_context(repo_root)?;
            marker_in(&git.common_dir.join("parley"))
        })
        .or_else(|| marker_in(&folder_store?))
        .unwrap_or_else(|| repo_config_path(repo_root).is_some())
}

fn refresh_entry_read_only(entry: &mut RegistryEntry) -> Vec<StoppedPeerSummary> {
    let db_path = Path::new(&entry.store_dir).join("state.db");
    if !db_path.is_file() {
        entry.active_peers = 0;
        entry.open_proposals = 0;
        entry.open_tasks = 0;
        entry.latest_seq = 0;
        return Vec::new();
    }
    let Ok(conn) = Connection::open_with_flags(
        &db_path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    ) else {
        return Vec::new();
    };
    let now = now_utc();
    if let Ok(mut stmt) =
        conn.prepare("SELECT lease_expires_at FROM sessions WHERE status = 'active'")
    {
        if let Ok(rows) = stmt.query_map([], |row| row.get::<_, String>(0)) {
            entry.active_peers = rows
                .flatten()
                .filter(|ts| parse_ts(ts).is_ok_and(|exp| now <= exp))
                .count();
        }
    }
    if let Ok(cnt) = conn.query_row(
        "SELECT COUNT(*) FROM proposals WHERE status IN ('open', 'needs_human')",
        [],
        |r| r.get::<_, i64>(0),
    ) {
        entry.open_proposals = cnt.max(0) as usize;
    }
    if let Ok(cnt) = conn.query_row(
        "SELECT COUNT(*) FROM tasks WHERE status NOT IN ('done', 'cancelled')",
        [],
        |r| r.get::<_, i64>(0),
    ) {
        entry.open_tasks = cnt.max(0) as usize;
    }
    if let Ok(seq) = conn.query_row("SELECT COALESCE(MAX(seq), 0) FROM events", [], |r| {
        r.get::<_, i64>(0)
    }) {
        entry.latest_seq = seq;
    }
    let mut stopped_peers = Vec::new();
    if let Ok(mut stmt) = conn.prepare(
        "SELECT agent_id, COALESCE(stopped_at, last_seen_at), COALESCE(stop_reason, summary)
         FROM sessions
         WHERE status = 'stopped'
         ORDER BY COALESCE(stopped_at, last_seen_at) DESC",
    ) {
        if let Ok(rows) = stmt.query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, Option<String>>(2)?,
            ))
        }) {
            for (agent_id, stopped_at, reason) in rows.flatten() {
                let age = format_relative_age(&stopped_at, now);
                stopped_peers.push(StoppedPeerSummary {
                    agent_id,
                    stopped_at,
                    reason,
                    age,
                });
            }
        }
    }
    stopped_peers
}

fn relation_for(cwd_abs: &Path, root_str: &str) -> &'static str {
    let root = std::fs::canonicalize(root_str).unwrap_or_else(|_| PathBuf::from(root_str));
    if cwd_abs == root {
        "current"
    } else if root.starts_with(cwd_abs) {
        "child"
    } else if cwd_abs.starts_with(&root) {
        "ancestor"
    } else {
        "other"
    }
}

fn probe_and_insert_dir(
    dir: &Path,
    require_quick_marker: bool,
    map: &mut BTreeMap<String, RegistryEntry>,
) {
    if require_quick_marker {
        let has_marker = repo_config_path(dir).is_some()
            || dir.join(".git").join("parley").join("state.db").is_file()
            || dir.join(".git").join("parley").join("enabled").is_file();
        if !has_marker {
            return;
        }
    }
    let git = detect_git_context(dir);
    if !require_quick_marker && git.is_none() && !dir.join(".parley").is_dir() {
        return;
    }
    let repo_root = git.as_ref().map(|g| g.repo_root.as_path()).unwrap_or(dir);
    let cfg = Config::load(repo_root, git.as_ref()).unwrap_or_default();
    let project_id = derive_project_id(&cfg, git.as_ref(), repo_root);
    let shared = resolve_existing_store_dir(None, dir, git.as_ref(), &cfg, None)
        .filter(|_| cfg.shared_store.is_some());
    let store_dir = if let Some(shared) = shared {
        Ok(shared)
    } else if let Some(ref g) = git {
        let candidate = g.common_dir.join("parley");
        if candidate.join("state.db").is_file() || candidate.join("enabled").is_file() {
            Ok(candidate)
        } else {
            folder_store_dir(&g.worktree_root)
        }
    } else {
        resolve_store_dir(None, dir, None, &cfg, None)
    };
    let Ok(store_dir) = store_dir else {
        return;
    };
    let key = store_key(&store_dir);
    if map.contains_key(&key) {
        return;
    }
    if !is_entry_enabled(repo_root, &store_dir) {
        return;
    }
    if !store_dir.join("state.db").is_file() && !repo_root.join(".parley").is_dir() {
        return;
    }
    map.insert(
        key,
        RegistryEntry {
            project_id,
            repo_root: repo_root.to_string_lossy().into_owned(),
            store_dir: store_dir.to_string_lossy().into_owned(),
            branch: git.and_then(|g| g.branch),
            active_peers: 0,
            open_proposals: 0,
            open_tasks: 0,
            latest_seq: 0,
            updated_at: fmt_ts(now_utc()),
        },
    );
}

fn scan_immediate_subdirs(cwd_abs: &Path, map: &mut BTreeMap<String, RegistryEntry>) {
    let Ok(entries) = std::fs::read_dir(cwd_abs) else {
        return;
    };
    for dir_entry in entries.flatten() {
        let sub = dir_entry.path();
        if sub.is_dir() {
            probe_and_insert_dir(&sub, true, map);
        }
    }
}

/// Discovers Parley-coordinated projects from `~/.parley/registry.json` and 1-level child dirs.
pub fn discover_projects(
    cwd: &Path,
    home_override: Option<&Path>,
    include_all: bool,
) -> Vec<DiscoveredProject> {
    let cwd_abs = std::fs::canonicalize(cwd).unwrap_or_else(|_| cwd.to_path_buf());
    let mut map = registry_path(home_override)
        .map(|p| load_registry(&p).projects)
        .unwrap_or_default();

    probe_and_insert_dir(&cwd_abs, false, &mut map);
    scan_immediate_subdirs(&cwd_abs, &mut map);

    let mut out = Vec::new();
    for mut entry in map.into_values() {
        let root_path = Path::new(&entry.repo_root);
        let store_path = Path::new(&entry.store_dir);
        if !root_path.is_dir() || !is_entry_enabled(root_path, store_path) {
            continue;
        }
        let stopped_peers = refresh_entry_read_only(&mut entry);
        let rel = relation_for(&cwd_abs, &entry.repo_root);
        if !include_all && rel == "other" {
            continue;
        }
        out.push(DiscoveredProject {
            relation: rel.to_string(),
            project_id: entry.project_id,
            repo_root: entry.repo_root,
            store_dir: entry.store_dir,
            branch: entry.branch,
            active_peers: entry.active_peers,
            open_proposals: entry.open_proposals,
            open_tasks: entry.open_tasks,
            latest_seq: entry.latest_seq,
            updated_at: entry.updated_at,
            stopped_peers,
        });
    }

    out.sort_by_key(|p| {
        let rel_rank = match p.relation.as_str() {
            "current" => 0,
            "child" => 1,
            "ancestor" => 2,
            _ => 3,
        };
        (
            rel_rank,
            std::cmp::Reverse(p.active_peers),
            std::cmp::Reverse(p.open_proposals),
            p.project_id.clone(),
        )
    });
    out
}

/// Formats discovered projects as Markdown for `parley discover` and `parley watch --all --once`.
pub fn format_discovered_md(cwd: &Path, projects: &[DiscoveredProject]) -> String {
    if projects.is_empty() {
        return format!(
            "No Parley-coordinated repositories found for {}.\n",
            cwd.display()
        );
    }
    let mut out = format!("## parley discover ({})\n", cwd.display());
    for p in projects {
        let branch = p.branch.as_deref().unwrap_or("-");
        out.push_str(&format!(
            "- **{}** [`{}`] ({}, branch: `{}`, active peers: `{}`, open props: `{}`, open tasks: `{}`, seq: `{}`)\n",
            p.project_id,
            p.relation,
            p.repo_root,
            branch,
            p.active_peers,
            p.open_proposals,
            p.open_tasks,
            p.latest_seq
        ));
        for sp in &p.stopped_peers {
            let reason = sp
                .reason
                .as_deref()
                .map(|r| format!(": {r}"))
                .unwrap_or_default();
            out.push_str(&format!(
                "  - stopped peer `{}` (stopped {}{reason})\n",
                sp.agent_id, sp.age
            ));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_touch_registry_entry_skips_redundant_write() {
        let tmp = tempfile::TempDir::new().unwrap();
        let repo = tmp.path().join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        let entry = RegistryEntry {
            project_id: "test-proj".to_string(),
            repo_root: repo.to_string_lossy().into_owned(),
            store_dir: tmp.path().join("store").to_string_lossy().into_owned(),
            branch: Some("main".to_string()),
            active_peers: 1,
            open_proposals: 0,
            open_tasks: 2,
            latest_seq: 10,
            updated_at: crate::util::fmt_ts(now_utc()),
        };

        touch_registry_entry(Some(tmp.path()), entry.clone());
        let reg_path = registry_path(Some(tmp.path())).unwrap();
        let first_mtime = std::fs::metadata(&reg_path).unwrap().modified().unwrap();
        let first_bytes = std::fs::read(&reg_path).unwrap();

        std::thread::sleep(std::time::Duration::from_millis(20));
        // Same state within 60s must skip disk rewrite.
        let mut same_later = entry.clone();
        same_later.updated_at = crate::util::fmt_ts(now_utc());
        touch_registry_entry(Some(tmp.path()), same_later);
        assert_eq!(std::fs::read(&reg_path).unwrap(), first_bytes);
        assert_eq!(
            std::fs::metadata(&reg_path).unwrap().modified().unwrap(),
            first_mtime
        );

        // Changed state must write immediately.
        let mut changed = entry;
        changed.latest_seq = 11;
        touch_registry_entry(Some(tmp.path()), changed);
        assert_ne!(std::fs::read(&reg_path).unwrap(), first_bytes);
    }
}
