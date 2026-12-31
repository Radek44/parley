use crate::config::{is_users_home, repo_config_path, Config};
use crate::error::AppError;
use crate::git::GitContext;
use crate::store::{
    derive_project_id, local_store_location, require_writable, store_location, Store,
};
use crate::util::{atomic_write, atomic_write_through_links, stays_inside};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use std::path::Path;

const MARKER_START: &str = "<!-- parley:start -->";
const MARKER_END: &str = "<!-- parley:end -->";
const HOOK_MARKER: &str = "# parley:managed";

const MANAGED_SNIPPET: &str = r#"<!-- parley:start -->
## Multi-Agent Coordination (`parley`)
- Before exploring the repo or editing files, call `parley_brief` (or run `parley brief --format md`).
- Before editing files or running exclusive gates, acquire a claim via `parley_claim` (supports paths, `lane:<slug>`, and `resource:<slug>`).
- Record critical safety rules with `parley_fact` (`pinned: true`), cross-lane asks with `parley_task` (`kind: "request"`), and contested decisions with `parley_propose`.
- Before ending or handing off work, emit `parley_handoff` and call `parley_leave`.
<!-- parley:end -->"#;

const SKILL_MD: &str = r#"---
name: parley
description: Coordinate work across independent agents (Claude Code, Codex, Antigravity) using shared claims, pinned invariants, proposals, threaded messages, and handoffs.
---

# `parley` Coordination Workflow

1. **Session Start / Post-Compaction**: Call `parley_brief` (or run `parley brief --format md`) before scanning files or making edits. Pass `model` when known, and pass `parent_agent_id` for delegated sub-agents so workers nest cleanly and don't skew lead quorum.
   - **Pin CLI Identity Once Per Shell**: Run `eval "$(parley whoami --export)"` (or set `PARLEY_AGENT_ID` / `PARLEY_HARNESS`) so later CLI calls keep one consistent identity.
2. **Before Editing or Exclusive Runs**: Acquire a claim with `parley_claim` (supports repo globs, `lane:<slug>`, and `resource:<slug>`). Respect active exclusive conflicts and `lane_warnings`.
   - **Own Namespace Needs No Claim**: Do not claim files solely inside your own namespace (e.g., `.parley/handoffs/<agent>-*` or private scratch files).
   - **Action Claims Before One-Shot Side Effects**: Before external one-shot actions (merge-queue submit, deploy, release), check with `parley claim --check action:<key>`, take a short-lease claim (`action:<key>`), or send `kind="intent"`.
   - **Scoped Command Locks**: Prefer `parley with-lock resource:<gate> -- <cmd...>` when wrapping test gates or shared commands so locks release automatically on exit. In Codex's default sandbox, `parley` shell commands (`with-lock` too) fail until `<repo>/.git/parley` is in `writable_roots`.
   - **Shared Worktree Commits**: When sharing one working tree with peers, acquire `parley_claim` on `resource:git-commit` (or use `parley with-lock`) before staging/committing, stage only your lane's files (`git add <your-lane-files>`), and include any durable `.parley/` changes you promoted so the tree stays clean.
3. **Share Truths, Requests & Consensus**:
   - Record verified facts or live safety invariants (`pinned: true`) via `parley_fact`.
   - File cross-lane change requests via `parley_task` (`kind: "request"`, `scope`, `repro_cmd`).
   - Use `parley_message` (`thread_id`) + `parley_wait` (returns after at most 50 seconds, so call it again to keep waiting; also takes `watch_globs` for claim releases, and `on_handoff: true`), or `parley_propose` when peers disagree. Poll using `parley_brief(mode: "delta")` + `parley wait --timeout 300` rather than repeated full briefs.
4. **Wrap-Up / Handoff**: Emit a structured handoff (`parley_handoff`, using `durable: true` only when promoting long-lived cross-branch/cloud handoffs) and finish with `parley_leave`. Use `parley pause`, `parley leave --keep-claims`, or `parley claim --held-by <id>` when claims must outlive the turn or cover remote writers.
5. **Read-Only Inspection**: Use `parley log --since <seq>` to tail events without creating/mutating store state, or `parley join --observer` for a read-only observer session (blocked from claiming files).
"#;

