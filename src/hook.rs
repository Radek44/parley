use crate::brief::format_brief_markdown;
use crate::error::AppError;
use crate::git::{detect_git_context, GitContext};
use crate::init::{resolve_enablement, DISABLED_MARKER, ENABLED_MARKER};
use crate::telemetry::TelemetryRecord;
use crate::util::{estimate_tokens, normalize_repo_path};
use crate::Engine;
use std::io::{IsTerminal, Read};
use std::path::Path;

pub(crate) fn is_parley_enabled_without_creating(
    cwd: &Path,
    git: Option<&GitContext>,
    store_override: Option<&Path>,
) -> Result<(bool, bool), AppError> {
    // Fast read-only guard so uninitialized solo repos never have `.git/parley/` created.
    if store_override.is_none() && std::env::var_os("PARLEY_DIR").is_none() {
        let maybe_store = git.map(|g| g.common_dir.join("parley"));
        let has_store_dir = maybe_store.as_ref().is_some_and(|d| d.exists());
        let has_local_cfg = git
            .map(|g| g.repo_root.join(".parley").join("config.toml").is_file())
            .unwrap_or_else(|| cwd.join(".parley").join("config.toml").is_file());
        if !has_store_dir && !has_local_cfg {
            return Ok((false, false));
        }
        if let Some(ref sd) = maybe_store {
            if sd.join(DISABLED_MARKER).exists() {
                return Ok((false, sd.join("state.db").is_file()));
            }
            let enabled = sd.join(ENABLED_MARKER).exists() || has_local_cfg;
            return Ok((enabled, sd.join("state.db").is_file()));
        }
    }

    let enablement = resolve_enablement(cwd, git, store_override)?;
    let has_db = Path::new(&enablement.store_dir).join("state.db").is_file();
    Ok((enablement.enabled, has_db))
}

/// Silent-when-solo SessionStart hook: emits Markdown brief only if the repo opted in.
/// Defaults to `ack = false` so short headless runs do not consume unread peer messages.
pub fn run_hook_session_start(
    cwd: &Path,
    store_override: Option<&Path>,
    agent: Option<&str>,
    harness: Option<&str>,
    ack: bool,
) -> Result<String, AppError> {
    let git = detect_git_context(cwd);
    let (enabled, _) = is_parley_enabled_without_creating(cwd, git.as_ref(), store_override)?;
    if !enabled {
        return Ok(String::new());
    }
    let engine = Engine::open_for_cli(cwd, store_override)?;
    let (agent_id, norm_h) = engine.identity(agent, harness)?;
    let (brief, meta) = engine.brief_with_meta(
        agent,
        harness,
        None,
        None,
        None,
        None,
        Vec::new(),
        "full".to_string(),
        None,
        None,
        ack,
    )?;
    let out = format_brief_markdown(&brief);
    engine.record_telemetry(TelemetryRecord::from_brief(
        "hook",
        "hook.session_start",
        &agent_id,
        &norm_h,
        "full",
        0,
        estimate_tokens(&out),
        &meta,
    ));
    Ok(out)
}

fn extract_hook_file_from_stdin() -> Option<String> {
    if std::io::stdin().is_terminal() {
        return None;
    }
    let mut buf = String::new();
    if std::io::stdin().read_to_string(&mut buf).is_err() || buf.trim().is_empty() {
        return None;
    }
    let Ok(val) = serde_json::from_str::<serde_json::Value>(&buf) else {
        return None;
    };
    val.pointer("/tool_input/file_path")
        .or_else(|| val.pointer("/tool_input/path"))
        .or_else(|| val.get("file_path"))
        .or_else(|| val.get("path"))
        .and_then(|v| v.as_str())
        .map(str::to_string)
}

