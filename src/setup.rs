use crate::error::AppError;
use crate::store::resolve_home_dir;
use crate::util::atomic_write_through_links;
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use std::path::{Path, PathBuf};
use toml_edit::{Array, DocumentMut, Item, Table};

const GLOBAL_SKILL_MD: &str = r#"---
name: parley
description: Coordinate work across independent agents (Claude Code, Codex, Antigravity, Cursor) using shared claims, pinned invariants, proposals, threaded messages, and handoffs.
---

# `parley` Cross-Harness Coordination

When working inside any multi-agent repository or git worktree:

1. **Session Start / Post-Compaction**: Call `parley_brief` (passing `workspace: "<repo_or_worktree_path>"` when using a global MCP server, or run `parley brief --format md`) before scanning files or making edits. Pass `model` when known, and `parent_agent_id` for delegated sub-agents.
   - **Pin CLI Identity Once Per Shell**: Run `eval "$(parley whoami --export)"` (or set `PARLEY_AGENT_ID` / `PARLEY_HARNESS`) so later CLI commands do not split across `other-*` and `<harness>-*` identities.
2. **Before Editing or Exclusive Gates**: Acquire a claim via `parley_claim` (supports paths/globs, `lane:<slug>`, and `resource:<slug>`). Respect active exclusive conflicts and `lane_warnings`.
   - **Own Namespace Needs No Claim**: Do not claim files solely inside your own namespace (e.g., `.parley/handoffs/<agent>-*` or private scratch files).
   - **Action Claims Before One-Shot Side Effects**: Before external one-shot actions (merge-queue submit, deploy, release), check conflicts with `parley claim --check action:<key>`, take a short-lease exclusive claim on `action:<key>`, or announce with `kind="intent"`.
   - **Scoped Command Locks**: Prefer `parley with-lock resource:<gate> -- <cmd...>` for serialized test/commit gates so locks always release on exit. In Codex's default sandbox, `parley` shell commands (`with-lock` too) fail until `<repo>/.git/parley` is in `writable_roots`.
   - **Shared Worktree Commits**: When sharing one working tree with peers, acquire `parley_claim` on `resource:git-commit` (or use `parley with-lock`) before staging/committing, stage only your lane's files (`git add <your-lane-files>`), and include any durable `.parley/` files you promoted.
3. **Share Truths, Requests & Consensus**:
   - Record critical live safety rules with `parley_fact` (`pinned: true`).
   - File cross-lane change requests with `parley_task` (`kind: "request"`, `scope`, `repro_cmd`).
   - Use `parley_message` (`thread_id`) + `parley_wait` (returns after at most 50 seconds, so call it again to keep waiting; also takes `watch_globs` and `on_handoff: true`), or `parley_propose` when peers disagree. Check updates via `parley_brief(mode: "delta")` + `parley wait --timeout 300` instead of polling with repeated full briefs.
4. **Wrap-Up / Handoff**: Emit a structured handoff (`parley_handoff`) and close cleanly with `parley_leave`. If work continues across turns or a remote writer is running, pause with `parley pause`, use `parley leave --keep-claims`, or pass `parley claim --held-by <id>` so claims outlive the turn.
5. **Read-Only Inspection**: Run `parley log --since <seq>` to inspect events without creating or mutating Parley state, or join with `parley join --observer` for a read-only session that cannot acquire claims.
"#;

const GLOBAL_RULE_SNIPPET: &str = r#"<!-- parley:start -->
## Multi-Agent Coordination (`parley`)
- If `parley` MCP instructions announce peers/coordinated repos, you see `.parley/`, or you work across repos: call `parley_discover` / `parley_brief` before reading or editing, claim files/lanes via `parley_claim`, and finish with `parley_handoff` + `parley_leave`.
- In solo uncoordinated repos with no peers or `.parley/` state, proceed normally without invoking `parley`.
<!-- parley:end -->"#;

const CURSOR_RULE_CONTENT: &str = r#"---
description: Parley multi-agent coordination
alwaysApply: true
---

<!-- parley:start -->
## Multi-Agent Coordination (`parley`)
- If `parley` MCP instructions announce peers/coordinated repos, you see `.parley/`, or you work across repos: call `parley_discover` / `parley_brief` before reading or editing, claim files/lanes via `parley_claim`, and finish with `parley_handoff` + `parley_leave`.
- In solo uncoordinated repos with no peers or `.parley/` state, proceed normally without invoking `parley`.
<!-- parley:end -->
"#;