const PRE_COMMIT_SCRIPT: &str = r#"#!/usr/bin/env sh
# parley:managed
# Advisory/strict claim check against staged files.
if ! command -v parley >/dev/null 2>&1; then
  exit 0
fi
STAGED=$(git diff --cached --name-only)
if [ -z "$STAGED" ]; then
  exit 0
fi
if [ "${PARLEY_FORCE:-0}" = "1" ]; then
  exit 0
fi
# shellcheck disable=SC2086
parley claim --check-only $STAGED
STATUS=$?
# Only a claim conflict in strict mode (exit code 3) blocks the commit.
if [ "$STATUS" -eq 3 ]; then
  exit 3
fi
if [ "$STATUS" -ne 0 ]; then
  echo "parley: claim check skipped (exit code $STATUS)" >&2
fi
exit 0
"#;

#[derive(Debug, Clone)]
pub struct InitOptions {
    pub dry_run: bool,
    pub durable: bool,
    pub hooks: bool,
    pub skill: bool,
    pub uninstall: bool,
    pub purge: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InitReport {
    pub dry_run: bool,
    pub uninstall: bool,
    pub store_dir: String,
    pub actions: Vec<String>,
}

/// Marker files inside the live store dir. They live in the git common dir (or the
/// shared project store), so they apply to every worktree and branch of the repo.
pub const ENABLED_MARKER: &str = "enabled";
pub const DISABLED_MARKER: &str = "disabled";

/// Whether this repo opted into parley coordination, and why.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Enablement {
    pub enabled: bool,
    /// `disabled_marker`, `enabled_marker`, `durable_config`, or `none`.
    pub reason: String,
    pub store_dir: String,
}

/// Decides enablement without creating anything, so it is safe to call from MCP
/// `initialize` in arbitrary repositories.
/// Precedence: an explicit `parley disable` wins, then `parley enable`/`init`'s marker,
/// then a committed `.parley/config.toml`. A bare live store does NOT count: any CLI
/// call creates one, so it says nothing about whether the user opted in.
pub fn resolve_enablement(
    cwd: &Path,
    git: Option<&GitContext>,
    store_override: Option<&Path>,
) -> Result<Enablement, AppError> {
    let repo_root = git.map(|g| g.repo_root.as_path());
    let cfg = load_config_or_default(cwd, git);
    let store_dir = store_location(store_override, cwd, git, &cfg, None)?;
    let marker_dir = local_store_location(store_override, cwd, git)?;

    let reason = if marker_dir.join(DISABLED_MARKER).exists() {
        "disabled_marker"
    } else if marker_dir.join(ENABLED_MARKER).exists() {
        "enabled_marker"
    } else if repo_root.is_some_and(|r| repo_config_path(r).is_some()) {
        "durable_config"
    } else {
        "none"
    };
    Ok(Enablement {
        enabled: !matches!(reason, "disabled_marker" | "none"),
        reason: reason.to_string(),
        store_dir: store_dir.to_string_lossy().into_owned(),
    })
}

/// The config if it can be read, otherwise the defaults. For steps that have to work with an
/// unreadable config, such as switching parley off.
fn load_config_or_default(cwd: &Path, git: Option<&GitContext>) -> Config {
    Config::load(git.map_or(cwd, |g| &g.repo_root), git).unwrap_or_default()
}

/// `parley enable` / `parley disable`: toggles only this clone's markers (no scaffolding).
/// Doesn't depend on either config file being readable.
pub fn set_enabled(
    cwd: &Path,
    git: Option<&GitContext>,
    store_override: Option<&Path>,
    enabled: bool,
) -> Result<Enablement, AppError> {
    let marker_dir = local_store_location(store_override, cwd, git)?;
    require_writable(&marker_dir)?;
    let (add, remove) = if enabled {
        (ENABLED_MARKER, DISABLED_MARKER)
    } else {
        (DISABLED_MARKER, ENABLED_MARKER)
    };
    remove_if_exists(&marker_dir.join(remove))?;
    atomic_write(&marker_dir.join(add), b"")?;
    if !enabled {
        let root = git.map(|g| g.worktree_root.as_path()).unwrap_or(cwd);
        crate::registry::remove_registry_entry(None, root, &marker_dir);
    }
    resolve_enablement(cwd, git, store_override)
}

