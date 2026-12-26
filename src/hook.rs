use crate::brief::format_brief_markdown;
use crate::config::Config;
use crate::error::AppError;
use crate::git::{detect_git_context, GitContext};
use crate::init::{resolve_enablement, DISABLED_MARKER, ENABLED_MARKER};
use crate::store::resolve_existing_store_dir;
use crate::telemetry::TelemetryRecord;
use crate::util::{estimate_tokens, normalize_repo_path, now_utc, parse_ts};
use crate::Engine;
use serde_json::{json, Map, Value};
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
            let has_db = sd.join("state.db").is_file()
                || (enabled && {
                    let root = git.map_or(cwd, |g| &g.repo_root);
                    let cfg = Config::load(root, git).unwrap_or_default();
                    resolve_existing_store_dir(None, cwd, git, &cfg, None).is_some()
                });
            return Ok((enabled, has_db));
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
        None,
    )?;
    let mut out = format_brief_markdown(&brief);
    // On stdout because Claude Code doesn't show stderr of a hook that succeeds.
    for warning in &engine.config.warnings {
        out.push_str(&format!("\n_parley warning: {warning}_\n"));
    }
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

/// What the harness sent on stdin. Claude Code sends one JSON object per hook call; a manual
/// `parley hook ...` run sends nothing, and then every field is empty.
#[derive(Debug, Default, Clone)]
pub struct HookInput {
    /// `hook_event_name`, e.g. `PreToolUse` or `Stop`.
    pub event: Option<String>,
    pub tool_name: Option<String>,
    /// `tool_input.command` of a shell tool call.
    pub command: Option<String>,
    /// File targeted by an edit tool call.
    pub file_path: Option<String>,
    /// True when the agent is already continuing because a Stop hook asked it to.
    pub stop_hook_active: bool,
}

impl HookInput {
    /// Reads and parses stdin unless it is a terminal. Never fails: bad input is empty input.
    pub fn from_stdin() -> Self {
        if std::io::stdin().is_terminal() {
            return Self::default();
        }
        let mut buf = String::new();
        if std::io::stdin().read_to_string(&mut buf).is_err() {
            return Self::default();
        }
        Self::parse(&buf)
    }

    pub fn parse(raw: &str) -> Self {
        let Ok(val) = serde_json::from_str::<Value>(raw.trim()) else {
            return Self::default();
        };
        let text = |v: Option<&Value>| v.and_then(Value::as_str).map(str::to_string);
        Self {
            event: text(val.get("hook_event_name")),
            tool_name: text(val.get("tool_name")),
            command: text(val.pointer("/tool_input/command")),
            file_path: text(
                val.pointer("/tool_input/file_path")
                    .or_else(|| val.pointer("/tool_input/path"))
                    .or_else(|| val.get("file_path"))
                    .or_else(|| val.get("path")),
            ),
            stop_hook_active: val
                .get("stop_hook_active")
                .and_then(Value::as_bool)
                .unwrap_or(false),
        }
    }

    /// True when the payload is a Claude Code hook call for `event`. Only then is the reply a
    /// JSON envelope: Claude Code drops plain stdout from `PreToolUse` and `Stop` hooks.
    fn is_event(&self, event: &str) -> bool {
        self.event.as_deref() == Some(event)
    }

    /// True when the tool call being checked is parley itself (an MCP tool of a parley server,
    /// or the `parley` CLI in a shell). Its own result already carries what an alert would say.
    fn is_parley_call(&self) -> bool {
        let Some(tool) = self.tool_name.as_deref() else {
            return false;
        };
        if let Some(rest) = tool.strip_prefix("mcp__") {
            return rest
                .rsplit("__")
                .next()
                .is_some_and(|name| name.starts_with("parley_"));
        }
        self.command
            .as_deref()
            .and_then(|c| c.split_whitespace().next())
            .and_then(|first| first.rsplit('/').next())
            .is_some_and(|bin| bin == "parley")
    }
}

/// A reply in the JSON form Claude Code reads from a hook's stdout.
#[derive(Debug, Default)]
struct ClaudeReply {
    /// Added to the model's context next to the tool call (`PreToolUse`).
    context: Option<String>,
    /// Refuses the tool call and tells the model why (`PreToolUse`).
    deny: Option<String>,
    /// Keeps the agent from stopping and hands it this text (`Stop`).
    keep_going: Option<String>,
    /// Shown to the human only.
    note: Option<String>,
}