/// Silent-when-solo PreEdit hook: checks active exclusive conflicts before editing a file.
pub fn run_hook_pre_edit(
    cwd: &Path,
    store_override: Option<&Path>,
    agent: Option<&str>,
    harness: Option<&str>,
    file: Option<&str>,
    block: bool,
) -> Result<String, AppError> {
    let git = detect_git_context(cwd);
    let (enabled, has_db) = is_parley_enabled_without_creating(cwd, git.as_ref(), store_override)?;
    if !enabled && !has_db {
        return Ok(String::new());
    }
    let target = file
        .map(str::to_string)
        .or_else(extract_hook_file_from_stdin);
    let Some(raw_path) = target else {
        return Ok(String::new());
    };
    let repo_root = git.as_ref().map(|g| g.repo_root.as_path());
    let Ok(rel_path) = normalize_repo_path(&raw_path, repo_root) else {
        return Ok(String::new());
    };

    let engine = Engine::open_for_cli(cwd, store_override)?;
    let (agent_id, norm_h) = engine.identity(agent, harness)?;
    let upgrade_warn = engine
        .store
        .upgrade_notice_for_current_build()
        .ok()
        .flatten();
    let res = match engine.claim(
        agent,
        harness,
        vec![rel_path],
        "exclusive".to_string(),
        None,
        None,
        false,
        block,
        true,
    ) {
        Ok(r) => r,
        Err(err @ AppError::StrictConflict { .. }) => {
            let cnt = if let AppError::StrictConflict { ref conflicts, .. } = err {
                conflicts.len().max(1)
            } else {
                1
            };
            engine.record_telemetry(
                TelemetryRecord::simple(
                    "hook",
                    "hook.pre_edit",
                    Some(&agent_id),
                    Some(&norm_h),
                    0,
                    estimate_tokens(&err.to_string()),
                    "blocked",
                )
                .with_signal("conflicts_detected", cnt),
            );
            return Err(err);
        }
        Err(err) => return Err(err),
    };
    if res.conflicts.is_empty() {
        engine.record_telemetry(
            TelemetryRecord::simple(
                "hook",
                "hook.pre_edit",
                Some(&agent_id),
                Some(&norm_h),
                0,
                0,
                "silent",
            )
            .with_signal("silent_hook_checks", 1),
        );
        return Ok(upgrade_warn
            .map(|w| format!("PARLEY UPGRADE: {w}\n"))
            .unwrap_or_default());
    }
    let owners: Vec<String> = res
        .conflicts
        .iter()
        .map(|c| {
            format!(
                "{} ({}): `{}`",
                c.owner,
                c.owner_status,
                c.overlapping_globs.join(", ")
            )
        })
        .collect();
    let mut out = format!(
        "PARLEY CONFLICT: active exclusive claim(s) overlap this file — {}\n",
        owners.join("; ")
    );
    if let Some(w) = upgrade_warn {
        out.push_str(&format!("PARLEY UPGRADE: {w}\n"));
    }
    engine.record_telemetry(
        TelemetryRecord::simple(
            "hook",
            "hook.pre_edit",
            Some(&agent_id),
            Some(&norm_h),
            0,
            estimate_tokens(&out),
            "warning",
        )
        .with_signal("conflicts_detected", res.conflicts.len()),
    );
    Ok(out)
}

/// Silent-when-solo Stop hook: surfaces unread direct messages, incoming requests, or unvoted proposals.
pub fn run_hook_stop(
    cwd: &Path,
    store_override: Option<&Path>,
    agent: Option<&str>,
    harness: Option<&str>,
) -> Result<String, AppError> {
    let git = detect_git_context(cwd);
    let (enabled, has_db) = is_parley_enabled_without_creating(cwd, git.as_ref(), store_override)?;
    if !enabled || !has_db {
        return Ok(String::new());
    }
    let engine = Engine::open_for_cli(cwd, store_override)?;
    let (agent_id, norm_h) = engine.identity(agent, harness)?;
    let upgrade_warn = engine
        .store
        .upgrade_notice_for_current_build()
        .ok()
        .flatten();
    match engine.inbox_hint(agent, harness)? {
        Some(hint) => {
            let mut out = format!("PARLEY INBOX: {hint}\n");
            if let Some(w) = upgrade_warn {
                out.push_str(&format!("PARLEY UPGRADE: {w}\n"));
            }
            engine.record_telemetry(
                TelemetryRecord::simple(
                    "hook",
                    "hook.stop",
                    Some(&agent_id),
                    Some(&norm_h),
                    0,
                    estimate_tokens(&out),
                    "ok",
                )
                .with_signal("stop_inbox_catches", 1),
            );
            Ok(out)
        }
        None => {
            engine.record_telemetry(
                TelemetryRecord::simple(
                    "hook",
                    "hook.stop",
                    Some(&agent_id),
                    Some(&norm_h),
                    0,
                    0,
                    "silent",
                )
                .with_signal("silent_hook_checks", 1),
            );
            Ok(upgrade_warn
                .map(|w| format!("PARLEY UPGRADE: {w}\n"))
                .unwrap_or_default())
        }
    }
}

/// Silent-when-solo SessionEnd hook: releases active session cleanly without touching unenabled repos.
pub fn run_hook_session_end(
    cwd: &Path,
    store_override: Option<&Path>,
    agent: Option<&str>,
    harness: Option<&str>,
) -> Result<String, AppError> {
    let git = detect_git_context(cwd);
    let (enabled, has_db) = is_parley_enabled_without_creating(cwd, git.as_ref(), store_override)?;
    if !enabled || !has_db {
        return Ok(String::new());
    }
    let engine = Engine::open_for_cli(cwd, store_override)?;
    let (agent_id, norm_h) = engine.identity(agent, harness)?;
    let is_live = engine
        .store
        .list_sessions(false)?
        .iter()
        .any(|s| s.agent_id == agent_id);
    if is_live {
        let _ = engine.leave(agent, harness, None)?;
        engine.record_telemetry(TelemetryRecord::simple(
            "hook",
            "hook.session_end",
            Some(&agent_id),
            Some(&norm_h),
            0,
            0,
            "ok",
        ));
    }
    Ok(String::new())
}