fn remove_if_exists(path: &Path) -> Result<(), AppError> {
    match std::fs::remove_file(path) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e.into()),
        _ => Ok(()),
    }
}

pub fn run_init(
    cwd: &Path,
    git: Option<&GitContext>,
    store_override: Option<&Path>,
    opts: &InitOptions,
) -> Result<InitReport, AppError> {
    let root = git.map(|g| g.worktree_root.as_path()).unwrap_or(cwd);
    let cfg = if opts.uninstall {
        load_config_or_default(cwd, git)
    } else {
        Config::load(git.map_or(cwd, |g| &g.repo_root), git)?
    };
    let project_id = derive_project_id(&cfg, git, root);
    let store_dir = store_location(store_override, cwd, git, &cfg, None)?;
    let marker_dir = local_store_location(store_override, cwd, git)?;
    let mut actions = Vec::new();

    if opts.uninstall {
        // Checked before anything is removed. In a git repository the folder is created if
        // needed, because the marker that keeps parley off goes there.
        if !opts.dry_run && (git.is_some() || marker_dir.exists()) {
            require_writable(&marker_dir)?;
        }
        let shared_store = cfg.shared_store.is_some().then_some(store_dir.as_path());
        uninstall_managed(root, git, &marker_dir, shared_store, opts, &mut actions)?;
        return Ok(InitReport {
            dry_run: opts.dry_run,
            uninstall: true,
            store_dir: store_dir.to_string_lossy().into_owned(),
            actions,
        });
    }

    check_init_targets(root, opts)?;

    if !opts.dry_run {
        require_writable(&marker_dir)?;
        require_writable(&store_dir)?;
        let store = Store::open(&store_dir, cfg)?;
        let _ = store.set_meta("project_id", &project_id);
        remove_if_exists(&marker_dir.join(DISABLED_MARKER))?;
        atomic_write(&marker_dir.join(ENABLED_MARKER), b"")?;
    }
    actions.push(format!("initialize live store at {}", store_dir.display()));
    actions.push("mark repository parley-enabled".to_string());

    let agents_md = root.join("AGENTS.md");
    upsert_marker_file(&agents_md, MANAGED_SNIPPET, opts.dry_run, &mut actions)?;

    let claude_md = root.join("CLAUDE.md");
    if claude_md.is_file() || opts.hooks {
        upsert_marker_file(&claude_md, MANAGED_SNIPPET, opts.dry_run, &mut actions)?;
    }

    let mcp_json = root.join(".mcp.json");
    upsert_mcp_json(&mcp_json, opts.dry_run, &mut actions)?;

    if opts.durable {
        let sync_dir = root.join(".parley");
        for sub in ["decisions", "tasks", "handoffs", "proposals"] {
            let p = sync_dir.join(sub);
            if !p.exists() {
                if !opts.dry_run {
                    std::fs::create_dir_all(&p)?;
                }
                actions.push(format!("create durable directory {}", p.display()));
            }
        }
        let cfg_path = sync_dir.join("config.toml");
        if !cfg_path.exists() && !is_users_home(root) {
            let default_toml = Config::default().to_toml_pretty()?;
            if !opts.dry_run {
                atomic_write_through_links(&cfg_path, default_toml.as_bytes())?;
            }
            actions.push(format!("write default config {}", cfg_path.display()));
        }
        ensure_gitignore_line(root, ".parley/local/", opts.dry_run, &mut actions)?;
    }

    if opts.skill {
        let skill_path = root
            .join(".agents")
            .join("skills")
            .join("parley")
            .join("SKILL.md");
        if !opts.dry_run {
            atomic_write_through_links(&skill_path, SKILL_MD.as_bytes())?;
        }
        actions.push(format!("write portable skill {}", skill_path.display()));
    }

    if opts.hooks {
        let claude_settings = root.join(".claude").join("settings.json");
        upsert_claude_hooks(&claude_settings, opts.dry_run, &mut actions)?;

        if let Some(g) = git {
            let hook_path = g.common_dir.join("hooks").join("pre-commit");
            install_git_hook(&hook_path, opts.dry_run, &mut actions)?;
        }
    }

    Ok(InitReport {
        dry_run: opts.dry_run,
        uninstall: false,
        store_dir: store_dir.to_string_lossy().into_owned(),
        actions,
    })
}