#[derive(Debug, Clone)]
pub struct SetupOptions {
    pub claude: bool,
    pub codex: bool,
    pub antigravity: bool,
    pub cursor: bool,
    pub dry_run: bool,
    pub uninstall: bool,
    pub no_install_bin: bool,
    pub no_global_rules: bool,
    pub no_global_hooks: bool,
    pub hooks_only: bool,
    pub home_override: Option<PathBuf>,
    pub bin_path_override: Option<PathBuf>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SetupReport {
    pub dry_run: bool,
    pub uninstall: bool,
    pub bin_path: String,
    pub targets: Vec<String>,
    pub actions: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HarnessStatus {
    pub harness: String,
    pub detected: bool,
    pub mcp_configured: bool,
    pub skill_installed: bool,
    pub global_rule_installed: bool,
    pub global_hooks_configured: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hooks_status: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub missing_hooks: Vec<String>,
    pub config_path: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub skill_path: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GlobalDoctorReport {
    pub ok: bool,
    pub home_dir: String,
    pub bin_path: String,
    pub bin_installed: bool,
    pub harnesses: Vec<HarnessStatus>,
}

fn select_targets(home: &Path, opts: &SetupOptions) -> Vec<&'static str> {
    if opts.hooks_only && !opts.claude && !opts.codex && !opts.antigravity && !opts.cursor {
        return vec!["claude"];
    }
    if opts.claude || opts.codex || opts.antigravity || opts.cursor {
        let mut t = Vec::new();
        if opts.antigravity {
            t.push("antigravity");
        }
        if opts.codex {
            t.push("codex");
        }
        if opts.claude {
            t.push("claude");
        }
        if opts.cursor {
            t.push("cursor");
        }
        return t;
    }

    let mut detected = Vec::new();
    if home.join(".gemini").is_dir() {
        detected.push("antigravity");
    }
    if home.join(".codex").is_dir() {
        detected.push("codex");
    }
    if home.join(".claude").is_dir() || home.join(".claude.json").is_file() {
        detected.push("claude");
    }
    if home.join(".cursor").is_dir() {
        detected.push("cursor");
    }

    if detected.is_empty() {
        vec!["antigravity", "codex", "claude"]
    } else {
        detected
    }
}

fn resolve_and_install_bin(
    home: &Path,
    opts: &SetupOptions,
    actions: &mut Vec<String>,
) -> Result<String, AppError> {
    if let Some(ref p) = opts.bin_path_override {
        return Ok(p.to_string_lossy().into_owned());
    }

    let local_bin = home.join(".local").join("bin").join("parley");
    let current_exe = std::env::current_exe().ok();

    if opts.hooks_only {
        let chosen = if local_bin.is_file() {
            local_bin.to_string_lossy().into_owned()
        } else {
            current_exe
                .map(|p| p.to_string_lossy().into_owned())
                .unwrap_or_else(|| "parley".to_string())
        };
        return Ok(chosen);
    }

    if opts.no_install_bin {
        let chosen = current_exe
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_else(|| "parley".to_string());
        return Ok(chosen);
    }

    if !opts.uninstall {
        if let Some(ref src) = current_exe {
            let src_canon = std::fs::canonicalize(src).unwrap_or_else(|_| src.clone());
            let dst_canon = std::fs::canonicalize(&local_bin).unwrap_or_else(|_| local_bin.clone());
            if src_canon != dst_canon {
                if !opts.dry_run {
                    if let Some(parent) = local_bin.parent() {
                        std::fs::create_dir_all(parent)?;
                        // Install via a sibling temp file + atomic rename so macOS arm64 gets a fresh
                        // vnode (avoiding stale code-signature SIGKILL) and running processes aren't disrupted.
                        let tmp_bin = parent.join(format!(".parley.tmp.{}", std::process::id()));
                        let install_res = (|| -> Result<(), AppError> {
                            std::fs::copy(src, &tmp_bin)?;
                            #[cfg(unix)]
                            {
                                use std::os::unix::fs::PermissionsExt;
                                let mut perms = std::fs::metadata(&tmp_bin)?.permissions();
                                perms.set_mode(0o755);
                                std::fs::set_permissions(&tmp_bin, perms)?;
                            }
                            std::fs::rename(&tmp_bin, &local_bin)?;
                            Ok(())
                        })();
                        if let Err(err) = install_res {
                            let _ = std::fs::remove_file(&tmp_bin);
                            return Err(err);
                        }
                    } else {
                        std::fs::copy(src, &local_bin)?;
                    }
                }
                actions.push(format!(
                    "install binary {} -> {}",
                    src.display(),
                    local_bin.display()
                ));
            }
        }
    }

    Ok(local_bin.to_string_lossy().into_owned())
}

pub fn run_setup(opts: &SetupOptions) -> Result<SetupReport, AppError> {
    let home = resolve_home_dir(opts.home_override.as_deref())
        .ok_or_else(|| AppError::InvalidInput("could not resolve HOME directory".into()))?;

    let targets = select_targets(&home, opts);
    let mut actions = Vec::new();
    let bin_path = resolve_and_install_bin(&home, opts, &mut actions)?;

    for target in &targets {
        if opts.hooks_only {
            if *target == "claude" {
                let settings_path = home.join(".claude").join("settings.json");
                if opts.uninstall {
                    if settings_path.is_file() {
                        crate::init::remove_claude_hooks(
                            &settings_path,
                            opts.dry_run,
                            &mut actions,
                        )?;
                    }
                } else {
                    upsert_global_claude_hooks(
                        &settings_path,
                        &bin_path,
                        opts.dry_run,
                        &mut actions,
                    )?;
                }
            }
            continue;
        }
        match *target {
            "antigravity" => {
                let mcp_path = home.join(".gemini").join("config").join("mcp_config.json");
                let skill_path = home
                    .join(".gemini")
                    .join("config")
                    .join("skills")
                    .join("parley")
                    .join("SKILL.md");
                let rule_path = home.join(".gemini").join("GEMINI.md");
                if opts.uninstall {
                    remove_json_mcp_server(&mcp_path, "parley", opts.dry_run, &mut actions)?;
                    remove_file_if_exists(&skill_path, opts.dry_run, &mut actions)?;
                    if rule_path.is_file() {
                        crate::init::remove_marker_block(&rule_path, opts.dry_run, &mut actions)?;
                    }
                } else {
                    upsert_json_mcp_server(
                        &mcp_path,
                        "parley",
                        &bin_path,
                        &["mcp", "--harness", "antigravity"],
                        opts.dry_run,
                        &mut actions,
                    )?;
                    upsert_skill_file(&skill_path, opts.dry_run, &mut actions)?;
                    if !opts.no_global_rules {
                        crate::init::upsert_marker_file(
                            &rule_path,
                            GLOBAL_RULE_SNIPPET,
                            opts.dry_run,
                            &mut actions,
                        )?;
                    }
                }
            }
            "codex" => {
                let toml_path = home.join(".codex").join("config.toml");
                let skill_path = home
                    .join(".agents")
                    .join("skills")
                    .join("parley")
                    .join("SKILL.md");
                let rule_path = home.join(".codex").join("AGENTS.md");
                if opts.uninstall {
                    remove_codex_mcp_server(&toml_path, opts.dry_run, &mut actions)?;
                    remove_file_if_exists(&skill_path, opts.dry_run, &mut actions)?;
                    if rule_path.is_file() {
                        crate::init::remove_marker_block(&rule_path, opts.dry_run, &mut actions)?;
                    }
                } else {
                    upsert_codex_mcp_server(&toml_path, &bin_path, opts.dry_run, &mut actions)?;
                    upsert_skill_file(&skill_path, opts.dry_run, &mut actions)?;
                    if !opts.no_global_rules {
                        crate::init::upsert_marker_file(
                            &rule_path,
                            GLOBAL_RULE_SNIPPET,
                            opts.dry_run,
                            &mut actions,
                        )?;
                    }
                }
            }
            "claude" => {
                let mcp_path = home.join(".claude.json");
                let skill_path = home
                    .join(".claude")
                    .join("skills")
                    .join("parley")
                    .join("SKILL.md");
                let rule_path = home.join(".claude").join("CLAUDE.md");
                let settings_path = home.join(".claude").join("settings.json");
                if opts.uninstall {
                    remove_json_mcp_server(&mcp_path, "parley", opts.dry_run, &mut actions)?;
                    remove_file_if_exists(&skill_path, opts.dry_run, &mut actions)?;
                    if rule_path.is_file() {
                        crate::init::remove_marker_block(&rule_path, opts.dry_run, &mut actions)?;
                    }
                    if settings_path.is_file() {
                        crate::init::remove_claude_hooks(
                            &settings_path,
                            opts.dry_run,
                            &mut actions,
                        )?;
                    }
                } else {
                    upsert_json_mcp_server(
                        &mcp_path,
                        "parley",
                        &bin_path,
                        &["mcp", "--harness", "claude-code"],
                        opts.dry_run,
                        &mut actions,
                    )?;
                    upsert_skill_file(&skill_path, opts.dry_run, &mut actions)?;
                    if !opts.no_global_rules {
                        crate::init::upsert_marker_file(
                            &rule_path,
                            GLOBAL_RULE_SNIPPET,
                            opts.dry_run,
                            &mut actions,
                        )?;
                    }
                    if !opts.no_global_hooks {
                        upsert_global_claude_hooks(
                            &settings_path,
                            &bin_path,
                            opts.dry_run,
                            &mut actions,
                        )?;
                    }
                }
            }
            "cursor" => {
                let mcp_path = home.join(".cursor").join("mcp.json");
                let rule_path = home.join(".cursor").join("rules").join("parley.mdc");
                if opts.uninstall {
                    remove_json_mcp_server(&mcp_path, "parley", opts.dry_run, &mut actions)?;
                    remove_file_if_exists(&rule_path, opts.dry_run, &mut actions)?;
                } else {
                    upsert_json_mcp_server(
                        &mcp_path,
                        "parley",
                        &bin_path,
                        &["mcp", "--harness", "cursor"],
                        opts.dry_run,
                        &mut actions,
                    )?;
                    if !opts.no_global_rules {
                        upsert_cursor_rule(&rule_path, opts.dry_run, &mut actions)?;
                    }
                }
            }
            _ => {}
        }
    }

    Ok(SetupReport {
        dry_run: opts.dry_run,
        uninstall: opts.uninstall,
        bin_path,
        targets: targets.into_iter().map(str::to_string).collect(),
        actions,
    })
}

pub fn run_global_doctor(home_override: Option<&Path>) -> Result<GlobalDoctorReport, AppError> {
    let home = resolve_home_dir(home_override)
        .ok_or_else(|| AppError::InvalidInput("could not resolve HOME directory".into()))?;
    let bin_path = home.join(".local").join("bin").join("parley");
    let bin_installed = bin_path.is_file();

    let agy_mcp = home.join(".gemini").join("config").join("mcp_config.json");
    let agy_skill = home
        .join(".gemini")
        .join("config")
        .join("skills")
        .join("parley")
        .join("SKILL.md");
    let agy_rule = home.join(".gemini").join("GEMINI.md");

    let codex_toml = home.join(".codex").join("config.toml");
    let codex_skill = home
        .join(".agents")
        .join("skills")
        .join("parley")
        .join("SKILL.md");
    let codex_rule = home.join(".codex").join("AGENTS.md");

    let claude_json = home.join(".claude.json");
    let claude_skill = home
        .join(".claude")
        .join("skills")
        .join("parley")
        .join("SKILL.md");
    let claude_rule = home.join(".claude").join("CLAUDE.md");
    let claude_settings = home.join(".claude").join("settings.json");

    let cursor_json = home.join(".cursor").join("mcp.json");
    let cursor_rule = home.join(".cursor").join("rules").join("parley.mdc");

    let (claude_hooks_status, claude_missing_hooks) = inspect_claude_parley_hooks(&claude_settings);
    let claude_hooks_ok = claude_hooks_status == "configured";

    let harnesses = vec![
        HarnessStatus {
            harness: "antigravity".to_string(),
            detected: home.join(".gemini").is_dir(),
            mcp_configured: json_has_mcp_server(&agy_mcp, "parley"),
            skill_installed: agy_skill.is_file(),
            global_rule_installed: file_contains_marker(&agy_rule),
            global_hooks_configured: false,
            hooks_status: None,
            missing_hooks: Vec::new(),
            config_path: agy_mcp.to_string_lossy().into_owned(),
            skill_path: Some(agy_skill.to_string_lossy().into_owned()),
        },
        HarnessStatus {
            harness: "codex".to_string(),
            detected: home.join(".codex").is_dir(),
            mcp_configured: toml_has_codex_mcp(&codex_toml),
            skill_installed: codex_skill.is_file(),
            global_rule_installed: file_contains_marker(&codex_rule),
            global_hooks_configured: false,
            hooks_status: None,
            missing_hooks: Vec::new(),
            config_path: codex_toml.to_string_lossy().into_owned(),
            skill_path: Some(codex_skill.to_string_lossy().into_owned()),
        },
        HarnessStatus {
            harness: "claude-code".to_string(),
            detected: home.join(".claude").is_dir() || claude_json.is_file(),
            mcp_configured: json_has_mcp_server(&claude_json, "parley"),
            skill_installed: claude_skill.is_file(),
            global_rule_installed: file_contains_marker(&claude_rule),
            global_hooks_configured: claude_hooks_ok,
            hooks_status: Some(claude_hooks_status),
            missing_hooks: claude_missing_hooks,
            config_path: claude_json.to_string_lossy().into_owned(),
            skill_path: Some(claude_skill.to_string_lossy().into_owned()),
        },
        HarnessStatus {
            harness: "cursor".to_string(),
            detected: home.join(".cursor").is_dir(),
            mcp_configured: json_has_mcp_server(&cursor_json, "parley"),
            skill_installed: false,
            global_rule_installed: cursor_rule.is_file(),
            global_hooks_configured: false,
            hooks_status: None,
            missing_hooks: Vec::new(),
            config_path: cursor_json.to_string_lossy().into_owned(),
            skill_path: None,
        },
    ];

    let any_configured = harnesses.iter().any(|h| h.mcp_configured);
    Ok(GlobalDoctorReport {
        ok: bin_installed || any_configured,
        home_dir: home.to_string_lossy().into_owned(),
        bin_path: bin_path.to_string_lossy().into_owned(),
        bin_installed,
        harnesses,
    })
}

fn json_has_mcp_server(path: &Path, server_name: &str) -> bool {
    let Ok(raw) = std::fs::read_to_string(path) else {
        return false;
    };
    let Ok(val) = serde_json::from_str::<Value>(&raw) else {
        return false;
    };
    val.get("mcpServers")
        .and_then(|s| s.get(server_name))
        .is_some_and(|v| v.is_object())
}

fn toml_has_codex_mcp(path: &Path) -> bool {
    let Ok(raw) = std::fs::read_to_string(path) else {
        return false;
    };
    let Ok(doc) = raw.parse::<DocumentMut>() else {
        return false;
    };
    doc.get("mcp_servers")
        .and_then(|m| m.get("parley"))
        .is_some()
}

fn upsert_json_mcp_server(
    path: &Path,
    server_name: &str,
    command: &str,
    args: &[&str],
    dry_run: bool,
    actions: &mut Vec<String>,
) -> Result<(), AppError> {
    let mut root_val: Value = if path.is_file() {
        let raw = std::fs::read_to_string(path)?;
        if raw.trim().is_empty() {
            json!({})
        } else {
            serde_json::from_str(&raw).map_err(|e| {
                AppError::InvalidInput(format!("failed to parse {}: {e}", path.display()))
            })?
        }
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
        .ok_or_else(|| AppError::InvalidInput("`mcpServers` must be a JSON object".into()))?;

    let desired = json!({
        "command": command,
        "args": args
    });
    if servers.get(server_name) != Some(&desired) {
        servers.insert(server_name.to_string(), desired);
        if !dry_run {
            let out = serde_json::to_string_pretty(&root_val)
                .map_err(|e| AppError::Internal(anyhow::anyhow!(e)))?;
            atomic_write_through_links(path, format!("{out}\n").as_bytes())?;
        }
        actions.push(format!(
            "configure `{server_name}` MCP in {}",
            path.display()
        ));
    }
    Ok(())
}

fn remove_json_mcp_server(
    path: &Path,
    server_name: &str,
    dry_run: bool,
    actions: &mut Vec<String>,
) -> Result<(), AppError> {
    if !path.is_file() {
        return Ok(());
    }
    let raw = std::fs::read_to_string(path)?;
    let Ok(mut root_val) = serde_json::from_str::<Value>(&raw) else {
        return Ok(());
    };
    if let Some(servers) = root_val
        .get_mut("mcpServers")
        .and_then(|v| v.as_object_mut())
    {
        if servers.remove(server_name).is_some() {
            if !dry_run {
                let out = serde_json::to_string_pretty(&root_val)
                    .map_err(|e| AppError::Internal(anyhow::anyhow!(e)))?;
                atomic_write_through_links(path, format!("{out}\n").as_bytes())?;
            }
            actions.push(format!(
                "remove `{server_name}` MCP from {}",
                path.display()
            ));
        }
    }
    Ok(())
}

fn upsert_codex_mcp_server(
    path: &Path,
    command: &str,
    dry_run: bool,
    actions: &mut Vec<String>,
) -> Result<(), AppError> {
    let existing = if path.is_file() {
        std::fs::read_to_string(path)?
    } else {
        String::new()
    };

    let mut doc: DocumentMut = existing
        .parse::<DocumentMut>()
        .map_err(|e| AppError::InvalidInput(format!("failed to parse {}: {e}", path.display())))?;

    if !doc.contains_table("mcp_servers") {
        let mut tbl = Table::new();
        tbl.set_implicit(true);
        doc["mcp_servers"] = Item::Table(tbl);
    }
    let mcp_servers = doc["mcp_servers"].as_table_mut().ok_or_else(|| {
        AppError::InvalidInput(format!(
            "`mcp_servers` in {} must be a table",
            path.display()
        ))
    })?;

    let mut parley_tbl = Table::new();
    parley_tbl["command"] = toml_edit::value(command);
    let mut arr = Array::new();
    arr.push("mcp");
    arr.push("--harness");
    arr.push("codex");
    parley_tbl["args"] = toml_edit::value(arr);

    mcp_servers.insert("parley", Item::Table(parley_tbl));
    let updated = doc.to_string();
    if updated != existing {
        if !dry_run {
            atomic_write_through_links(path, updated.as_bytes())?;
        }
        actions.push(format!("configure `parley` MCP in {}", path.display()));
    }
    Ok(())
}

fn remove_codex_mcp_server(
    path: &Path,
    dry_run: bool,
    actions: &mut Vec<String>,
) -> Result<(), AppError> {
    if !path.is_file() {
        return Ok(());
    }
    let existing = std::fs::read_to_string(path)?;
    let Ok(mut doc) = existing.parse::<DocumentMut>() else {
        return Ok(());
    };
    if let Some(mcp_servers) = doc.get_mut("mcp_servers").and_then(|v| v.as_table_mut()) {
        if mcp_servers.remove("parley").is_some() {
            if !dry_run {
                atomic_write_through_links(path, doc.to_string().as_bytes())?;
            }
            actions.push(format!("remove `parley` MCP from {}", path.display()));
        }
    }
    Ok(())
}

fn upsert_skill_file(
    path: &Path,
    dry_run: bool,
    actions: &mut Vec<String>,
) -> Result<(), AppError> {
    let existing = std::fs::read_to_string(path).ok();
    if existing.as_deref() != Some(GLOBAL_SKILL_MD) {
        if !dry_run {
            atomic_write_through_links(path, GLOBAL_SKILL_MD.as_bytes())?;
        }
        actions.push(format!("install global skill {}", path.display()));
    }
    Ok(())
}

fn remove_file_if_exists(
    path: &Path,
    dry_run: bool,
    actions: &mut Vec<String>,
) -> Result<(), AppError> {
    if path.is_file() {
        if !dry_run {
            let _ = std::fs::remove_file(path);
        }
        actions.push(format!("remove {}", path.display()));
    }
    Ok(())
}

fn file_contains_marker(path: &Path) -> bool {
    std::fs::read_to_string(path)
        .map(|s| s.contains("<!-- parley:start -->"))
        .unwrap_or(false)
}

pub const EXPECTED_CLAUDE_HOOK_EVENTS: [&str; 5] = [
    "SessionStart",
    "PreToolUse",
    "Notification",
    "Stop",
    "SessionEnd",
];

fn event_has_parley_hook(hooks: &Map<String, Value>, event: &str) -> bool {
    hooks
        .get(event)
        .and_then(|v| v.as_array())
        .is_some_and(|arr| {
            arr.iter().any(|entry| {
                entry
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
            })
        })
}

pub fn inspect_claude_parley_hooks(path: &Path) -> (String, Vec<String>) {
    let all_missing = || {
        EXPECTED_CLAUDE_HOOK_EVENTS
            .iter()
            .map(|e| (*e).to_string())
            .collect::<Vec<_>>()
    };
    let Ok(raw) = std::fs::read_to_string(path) else {
        return ("missing".to_string(), all_missing());
    };
    let Ok(val) = serde_json::from_str::<Value>(&raw) else {
        return ("missing".to_string(), all_missing());
    };
    let Some(hooks) = val.get("hooks").and_then(|v| v.as_object()) else {
        return ("missing".to_string(), all_missing());
    };
    let mut present = 0usize;
    let mut missing = Vec::new();
    for event in EXPECTED_CLAUDE_HOOK_EVENTS {
        if event_has_parley_hook(hooks, event) {
            present += 1;
        } else {
            missing.push(event.to_string());
        }
    }
    let status = if missing.is_empty() {
        "configured"
    } else if present > 0 {
        "partial"
    } else {
        "missing"
    };
    (status.to_string(), missing)
}

/// True when the user-level Claude Code settings carry every parley hook.
pub fn global_claude_hooks_configured(home_override: Option<&Path>) -> bool {
    resolve_home_dir(home_override).is_some_and(|home| {
        inspect_claude_parley_hooks(&home.join(".claude").join("settings.json")).0 == "configured"
    })
}

pub fn global_claude_missing_hooks(home_override: Option<&Path>) -> Option<(String, Vec<String>)> {
    let home = resolve_home_dir(home_override)?;
    let claude_detected = home.join(".claude").is_dir() || home.join(".claude.json").is_file();
    if !claude_detected {
        return None;
    }
    let settings = home.join(".claude").join("settings.json");
    let (status, missing) = inspect_claude_parley_hooks(&settings);
    if status == "configured" {
        None
    } else {
        Some((status, missing))
    }
}

fn upsert_cursor_rule(
    path: &Path,
    dry_run: bool,
    actions: &mut Vec<String>,
) -> Result<(), AppError> {
    let existing = std::fs::read_to_string(path).ok();
    if existing.as_deref() != Some(CURSOR_RULE_CONTENT) {
        if !dry_run {
            atomic_write_through_links(path, CURSOR_RULE_CONTENT.as_bytes())?;
        }
        actions.push(format!("install global rule {}", path.display()));
    }
    Ok(())
}

fn upsert_global_claude_hooks(
    path: &Path,
    bin_path: &str,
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
    changed |= crate::init::ensure_hook_entry(
        hooks,
        "SessionStart",
        None,
        &format!("{bin_path} hook session-start --harness claude-code"),
    );
    changed |= crate::init::ensure_hook_entry(
        hooks,
        "PreToolUse",
        Some("Edit|Write|MultiEdit"),
        &format!("{bin_path} hook pre-edit --harness claude-code"),
    );
    changed |= crate::init::ensure_hook_entry(
        hooks,
        "PreToolUse",
        Some("Bash|mcp__.*"),
        &format!("{bin_path} hook pre-tool --harness claude-code"),
    );
    changed |= crate::init::ensure_hook_entry(
        hooks,
        "Stop",
        None,
        &format!("{bin_path} hook stop --harness claude-code"),
    );
    changed |= crate::init::ensure_hook_entry(
        hooks,
        "SessionEnd",
        None,
        &format!("{bin_path} hook session-end --harness claude-code"),
    );
    changed |= crate::init::ensure_hook_entry(
        hooks,
        "Notification",
        Some("permission_prompt|idle_prompt"),
        &format!("{bin_path} hook notification --harness claude-code"),
    );

    if changed {
        if !dry_run {
            let out = serde_json::to_string_pretty(&root_val)
                .map_err(|e| AppError::Internal(anyhow::anyhow!(e)))?;
            atomic_write_through_links(path, format!("{out}\n").as_bytes())?;
        }
        actions.push(format!(
            "configure global Claude hooks in {}",
            path.display()
        ));
    }
    Ok(())
}