impl ClaudeReply {
    fn render(&self, event: &str) -> String {
        let mut out = Map::new();
        if let Some(reason) = &self.deny {
            out.insert(
                "hookSpecificOutput".into(),
                json!({
                    "hookEventName": event,
                    "permissionDecision": "deny",
                    "permissionDecisionReason": reason,
                }),
            );
        } else if let Some(context) = &self.context {
            out.insert(
                "hookSpecificOutput".into(),
                json!({ "hookEventName": event, "additionalContext": context }),
            );
        }
        if let Some(reason) = &self.keep_going {
            out.insert("decision".into(), json!("block"));
            out.insert("reason".into(), json!(reason));
        }
        if let Some(note) = &self.note {
            out.insert("systemMessage".into(), json!(note));
        }
        if out.is_empty() {
            String::new()
        } else {
            format!("{}\n", Value::Object(out))
        }
    }
}

const MARK_PRE_TOOL: &str = "pre_tool";
const MARK_PRE_EDIT: &str = "pre_edit";
const MARK_STOP: &str = "stop";
const MARK_STOP_NOTE: &str = "stop_note";
const MARK_UPGRADE: &str = "upgrade";
/// An unchanged edit conflict is repeated after this long, so it cannot be silenced for good.
const PRE_EDIT_REPEAT_SECS: i64 = 900;

/// True the first time `fingerprint` is seen for this agent and surface (or again once
/// `repeat_after_secs` has passed). Records it either way.
fn first_sighting(
    engine: &Engine,
    agent_id: &str,
    surface: &str,
    fingerprint: &str,
    repeat_after_secs: Option<i64>,
) -> bool {
    let seen = engine
        .store
        .hook_mark(agent_id, surface)
        .ok()
        .flatten()
        .is_some_and(|(_, prev, at)| {
            prev.as_deref() == Some(fingerprint)
                && repeat_after_secs.is_none_or(|secs| {
                    parse_ts(&at).is_ok_and(|t| (now_utc() - t).num_seconds() < secs)
                })
        });
    if !seen {
        let _ = engine
            .store
            .set_hook_mark(agent_id, surface, 0, Some(fingerprint));
    }
    !seen
}

/// The upgrade notice is for the human (an agent cannot restart itself): once per build.
fn upgrade_note(engine: &Engine, agent_id: &str, notice: Option<String>) -> Option<String> {
    notice
        .filter(|w| first_sighting(engine, agent_id, MARK_UPGRADE, w, None))
        .map(|w| format!("PARLEY UPGRADE: {w}"))
}

fn extract_notification_from_stdin() -> Option<(Option<String>, Option<String>)> {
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
    let ntype = val
        .get("notification_type")
        .or_else(|| val.get("type"))
        .and_then(|v| v.as_str())
        .map(str::to_string);
    let msg = val
        .get("message")
        .or_else(|| val.get("title"))
        .and_then(|v| v.as_str())
        .map(str::to_string);
    Some((ntype, msg))
}

/// Silent-when-solo Notification hook (e.g. Claude Code `permission_prompt` / `idle_prompt`):
/// marks the session `blocked` so its lease and claims stay alive while waiting on a human.
pub fn run_hook_notification(
    cwd: &Path,
    store_override: Option<&Path>,
    agent: Option<&str>,
    harness: Option<&str>,
    notification_type: Option<&str>,
    reason: Option<&str>,
) -> Result<String, AppError> {
    let git = detect_git_context(cwd);
    let (enabled, has_db) = is_parley_enabled_without_creating(cwd, git.as_ref(), store_override)?;
    if !enabled || !has_db {
        return Ok(String::new());
    }
    let (stdin_type, stdin_msg) = if reason.is_some() {
        (notification_type.map(str::to_string), None)
    } else {
        match extract_notification_from_stdin() {
            Some((t, m)) => (notification_type.map(str::to_string).or(t), m),
            None => (notification_type.map(str::to_string), None),
        }
    };
    let final_reason = if let Some(r) = reason.map(str::trim).filter(|s| !s.is_empty()) {
        r.to_string()
    } else {
        let msg_clean = stdin_msg
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        match (stdin_type.as_deref(), msg_clean) {
            (Some("permission_prompt"), Some(m)) => format!("waiting for approval: {m}"),
            (Some("permission_prompt"), None) => "waiting for approval".to_string(),
            (Some("idle_prompt"), Some(m)) => format!("waiting for user input: {m}"),
            (Some("idle_prompt"), None) => "waiting for user input".to_string(),
            (_, Some(m)) => m.to_string(),
            (Some(t), None) if !t.trim().is_empty() => format!("waiting ({t})"),
            _ => return Ok(String::new()),
        }
    };
    let engine = Engine::open_for_cli(cwd, store_override)?;
    let (agent_id, norm_h) = engine.identity(agent, harness)?;
    // An agent that called `parley_leave` still gets idle notifications from its harness;
    // those must not bring the session back as "blocked on human".
    if engine
        .store
        .get_session(&agent_id)?
        .is_some_and(|s| matches!(s.status.as_str(), "left" | "stopped"))
    {
        return Ok(String::new());
    }
    let _ = engine.set_blocked(agent, harness, &final_reason)?;
    engine.record_telemetry(TelemetryRecord::simple(
        "hook",
        "hook.notification",
        Some(&agent_id),
        Some(&norm_h),
        0,
        0,
        "blocked",
    ));
    Ok(String::new())
}