/// Refuses, before anything is written, when a file that `init` would write in
/// the repository is a link to somewhere else.
fn check_init_targets(root: &Path, opts: &InitOptions) -> Result<(), AppError> {
    let mut targets = vec!["AGENTS.md", ".mcp.json"];
    if opts.hooks || root.join("CLAUDE.md").is_file() {
        targets.push("CLAUDE.md");
    }
    if opts.hooks {
        targets.push(".claude/settings.json");
    }
    if opts.skill {
        targets.push(".agents/skills/parley/SKILL.md");
    }
    if opts.durable {
        targets.extend([
            ".gitignore",
            ".parley/config.toml",
            ".parley/decisions",
            ".parley/tasks",
            ".parley/handoffs",
            ".parley/proposals",
        ]);
    }
    for name in targets {
        if !stays_inside(root, &root.join(name)) {
            return Err(AppError::InvalidInput(format!(
                "`{name}` is a link that leads out of this repository, so `parley init` changed \
                 nothing. Replace the link with a regular file or folder and try again."
            )));
        }
    }
    Ok(())
}

/// Whether uninstall may change `path`; notes the files it leaves alone.
fn may_change(root: &Path, path: &Path, actions: &mut Vec<String>) -> bool {
    let inside = stays_inside(root, path);
    if !inside {
        actions.push(format!(
            "skipped {}: a link leads out of this repository",
            path.display()
        ));
    }
    inside
}

fn uninstall_managed(
    root: &Path,
    git: Option<&GitContext>,
    local_store_dir: &Path,
    shared_store: Option<&Path>,
    opts: &InitOptions,
    actions: &mut Vec<String>,
) -> Result<(), AppError> {
    for name in ["AGENTS.md", "CLAUDE.md"] {
        let path = root.join(name);
        if path.is_file() && may_change(root, &path, actions) {
            remove_marker_block(&path, opts.dry_run, actions)?;
        }
    }

    let mcp_json = root.join(".mcp.json");
    if mcp_json.is_file() && may_change(root, &mcp_json, actions) {
        remove_mcp_entry(&mcp_json, opts.dry_run, actions)?;
    }

    let claude_settings = root.join(".claude").join("settings.json");
    if claude_settings.is_file() && may_change(root, &claude_settings, actions) {
        remove_claude_hooks(&claude_settings, opts.dry_run, actions)?;
    }

    let skill_path = root
        .join(".agents")
        .join("skills")
        .join("parley")
        .join("SKILL.md");
    if skill_path.is_file() && may_change(root, &skill_path, actions) {
        if !opts.dry_run {
            let _ = std::fs::remove_file(&skill_path);
        }
        actions.push(format!("remove skill {}", skill_path.display()));
    }

    if let Some(g) = git {
        let hook_path = g.common_dir.join("hooks").join("pre-commit");
        if hook_path.is_file() {
            if let Ok(raw) = std::fs::read_to_string(&hook_path) {
                if raw.contains(HOOK_MARKER) {
                    if !opts.dry_run {
                        let _ = std::fs::remove_file(&hook_path);
                    }
                    actions.push(format!("remove managed git hook {}", hook_path.display()));
                }
            }
        }
    }

    if opts.purge {
        let durable = root.join(".parley");
        if is_users_home(root) {
            actions.push(format!("keep {} (your own settings)", durable.display()));
        } else if durable.exists() {
            if !opts.dry_run {
                let _ = std::fs::remove_dir_all(&durable);
            }
            actions.push(format!("purge durable directory {}", durable.display()));
        }
        if local_store_dir.exists() {
            if !opts.dry_run {
                let _ = std::fs::remove_dir_all(local_store_dir);
            }
            actions.push(format!("purge live store {}", local_store_dir.display()));
        }
        if let Some(shared) = shared_store {
            actions.push(format!(
                "keep shared store {} (other clones may use it)",
                shared.display()
            ));
        }
    } else if local_store_dir.exists() || git.is_some() || shared_store.is_some() {
        // The store survives, so mark it disabled; a committed `.parley/config.toml`
        // would otherwise keep auto-joining agents into a repo parley was removed from.
        if !opts.dry_run {
            remove_if_exists(&local_store_dir.join(ENABLED_MARKER))?;
            atomic_write_through_links(&local_store_dir.join(DISABLED_MARKER), b"")?;
        }
        actions.push("mark repository parley-disabled".to_string());
    }

    Ok(())
}

pub(crate) fn upsert_marker_file(
    path: &Path,
    snippet: &str,
    dry_run: bool,
    actions: &mut Vec<String>,
) -> Result<(), AppError> {
    let existing = if path.is_file() {
        std::fs::read_to_string(path)?
    } else {
        String::new()
    };

    let updated = if let (Some(start), Some(end)) =
        (existing.find(MARKER_START), existing.find(MARKER_END))
    {
        if start <= end {
            let end_idx = end + MARKER_END.len();
            format!("{}{}{}", &existing[..start], snippet, &existing[end_idx..])
        } else {
            format!("{existing}\n{snippet}\n")
        }
    } else if existing.trim().is_empty() {
        format!("{snippet}\n")
    } else {
        let sep = if existing.ends_with('\n') {
            "\n"
        } else {
            "\n\n"
        };
        format!("{existing}{sep}{snippet}\n")
    };

    if updated != existing {
        if !dry_run {
            atomic_write_through_links(path, updated.as_bytes())?;
        }
        actions.push(format!("update managed block in {}", path.display()));
    }
    Ok(())
}

pub(crate) fn remove_marker_block(
    path: &Path,
    dry_run: bool,
    actions: &mut Vec<String>,
) -> Result<(), AppError> {
    let existing = std::fs::read_to_string(path)?;
    if let (Some(start), Some(end)) = (existing.find(MARKER_START), existing.find(MARKER_END)) {
        if start <= end {
            let end_idx = end + MARKER_END.len();
            let before = existing[..start].trim_end_matches('\n');
            let after = existing[end_idx..].trim_start_matches('\n');
            let updated = match (before.is_empty(), after.is_empty()) {
                (true, true) => String::new(),
                (true, false) => format!("{after}\n"),
                (false, true) => format!("{before}\n"),
                (false, false) => format!("{before}\n\n{after}\n"),
            };
            if !dry_run {
                atomic_write_through_links(path, updated.as_bytes())?;
            }
            actions.push(format!("remove managed block from {}", path.display()));
        }
    }
    Ok(())
}

fn upsert_mcp_json(path: &Path, dry_run: bool, actions: &mut Vec<String>) -> Result<(), AppError> {
    let mut root_val: Value = if path.is_file() {
        let raw = std::fs::read_to_string(path)?;
        serde_json::from_str(&raw).map_err(|e| {
            AppError::InvalidInput(format!("failed to parse {}: {e}", path.display()))
        })?
    } else {
        json!({})
    };

    let obj = root_val.as_object_mut().ok_or_else(|| {
        AppError::InvalidInput(format!("{} must be a JSON object", path.display()))
    })?;
    let servers = obj
        .entry("mcpServers")
        .or_insert_with(|| Value::Object(Map::new()))
        .as_object_mut()
        .ok_or_else(|| AppError::InvalidInput("`mcpServers` must be an object".into()))?;

    let desired = json!({
        "command": "parley",
        "args": ["mcp"]
    });
    let needs_update = servers.get("parley") != Some(&desired);
    if needs_update {
        servers.insert("parley".to_string(), desired);
        if !dry_run {
            let out = serde_json::to_string_pretty(&root_val)
                .map_err(|e| AppError::Internal(anyhow::anyhow!(e)))?;
            atomic_write_through_links(path, format!("{out}\n").as_bytes())?;
        }
        actions.push(format!(
            "configure `parley` MCP server in {}",
            path.display()
        ));
    }
    Ok(())
}