/// Silent-when-solo PreEdit hook: checks active exclusive conflicts before editing a file.
///
/// Called by Claude Code (`input` is a `PreToolUse` payload) the warning goes to the model as
/// `additionalContext`, once per conflict, and `--block` refuses the edit with
/// `permissionDecision: "deny"`. Called by hand it prints plain text and `--block` exits 3.
pub fn run_hook_pre_edit(
    cwd: &Path,
    store_override: Option<&Path>,
    agent: Option<&str>,
    harness: Option<&str>,
    file: Option<&str>,
    block: bool,
    input: &HookInput,
) -> Result<String, AppError> {
    const EVENT: &str = "PreToolUse";
    let envelope = input.is_event(EVENT);
    let git = detect_git_context(cwd);
    let (enabled, has_db) = is_parley_enabled_without_creating(cwd, git.as_ref(), store_override)?;
    if !enabled && !has_db {
        return Ok(String::new());
    }
    let target = file.map(str::to_string).or_else(|| input.file_path.clone());
    let Some(raw_path) = target else {
        return Ok(String::new());
    };
    let repo_root = git.as_ref().map(|g| g.repo_root.as_path());
    let Ok(rel_path) = normalize_repo_path(&raw_path, repo_root) else {
        return Ok(String::new());
    };

    let engine = Engine::open_for_cli(cwd, store_override)?;
    let (agent_id, norm_h) = engine.identity(agent, harness)?;
    let _ = engine.store.clear_session_blocked(&agent_id);
    let upgrade_warn = engine
        .store
        .upgrade_notice_for_current_build()
        .ok()
        .flatten();
    let res = match engine.claim(
        agent,
        harness,
        vec![rel_path.clone()],
        "exclusive".to_string(),
        None,
        None,
        false,
        block,
        true,
    ) {
        Ok(r) => r,
        Err(err @ AppError::StrictConflict { .. }) => {
            let (cnt, held_by) = if let AppError::StrictConflict { ref conflicts, .. } = err {
                (
                    conflicts.len().max(1),
                    conflicts
                        .iter()
                        .map(conflict_owner)
                        .collect::<Vec<_>>()
                        .join("; "),
                )
            } else {
                (1, String::new())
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
            if envelope {
                // Exit 3 would be a non-blocking hook error to Claude Code; deny explicitly.
                return Ok(ClaudeReply {
                    deny: Some(format!(
                        "PARLEY CONFLICT: `{rel_path}` is under an active exclusive claim — {held_by}. \
                         Do not edit it; message the owner or ask for a release first."
                    )),
                    note: upgrade_note(&engine, &agent_id, upgrade_warn),
                    ..Default::default()
                }
                .render(EVENT));
            }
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
        if envelope {
            return Ok(ClaudeReply {
                note: upgrade_note(&engine, &agent_id, upgrade_warn),
                ..Default::default()
            }
            .render(EVENT));
        }
        return Ok(upgrade_warn
            .map(|w| format!("PARLEY UPGRADE: {w}\n"))
            .unwrap_or_default());
    }
    let owners: Vec<String> = res.conflicts.iter().map(conflict_owner).collect();
    let warning = format!(
        "PARLEY CONFLICT: active exclusive claim(s) overlap `{rel_path}` — {}",
        owners.join("; ")
    );
    let conflict_signal = |outcome: &str, tokens: usize| {
        TelemetryRecord::simple(
            "hook",
            "hook.pre_edit",
            Some(&agent_id),
            Some(&norm_h),
            0,
            tokens,
            outcome,
        )
        .with_signal("conflicts_detected", res.conflicts.len())
    };
    if envelope {
        let mut ids: Vec<&str> = res.conflicts.iter().map(|c| c.claim_id.as_str()).collect();
        ids.sort_unstable();
        let fingerprint = format!("{rel_path}|{}", ids.join(","));
        let fresh = first_sighting(
            &engine,
            &agent_id,
            MARK_PRE_EDIT,
            &fingerprint,
            Some(PRE_EDIT_REPEAT_SECS),
        );
        let reply = ClaudeReply {
            context: fresh.then(|| format!("{warning}. Coordinate before overwriting their work.")),
            note: upgrade_note(&engine, &agent_id, upgrade_warn),
            ..Default::default()
        };
        let out = reply.render(EVENT);
        engine.record_telemetry(conflict_signal(
            if fresh {
                "warning"
            } else {
                "repeat_suppressed"
            },
            estimate_tokens(&out),
        ));
        return Ok(out);
    }
    let mut out = format!("{warning}\n");
    if let Some(w) = upgrade_warn {
        out.push_str(&format!("PARLEY UPGRADE: {w}\n"));
    }
    engine.record_telemetry(conflict_signal("warning", estimate_tokens(&out)));
    Ok(out)
}

fn conflict_owner(c: &crate::model::Conflict) -> String {
    format!(
        "{} ({}): `{}`",
        c.owner,
        c.owner_status,
        c.overlapping_globs.join(", ")
    )
}

/// Silent-when-solo PreToolUse hook for shell/MCP tools: checks unread direct messages,
/// intents/requests/blockers, and new peer exclusive claims without advancing the cursor.
///
/// Called by Claude Code the alert goes to the model as `additionalContext`, each item once,
/// and parley's own tool calls are skipped. Called by hand it prints plain text every time.
pub fn run_hook_pre_tool(
    cwd: &Path,
    store_override: Option<&Path>,
    agent: Option<&str>,
    harness: Option<&str>,
    input: &HookInput,
) -> Result<String, AppError> {
    const EVENT: &str = "PreToolUse";
    let envelope = input.is_event(EVENT);
    let git = detect_git_context(cwd);
    let (enabled, has_db) = is_parley_enabled_without_creating(cwd, git.as_ref(), store_override)?;
    if !enabled || !has_db {
        return Ok(String::new());
    }
    let engine = Engine::open_for_cli(cwd, store_override)?;
    let (agent_id, norm_h) = engine.identity(agent, harness)?;
    let _ = engine.store.clear_session_blocked(&agent_id);
    let silent = |outcome: &str| {
        TelemetryRecord::simple(
            "hook",
            "hook.pre_tool",
            Some(&agent_id),
            Some(&norm_h),
            0,
            0,
            outcome,
        )
        .with_signal("silent_hook_checks", 1)
    };
    if input.is_parley_call() {
        engine.record_telemetry(silent("own_call_skipped"));
        return Ok(String::new());
    }
    let upgrade_warn = engine
        .store
        .upgrade_notice_for_current_build()
        .ok()
        .flatten();
    let shown_seq = if envelope {
        engine
            .store
            .hook_mark(&agent_id, MARK_PRE_TOOL)?
            .map_or(0, |(seq, _, _)| seq)
    } else {
        0
    };
    // Read before computing: an item that lands in between is shown twice, never skipped.
    let latest_seq = engine.store.latest_seq()?;
    match engine
        .store
        .compute_pre_tool_alert_after(&agent_id, shown_seq)?
    {
        Some(alert) => {
            let out = if envelope {
                engine
                    .store
                    .set_hook_mark(&agent_id, MARK_PRE_TOOL, latest_seq, None)?;
                ClaudeReply {
                    context: Some(format!(
                        "PARLEY PRE-TOOL: {alert} — shown once; parley_brief(mode='delta') has the full text"
                    )),
                    note: upgrade_note(&engine, &agent_id, upgrade_warn),
                    ..Default::default()
                }
                .render(EVENT)
            } else {
                let mut out = format!("PARLEY PRE-TOOL: {alert}\n");
                if let Some(w) = upgrade_warn {
                    out.push_str(&format!("PARLEY UPGRADE: {w}\n"));
                }
                out
            };
            engine.record_telemetry(TelemetryRecord::simple(
                "hook",
                "hook.pre_tool",
                Some(&agent_id),
                Some(&norm_h),
                0,
                estimate_tokens(&out),
                "warning",
            ));
            Ok(out)
        }
        None => {
            engine.record_telemetry(silent("silent"));
            if envelope {
                return Ok(ClaudeReply {
                    note: upgrade_note(&engine, &agent_id, upgrade_warn),
                    ..Default::default()
                }
                .render(EVENT));
            }
            Ok(upgrade_warn
                .map(|w| format!("PARLEY UPGRADE: {w}\n"))
                .unwrap_or_default())
        }
    }
}

/// Silent-when-solo Stop hook: surfaces unread direct messages, incoming requests, or unvoted proposals.
///
/// Called by Claude Code, unread messages addressed to the agent, unread blockers and new
/// incoming requests are handed back with `decision: "block"` so the agent deals with them
/// before going idle. Each item does this once, never while the agent is already continuing
/// from a Stop hook, and not at all with `[hooks] stop_continue = false`. Anything else in the
/// inbox is a `systemMessage` for the human. Called by hand it prints the plain inbox hint.
pub fn run_hook_stop(
    cwd: &Path,
    store_override: Option<&Path>,
    agent: Option<&str>,
    harness: Option<&str>,
    input: &HookInput,
) -> Result<String, AppError> {
    const EVENT: &str = "Stop";
    let envelope = input.is_event(EVENT);
    let git = detect_git_context(cwd);
    let (enabled, has_db) = is_parley_enabled_without_creating(cwd, git.as_ref(), store_override)?;
    if !enabled || !has_db {
        return Ok(String::new());
    }
    let engine = Engine::open_for_cli(cwd, store_override)?;
    let (agent_id, norm_h) = engine.identity(agent, harness)?;
    // An agent that has left is done with this project: holding its turn open for new
    // messages would pull it back in after it said goodbye.
    if engine
        .store
        .get_session(&agent_id)?
        .is_some_and(|s| matches!(s.status.as_str(), "left" | "stopped"))
    {
        return Ok(String::new());
    }
    let _ = engine.store.clear_session_blocked(&agent_id);
    let upgrade_warn = engine
        .store
        .upgrade_notice_for_current_build()
        .ok()
        .flatten();
    let record = |tokens: usize, outcome: &str, signal: &str| {
        engine.record_telemetry(
            TelemetryRecord::simple(
                "hook",
                "hook.stop",
                Some(&agent_id),
                Some(&norm_h),
                0,
                tokens,
                outcome,
            )
            .with_signal(signal, 1),
        );
    };

    if envelope {
        let mut reply = ClaudeReply::default();
        if engine.config.hooks.stop_continue && !input.stop_hook_active {
            let shown_seq = engine
                .store
                .hook_mark(&agent_id, MARK_STOP)?
                .map_or(0, |(seq, _, _)| seq);
            // Read before computing: an item that lands in between is raised twice, never skipped.
            let latest_seq = engine.store.latest_seq()?;
            if let Some(items) = engine.store.compute_stop_alert(&agent_id, shown_seq)? {
                engine
                    .store
                    .set_hook_mark(&agent_id, MARK_STOP, latest_seq, None)?;
                reply.keep_going = Some(format!(
                    "PARLEY INBOX: these arrived for you and are unread:\n{items}\n\
                     Reply with parley_message or act on them if they need you, then finish. \
                     Each item is raised once; parley_brief(mode='delta') marks them read."
                ));
            }
        }
        if reply.keep_going.is_none() {
            // Nothing worth another turn: tell the human what is waiting, when it changes.
            // Keyed on the items themselves, so a new message with the same count still shows.
            if let Some((hint, identity)) =
                engine.store.compute_inbox_hint_with_identity(&agent_id)?
            {
                if first_sighting(&engine, &agent_id, MARK_STOP_NOTE, &identity, None) {
                    reply.note = Some(format!("PARLEY INBOX: {hint}"));
                }
            }
        }
        if let Some(upgrade) = upgrade_note(&engine, &agent_id, upgrade_warn) {
            reply.note = Some(match reply.note.take() {
                Some(note) => format!("{note}\n{upgrade}"),
                None => upgrade,
            });
        }
        let out = reply.render(EVENT);
        if reply.keep_going.is_some() {
            record(estimate_tokens(&out), "continued", "stop_inbox_catches");
        } else if out.is_empty() {
            record(0, "silent", "silent_hook_checks");
        } else {
            record(estimate_tokens(&out), "noted", "stop_inbox_notes");
        }
        return Ok(out);
    }

    match engine.inbox_hint(agent, harness)? {
        Some(hint) => {
            let mut out = format!("PARLEY INBOX: {hint}\n");
            if let Some(w) = upgrade_warn {
                out.push_str(&format!("PARLEY UPGRADE: {w}\n"));
            }
            record(estimate_tokens(&out), "ok", "stop_inbox_catches");
            Ok(out)
        }
        None => {
            record(0, "silent", "silent_hook_checks");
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_claude_payloads_and_ignores_anything_else() {
        let edit = HookInput::parse(
            r#"{"hook_event_name":"PreToolUse","tool_name":"Edit","tool_input":{"file_path":"/r/a.rs"}}"#,
        );
        assert!(edit.is_event("PreToolUse") && !edit.is_event("Stop"));
        assert_eq!(edit.file_path.as_deref(), Some("/r/a.rs"));

        let stop = HookInput::parse(r#"{"hook_event_name":"Stop","stop_hook_active":true}"#);
        assert!(stop.is_event("Stop") && stop.stop_hook_active);

        for raw in ["", "not json", "[1,2]", r#"{"file_path":"a.rs"}"#] {
            let input = HookInput::parse(raw);
            assert!(
                input.event.is_none(),
                "{raw:?} is not a Claude Code payload"
            );
            assert!(!input.stop_hook_active);
        }
        // Older callers that only pass a path still get it.
        assert_eq!(
            HookInput::parse(r#"{"file_path":"a.rs"}"#)
                .file_path
                .as_deref(),
            Some("a.rs")
        );
    }

    #[test]
    fn recognizes_parley_calls_only() {
        let tool = |name: &str, command: Option<&str>| HookInput {
            tool_name: Some(name.to_string()),
            command: command.map(str::to_string),
            ..Default::default()
        };
        assert!(tool("mcp__parley__parley_brief", None).is_parley_call());
        assert!(tool("mcp__plugin_team_parley__parley_claim", None).is_parley_call());
        assert!(tool("Bash", Some("parley brief --mode delta")).is_parley_call());
        assert!(tool("Bash", Some("/opt/bin/parley msg hi")).is_parley_call());

        assert!(!tool("mcp__github__create_issue", None).is_parley_call());
        assert!(!tool("mcp__parley_notes__search", None).is_parley_call());
        assert!(!tool("Bash", Some("cargo test")).is_parley_call());
        assert!(!tool("Bash", Some("git commit -m 'parley brief'")).is_parley_call());
        assert!(!HookInput::default().is_parley_call());
    }

    #[test]
    fn replies_use_the_fields_claude_code_reads() {
        assert_eq!(ClaudeReply::default().render("PreToolUse"), "");

        let context: Value = serde_json::from_str(
            &ClaudeReply {
                context: Some("heads up".into()),
                note: Some("for the human".into()),
                ..Default::default()
            }
            .render("PreToolUse"),
        )
        .unwrap();
        assert_eq!(
            context,
            json!({
                "hookSpecificOutput": { "hookEventName": "PreToolUse", "additionalContext": "heads up" },
                "systemMessage": "for the human"
            })
        );

        let deny: Value = serde_json::from_str(
            &ClaudeReply {
                deny: Some("claimed".into()),
                context: Some("dropped when denying".into()),
                ..Default::default()
            }
            .render("PreToolUse"),
        )
        .unwrap();
        assert_eq!(
            deny,
            json!({ "hookSpecificOutput": {
                "hookEventName": "PreToolUse",
                "permissionDecision": "deny",
                "permissionDecisionReason": "claimed"
            }})
        );

        let stop = ClaudeReply {
            keep_going: Some("line one\nline two".into()),
            ..Default::default()
        }
        .render("Stop");
        assert_eq!(stop.matches('\n').count(), 1, "one JSON line: {stop:?}");
        assert_eq!(
            serde_json::from_str::<Value>(&stop).unwrap(),
            json!({ "decision": "block", "reason": "line one\nline two" })
        );
    }
}