fn remove_mcp_entry(path: &Path, dry_run: bool, actions: &mut Vec<String>) -> Result<(), AppError> {
    let raw = std::fs::read_to_string(path)?;
    let Ok(mut root_val) = serde_json::from_str::<Value>(&raw) else {
        return Ok(());
    };
    if let Some(servers) = root_val
        .get_mut("mcpServers")
        .and_then(|v| v.as_object_mut())
    {
        if servers.remove("parley").is_some() {
            if !dry_run {
                let out = serde_json::to_string_pretty(&root_val)
                    .map_err(|e| AppError::Internal(anyhow::anyhow!(e)))?;
                atomic_write_through_links(path, format!("{out}\n").as_bytes())?;
            }
            actions.push(format!("remove `parley` from {}", path.display()));
        }
    }
    Ok(())
}

fn upsert_claude_hooks(
    path: &Path,
    dry_run: bool,
    actions: &mut Vec<String>,
) -> Result<(), AppError> {
    let mut root_val: Value = if path.is_file() {
        let raw = std::fs::read_to_string(path)?;
        serde_json::from_str(&raw).map_err(|e| {
            AppError::InvalidInput(format!("failed to parse {}: {e}", path.display()))
        })?
    } else {
        json!({})
    };

    let obj = root_val.as_object_mut().ok_or_else(|| {
        AppError::InvalidInput(format!("{} must be a JSON object", path.display()))
    })?;
    let hooks = obj
        .entry("hooks")
        .or_insert_with(|| Value::Object(Map::new()))
        .as_object_mut()
        .ok_or_else(|| AppError::InvalidInput("`hooks` must be an object".into()))?;

    let mut changed = false;
    changed |= ensure_hook_entry(
        hooks,
        "SessionStart",
        None,
        "parley brief --harness claude-code --format md --no-ack",
    );
    changed |= ensure_hook_entry(
        hooks,
        "SessionEnd",
        None,
        "parley leave --harness claude-code",
    );

    if changed {
        if !dry_run {
            let out = serde_json::to_string_pretty(&root_val)
                .map_err(|e| AppError::Internal(anyhow::anyhow!(e)))?;
            atomic_write_through_links(path, format!("{out}\n").as_bytes())?;
        }
        actions.push(format!("configure Claude Code hooks in {}", path.display()));
    }
    Ok(())
}

pub(crate) fn ensure_hook_entry(
    hooks: &mut Map<String, Value>,
    event: &str,
    matcher: Option<&str>,
    command: &str,
) -> bool {
    let arr = hooks
        .entry(event)
        .or_insert_with(|| Value::Array(Vec::new()));
    let Some(list) = arr.as_array_mut() else {
        return false;
    };

    let already = list.iter().any(|entry| {
        entry
            .get("hooks")
            .and_then(|h| h.as_array())
            .is_some_and(|hs| {
                hs.iter()
                    .any(|item| item.get("command").and_then(|c| c.as_str()) == Some(command))
            })
    });
    if already {
        return false;
    }

    let mut entry = Map::new();
    if let Some(m) = matcher {
        entry.insert("matcher".to_string(), Value::String(m.to_string()));
    }
    entry.insert(
        "hooks".to_string(),
        json!([{ "type": "command", "command": command }]),
    );
    list.push(Value::Object(entry));
    true
}

pub(crate) fn remove_claude_hooks(
    path: &Path,
    dry_run: bool,
    actions: &mut Vec<String>,
) -> Result<(), AppError> {
    let raw = std::fs::read_to_string(path)?;
    let Ok(mut root_val) = serde_json::from_str::<Value>(&raw) else {
        return Ok(());
    };
    let Some(hooks) = root_val.get_mut("hooks").and_then(|v| v.as_object_mut()) else {
        return Ok(());
    };
    let mut changed = false;
    for event in [
        "SessionStart",
        "SessionEnd",
        "PreToolUse",
        "Stop",
        "Notification",
    ] {
        if let Some(arr) = hooks.get_mut(event).and_then(|v| v.as_array_mut()) {
            let before = arr.len();
            arr.retain(|entry| {
                !entry
                    .get("hooks")
                    .and_then(|h| h.as_array())
                    .is_some_and(|hs| {
                        hs.iter().any(|item| {
                            item.get("command")
                                .and_then(|c| c.as_str())
                                .is_some_and(|c| {
                                    c.starts_with("parley ")
                                        || c.contains("/parley hook ")
                                        || c.contains("\\parley hook ")
                                })
                        })
                    })
            });
            if arr.len() != before {
                changed = true;
            }
        }
    }
    if changed {
        if !dry_run {
            let out = serde_json::to_string_pretty(&root_val)
                .map_err(|e| AppError::Internal(anyhow::anyhow!(e)))?;
            atomic_write_through_links(path, format!("{out}\n").as_bytes())?;
        }
        actions.push(format!("remove Claude Code hooks from {}", path.display()));
    }
    Ok(())
}

fn install_git_hook(
    hook_path: &Path,
    dry_run: bool,
    actions: &mut Vec<String>,
) -> Result<(), AppError> {
    if hook_path.is_file() {
        let existing = std::fs::read_to_string(hook_path)?;
        if !existing.contains(HOOK_MARKER) {
            actions.push(format!(
                "skipped existing unmanaged git hook {}",
                hook_path.display()
            ));
            return Ok(());
        }
    }
    if !dry_run {
        atomic_write_through_links(hook_path, PRE_COMMIT_SCRIPT.as_bytes())?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mut perms = std::fs::metadata(hook_path)?.permissions();
            perms.set_mode(0o755);
            std::fs::set_permissions(hook_path, perms)?;
        }
    }
    actions.push(format!(
        "install git pre-commit hook {}",
        hook_path.display()
    ));
    Ok(())
}

fn ensure_gitignore_line(
    root: &Path,
    line: &str,
    dry_run: bool,
    actions: &mut Vec<String>,
) -> Result<(), AppError> {
    let path = root.join(".gitignore");
    let existing = if path.is_file() {
        std::fs::read_to_string(&path)?
    } else {
        String::new()
    };
    if gitignore_has_pattern(&existing, line) {
        return Ok(());
    }
    let updated = if existing.is_empty() {
        format!("{line}\n")
    } else if existing.ends_with('\n') {
        format!("{existing}{line}\n")
    } else {
        format!("{existing}\n{line}\n")
    };
    if !dry_run {
        atomic_write_through_links(&path, updated.as_bytes())?;
    }
    actions.push(format!("add `{line}` to {}", path.display()));
    Ok(())
}

/// Normalizes a gitignore pattern for equivalence checks: `/.parley/local/`,
/// `.parley/local/`, and `.parley/local` all refer to the same root-level entry
/// for a pattern containing a slash.
fn normalize_gitignore_pattern(p: &str) -> &str {
    p.trim().trim_start_matches('/').trim_end_matches('/')
}

fn gitignore_has_pattern(existing: &str, line: &str) -> bool {
    let want = normalize_gitignore_pattern(line);
    existing
        .lines()
        .map(normalize_gitignore_pattern)
        .any(|l| !l.is_empty() && l == want)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gitignore_pattern_variants_are_equivalent() {
        for existing in [
            "/.parley/local/\n",
            ".parley/local/\n",
            ".parley/local\n",
            "  /.parley/local  \n",
        ] {
            assert!(
                gitignore_has_pattern(existing, ".parley/local/"),
                "{existing:?} should match"
            );
        }
        assert!(!gitignore_has_pattern("/.parley/\n", ".parley/local/"));
        assert!(!gitignore_has_pattern("", ".parley/local/"));
    }

    #[test]
    fn ensure_gitignore_line_does_not_duplicate_anchored_entry() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join(".gitignore"), "target/\n/.parley/local/\n").unwrap();
        let mut actions = Vec::new();
        ensure_gitignore_line(dir.path(), ".parley/local/", false, &mut actions).unwrap();
        assert!(actions.is_empty());
        let after = std::fs::read_to_string(dir.path().join(".gitignore")).unwrap();
        assert_eq!(after, "target/\n/.parley/local/\n");
    }
}
