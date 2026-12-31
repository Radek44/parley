//! Compact plain-text rendering of MCP tool results.
//!
//! Tool results stay in the calling agent's context for the rest of its session, so the
//! default rendering is written for a reader, not a parser: one-line acknowledgements for
//! mutations and one line per item for lists. Callers that need the full object pass
//! `format: "json"` (or start the server with `--format json`).
//!
//! Renderers work on the JSON value each tool already produces. They consume the keys they
//! render and pass anything left over through [`generic`], so a field added to a result
//! later still reaches the caller.

use serde_json::{Map, Value};

/// Maximum advisory lane warnings printed in full on a claim acknowledgement.
const MAX_LANE_WARNINGS: usize = 3;

/// Renders a successful tool result as compact text.
pub fn render_ok(tool: &str, action: Option<&str>, val: &Value) -> String {
    let Some(obj) = val.as_object() else {
        return scalar(val);
    };
    let mut rest = obj.clone();
    let inbox = take_str(&mut rest, "inbox_hint");
    let upgrade = take_str(&mut rest, "upgrade_warning");
    let notes = rest.remove(crate::mcp::NOTES);

    let mut out = String::new();
    match (tool, action.unwrap_or("")) {
        ("parley_claim", _) => claim(&mut out, &mut rest),
        ("parley_task", _) => task(&mut out, &mut rest),
        ("parley_fact", _) => fact(&mut out, &mut rest),
        ("parley_message", _) => message(&mut out, &mut rest),
        ("parley_propose", _) => propose(&mut out, &mut rest),
        ("parley_wait", _) => wait(&mut out, &mut rest),
        ("parley_handoff", action) => handoff(&mut out, &mut rest, action),
        ("parley_act", _) => act(&mut out, &mut rest),
        ("parley_hold", _) => hold(&mut out, &mut rest),
        ("parley_leave", _) => leave(&mut out, &mut rest),
        ("parley_discover", _) => discover(&mut out, &mut rest),
        _ => {}
    }
    generic(&mut out, 0, &Value::Object(rest));
    if out.is_empty() {
        out.push_str("ok\n");
    }
    push_notes(&mut out, notes.as_ref());
    if let Some(hint) = inbox {
        push_line(&mut out, &format!("inbox: {hint}"));
    }
    if let Some(warn) = upgrade {
        push_line(&mut out, &format!("upgrade: {warn}"));
    }
    out
}

/// Appends trailing notices (inbox hint, upgrade warning) to text rendered elsewhere, such
/// as the Markdown brief or board.
pub fn with_notices(mut text: String, val: &Value) -> String {
    push_notes(&mut text, val.get(crate::mcp::NOTES));
    if let Some(hint) = val.get("inbox_hint").and_then(Value::as_str) {
        push_line(&mut text, &format!("inbox: {hint}"));
    }
    if let Some(warn) = val.get("upgrade_warning").and_then(Value::as_str) {
        push_line(&mut text, &format!("upgrade: {warn}"));
    }
    text
}

/// Renders a tool error payload (`error`, `exit_code`, optional `conflicts`) as text.
pub fn render_err(payload: &Value) -> String {
    let mut out = String::new();
    let msg = payload
        .get("error")
        .and_then(Value::as_str)
        .unwrap_or("unknown error");
    push_line(&mut out, &format!("error: {msg}"));
    if let Some(conflicts) = payload.get("conflicts").and_then(Value::as_array) {
        for c in conflicts {
            push_line(&mut out, &conflict_line(c));
        }
    }
    push_notes(&mut out, payload.get(crate::mcp::NOTES));
    out
}

fn push_notes(out: &mut String, notes: Option<&Value>) {
    for note in notes.and_then(Value::as_array).into_iter().flatten() {
        push_line(out, &format!("note: {}", note.as_str().unwrap_or_default()));
    }
}

fn claim(out: &mut String, rest: &mut Map<String, Value>) {
    let contested = rest
        .get("conflicts")
        .and_then(Value::as_array)
        .is_some_and(|c| !c.is_empty());
    let mut my_worktree = String::new();
    if let Some(c) = rest.remove("claim").filter(|v| !v.is_null()) {
        my_worktree = str_of(&c, "worktree");
        // A claim granted over someone else's is not "ok": say so before anything else.
        let verdict = if contested {
            "CONTESTED claim"
        } else {
            "ok claim"
        };
        let mut line = format!(
            "{verdict} {} [{}] {}",
            str_of(&c, "id"),
            str_of(&c, "mode"),
            join(&c, "globs")
        );
        let excl = join(&c, "exclusions");
        if !excl.is_empty() {
            line.push_str(&format!(" excl=[{excl}]"));
        }
        if let Some(cap) = c.get("capacity").and_then(Value::as_u64) {
            line.push_str(&format!(" cap={cap}"));
        }
        if let Some(h) = c.get("held_by").and_then(Value::as_str) {
            line.push_str(&format!(" held_by={h}"));
        }
        let lease = lease_note(&c);
        if !lease.is_empty() {
            line.push_str(&format!(" — {lease}"));
        }
        let status = str_of(&c, "status");
        if !status.is_empty() && status != "active" {
            line.push_str(&format!(" ({status})"));
        }
        push_line(out, &line);
    }
    if let Some(q) = rest.remove("queued").filter(|v| !v.is_null()) {
        let pos = rest
            .remove("queue_position")
            .and_then(|v| v.as_u64())
            .map(|n| format!(" position {n}"))
            .unwrap_or_default();
        push_line(
            out,
            &format!(
                "not claimed, queued {}{pos} (cap {}, request {}); wake with parley_wait(watch_globs), then claim again",
                str_of(&q, "resource"),
                q.get("capacity").and_then(Value::as_u64).unwrap_or(1),
                str_of(&q, "id")
            ),
        );
    }
    if let Some(Value::Array(conflicts)) = rest.remove("conflicts") {
        for c in &conflicts {
            push_line(out, &conflict_line(c));
        }
        if contested {
            push_line(
                out,
                "next: the owner was told; do not edit the overlap until one of you releases (parley_claim action=release) or pass strict=true to be refused instead",
            );
            let other_worktree = !my_worktree.is_empty()
                && conflicts.iter().any(|c| {
                    let w = str_of(c, "worktree");
                    !w.is_empty() && w != my_worktree
                });
            if other_worktree {
                push_line(
                    out,
                    "note: the owner works in another worktree, so both edits meet in a git merge; take turns, and whoever edits second merges the first one's branch before editing",
                );
            }
        }
    }
    for (key, label) in [
        ("stolen_ids", "took over"),
        ("partially_stolen_ids", "carved from"),
        ("released_ids", "ok released"),
    ] {
        if let Some(Value::Array(ids)) = rest.remove(key) {
            if key == "released_ids" {
                if ids.is_empty() && !rest.contains_key("partly_released") {
                    push_line(out, "no matching active claims to release");
                } else if !ids.is_empty() {
                    push_line(out, &format!("{label} {} claim(s)", ids.len()));
                }
            } else if !ids.is_empty() {
                push_line(out, &format!("{label}: {}", join_values(&ids)));
            }
        }
    }
    if let Some(Value::Array(claims)) = rest.remove("partly_released") {
        for c in &claims {
            let mut line = format!(
                "ok released a part of claim {}; you still hold {}",
                str_of(c, "id"),
                join(c, "globs")
            );
            let excl = join(c, "exclusions");
            if !excl.is_empty() {
                line.push_str(&format!(" excl=[{excl}]"));
            }
            push_line(out, &line);
        }
    }
    if let Some(r) = rest.remove("release_request").filter(|v| !v.is_null()) {
        let mut line = format!(
            "ok release request {} [{}] claim {}",
            str_of(&r, "id"),
            str_of(&r, "status"),
            str_of(&r, "claim_id")
        );
        let globs = join(&r, "globs");
        if !globs.is_empty() {
            line.push_str(&format!(" for {globs}"));
        }
        for key in ["requester", "owner", "expires_at"] {
            let v = str_of(&r, key);
            if !v.is_empty() {
                line.push_str(&format!(" {key}={v}"));
            }
        }
        push_line(out, &line);
    }
    for key in ["protected_warnings", "takeover_hints", "warnings"] {
        if let Some(Value::Array(items)) = rest.remove(key) {
            for w in &items {
                push_line(out, &format!("warn: {}", scalar(w)));
            }
        }
    }
    if let Some(Value::Array(items)) = rest.remove("expired_external_advisories") {
        for a in &items {
            push_line(out, &format!("advisory: {}", str_of(a, "message")));
        }
    }
    if let Some(Value::Array(items)) = rest.remove("lane_warnings") {
        for w in items.iter().take(MAX_LANE_WARNINGS) {
            push_line(out, &format!("lane: {}", scalar(w)));
        }
        if items.len() > MAX_LANE_WARNINGS {
            push_line(
                out,
                &format!(
                    "lane: (+{} more overlapping task(s); see parley_board)",
                    items.len() - MAX_LANE_WARNINGS
                ),
            );
        }
    }
}

fn task(out: &mut String, rest: &mut Map<String, Value>) {
    if let Some(t) = rest.remove("task").filter(|v| !v.is_null()) {
        push_line(out, &format!("ok task {}", task_line(&t, false)));
    }
    if let Some(Value::Array(items)) = rest.remove("warnings") {
        for w in &items {
            push_line(out, &format!("warn: {}", scalar(w)));
        }
    }
    if let Some(n) = rest.remove("note").filter(|v| !v.is_null()) {
        push_line(
            out,
            &format!(
                "ok note #{} on {}",
                num_of(&n, "seq"),
                str_of(&n, "task_id")
            ),
        );
    }
    if let Some(Value::Array(tasks)) = rest.remove("tasks") {
        let total = rest.remove("total").and_then(|v| v.as_u64());
        let remaining = rest
            .remove("remaining")
            .and_then(|v| v.as_u64())
            .unwrap_or(0);
        let mut head = format!("tasks: {} shown", tasks.len());
        if let Some(t) = total {
            head.push_str(&format!(" of {t}"));
        }
        if remaining > 0 {
            head.push_str(&format!(" ({remaining} more; raise `limit` or filter)"));
        }
        push_line(out, &head);
        for t in &tasks {
            push_line(out, &format!("- {}", task_line(t, true)));
        }
    }
    batch(out, rest, "task");
}

fn fact(out: &mut String, rest: &mut Map<String, Value>) {
    if let Some(f) = rest.remove("fact").filter(|v| !v.is_null()) {
        let mut line = format!("ok fact `{}` ({})", str_of(&f, "key"), str_of(&f, "id"));
        if f.get("pinned").and_then(Value::as_bool) == Some(true) {
            line.push_str(" pinned");
        }
        if f.get("durable").and_then(Value::as_bool) == Some(true) {
            line.push_str(" durable");
        }
        let superseded = rest
            .remove("superseded_id")
            .and_then(|v| v.as_str().map(str::to_string))
            .or_else(|| {
                f.get("supersedes_id")
                    .and_then(Value::as_str)
                    .map(str::to_string)
            });
        if let Some(id) = superseded {
            line.push_str(&format!(" supersedes {id}"));
        }
        push_line(out, &line);
    }
    batch(out, rest, "fact");
}

fn message(out: &mut String, rest: &mut Map<String, Value>) {
    if let Some(Value::Array(acked)) = rest.remove("acked") {
        let seqs: Vec<String> = acked.iter().map(|s| format!("#{}", scalar(s))).collect();
        if seqs.is_empty() {
            push_line(out, "nothing acked");
        } else {
            push_line(out, &format!("ok acked {}", seqs.join(" ")));
        }
    }
    if let Some(seq) = rest.remove("seq").and_then(|v| v.as_i64()) {
        let to = rest
            .remove("to")
            .map(|v| join_value(&v))
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "#all".to_string());
        let mut line = format!("ok msg #{seq} to {to}");
        if let Some(thread) = take_str(rest, "thread_id") {
            line.push_str(&format!(" thread={thread}"));
        }
        for key in ["reply_to", "corrects", "retracts"] {
            if let Some(v) = rest.remove(key) {
                let rendered = join_value(&v);
                if !rendered.is_empty() {
                    line.push_str(&format!(" {key}={rendered}"));
                }
            }
        }
        // Echo fields the sender already has.
        rest.remove("id");
        rest.remove("created_at");
        push_line(out, &line);
    }
    if let Some(Value::Array(items)) = rest.remove("warnings") {
        for w in &items {
            push_line(out, &format!("warn: {}", scalar(w)));
        }
    }
}

fn propose(out: &mut String, rest: &mut Map<String, Value>) {
    if let Some(p) = rest.remove("proposal").filter(|v| !v.is_null()) {
        push_line(out, &format!("ok proposal {}", proposal_line(&p)));
    }
    if let Some(f) = rest.remove("ratified_fact").filter(|v| !v.is_null()) {
        push_line(
            out,
            &format!(
                "ratified as fact `{}` ({})",
                str_of(&f, "key"),
                str_of(&f, "id")
            ),
        );
    }
    if let Some(Value::Array(items)) = rest.remove("proposals") {
        push_line(out, &format!("proposals: {}", items.len()));
        for p in &items {
            push_line(out, &format!("- {}", proposal_line(p)));
            let body = str_of(p, "body");
            if !body.is_empty() {
                push_line(out, &format!("  {}", body.replace('\n', "\n  ")));
            }
        }
    }
}

fn wait(out: &mut String, rest: &mut Map<String, Value>) {
    let woke = rest
        .remove("woke_up")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let timed_out = rest
        .remove("timed_out")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let since = rest.remove("since_seq").and_then(|v| v.as_i64());
    let latest = rest.remove("latest_seq").and_then(|v| v.as_i64());
    let messages = take_array(rest, "messages");
    let proposals = take_array(rest, "proposals");
    let handoffs = take_array(rest, "handoffs");
    let released = take_array(rest, "released_claims");

    if !woke {
        let mut line = if timed_out {
            "timed out: nothing new".to_string()
        } else {
            "nothing new".to_string()
        };
        if let Some(s) = since {
            line.push_str(&format!(" since #{s}"));
        }
        if !proposals.is_empty() {
            line.push_str(&format!(" ({} proposal(s) still open)", proposals.len()));
        }
        if let Some(more) = rest.remove("wait_again_seconds").and_then(|v| v.as_u64()) {
            line.push_str(&format!(
                " — {more}s of your timeout left: call parley_wait again to keep waiting"
            ));
        }
        push_line(out, &line);
    } else {
        let mut line = "woke".to_string();
        if let (Some(s), Some(l)) = (since, latest) {
            line.push_str(&format!(" (#{s} -> #{l})"));
        }
        push_line(out, &line);
        for m in &messages {
            push_line(out, &message_line(m));
        }
        for p in &proposals {
            push_line(out, &format!("proposal {}", proposal_line(p)));
        }
        for h in &handoffs {
            push_line(out, &format!("handoff {}", handoff_line(h, true)));
        }
        if !released.is_empty() {
            push_line(out, &format!("released: {}", join_values(&released)));
        }
    }
    if let Some(notice) = take_str(rest, "upgrade_notice") {
        push_line(out, &format!("upgrade: {notice}"));
    }
}

fn handoff(out: &mut String, rest: &mut Map<String, Value>, action: &str) {
    if let Some(h) = rest.remove("handoff").filter(|v| !v.is_null()) {
        // The author already has the content; whoever accepts or dismisses needs to read it.
        let reading = matches!(action, "accept" | "dismiss");
        push_line(out, &format!("ok handoff {}", handoff_line(&h, reading)));
        if reading {
            for key in ["remaining", "risks", "changed_files"] {
                let v = join(&h, key);
                if !v.is_empty() {
                    push_line(out, &format!("  {key}: {v}"));
                }
            }
            if let Some(verified) = h.get("verified").and_then(Value::as_array) {
                for v in verified {
                    let unreported = if v.get("exit_code").is_none_or(Value::is_null) {
                        " (exit code not reported)"
                    } else {
                        ""
                    };
                    push_line(out, &format!("  verified: {}{unreported}", inline(v)));
                }
            }
        }
    }
    if let Some(Value::Array(items)) = rest.remove("warnings") {
        for w in &items {
            push_line(out, &format!("warn: {}", scalar(w)));
        }
    }
}

fn act(out: &mut String, rest: &mut Map<String, Value>) {
    if let Some(a) = rest.remove("action").filter(|v| !v.is_null()) {
        push_line(out, &format!("ok act {}", action_line(&a)));
    }
    if let Some(Value::Array(ids)) = rest.remove("closed_planned_ids") {
        if !ids.is_empty() {
            push_line(out, &format!("closed planned: {}", join_values(&ids)));
        }
    }
    if let Some(Value::Array(items)) = rest.remove("warnings") {
        for w in &items {
            push_line(out, &format!("warn: {}", scalar(w)));
        }
    }
    if let Some(Value::Array(items)) = rest.remove("actions") {
        push_line(out, &format!("actions: {}", items.len()));
        for a in &items {
            push_line(out, &format!("- {}", action_line(a)));
        }
    }
}

fn hold(out: &mut String, rest: &mut Map<String, Value>) {
    if let Some(h) = rest.remove("hold").filter(|v| !v.is_null()) {
        let until = h
            .get("until_at")
            .and_then(Value::as_str)
            .map(|u| format!(" until {u}"))
            .unwrap_or_default();
        push_line(
            out,
            &format!(
                "ok hold {} `{}` by @{}{until}: {}",
                str_of(&h, "id"),
                str_of(&h, "target"),
                str_of(&h, "holder"),
                str_of(&h, "reason"),
            ),
        );
    }
    if let Some(released) = rest.remove("released").and_then(|v| v.as_u64()) {
        let target = take_str(rest, "target").unwrap_or_default();
        push_line(out, &format!("ok cleared {released} hold(s) on `{target}`"));
    }
    if let Some(Value::Array(items)) = rest.remove("holds") {
        push_line(out, &format!("holds: {}", items.len()));
        for h in &items {
            let until = h
                .get("until_at")
                .and_then(Value::as_str)
                .map(|u| format!(" until {u}"))
                .unwrap_or_default();
            push_line(
                out,
                &format!(
                    "- {} [{}] `{}` by @{} ({}{until}): {}",
                    str_of(h, "id"),
                    str_of(h, "status"),
                    str_of(h, "target"),
                    str_of(h, "holder"),
                    str_of(h, "age"),
                    str_of(h, "reason"),
                ),
            );
        }
    }
}

fn leave(out: &mut String, rest: &mut Map<String, Value>) {
    let status = rest.get("status").and_then(Value::as_str);
    if !matches!(status, Some("left") | Some("stopped")) {
        return;
    }
    let is_final =
        status == Some("stopped") || rest.remove("final").and_then(|v| v.as_bool()) == Some(true);
    let stop_reason = take_str(rest, "stop_reason");
    rest.remove("status");
    rest.remove("agent_id");
    rest.remove("returning");
    let released = rest
        .remove("released_claims")
        .and_then(|v| v.as_u64())
        .unwrap_or(0);
    let kept = rest
        .remove("keep_claims")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let mut line = if is_final {
        format!("ok stopped (final); released {released} claim(s)")
    } else {
        format!("ok left; released {released} claim(s)")
    };
    if let Some(r) = stop_reason {
        line.push_str(&format!(" — {r}"));
    }
    if kept {
        line.push_str(", kept the rest");
    }
    if let Some(task) = take_str(rest, "task_id") {
        line.push_str(&format!("; task {task}"));
        if let Some(status) = take_str(rest, "task_status") {
            line.push_str(&format!(" -> {status}"));
        }
    }
    push_line(out, &line);
    if let Some(unread) = take_str(rest, "unread_at_leave") {
        push_line(out, &format!("note: you left without reading: {unread}"));
    }
}

fn discover(out: &mut String, rest: &mut Map<String, Value>) {
    if let Some(Value::Array(items)) = rest.remove("projects") {
        push_line(out, &format!("projects: {}", items.len()));
        for p in &items {
            push_line(
                out,
                &format!(
                    "- {} [{}] branch={} peers={} proposals={} tasks={} seq={}",
                    str_of(p, "repo_root"),
                    str_of(p, "relation"),
                    opt_str_of(p, "branch"),
                    num_of(p, "active_peers"),
                    num_of(p, "open_proposals"),
                    num_of(p, "open_tasks"),
                    num_of(p, "latest_seq"),
                ),
            );
            if let Some(Value::Array(stopped)) = p.get("stopped_peers") {
                for sp in stopped {
                    let reason = sp
                        .get("reason")
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                        .map(|r| format!(": {r}"))
                        .unwrap_or_default();
                    push_line(
                        out,
                        &format!(
                            "  - stopped {} ({}{reason})",
                            str_of(sp, "agent_id"),
                            str_of(sp, "age")
                        ),
                    );
                }
            }
        }
    }
}

/// Batch upsert reports: `{succeeded, failed, results: [{index, id|key, ok, error?}]}`.
fn batch(out: &mut String, rest: &mut Map<String, Value>, kind: &str) {
    if !(rest.contains_key("succeeded") && rest.contains_key("results")) {
        return;
    }
    let ok = rest
        .remove("succeeded")
        .and_then(|v| v.as_u64())
        .unwrap_or(0);
    let failed = rest.remove("failed").and_then(|v| v.as_u64()).unwrap_or(0);
    push_line(
        out,
        &format!("ok {kind} batch: {ok} succeeded, {failed} failed"),
    );
    if let Some(Value::Array(results)) = rest.remove("results") {
        // IDs can be generated by the store, so successful items report theirs by input index.
        let written: Vec<String> = results
            .iter()
            .filter(|r| r.get("ok").and_then(Value::as_bool) == Some(true))
            .filter_map(|r| {
                let (id, key) = (str_of(r, "id"), str_of(r, "key"));
                let label = match (id.is_empty(), key.is_empty()) {
                    (true, true) => return None,
                    (false, true) => id,
                    (true, false) => key,
                    (false, false) => format!("{key} ({id})"),
                };
                Some(format!("[{}] {label}", num_of(r, "index")))
            })
            .collect();
        if !written.is_empty() {
            push_line(out, &format!("ids: {}", written.join(", ")));
        }
        for r in results
            .iter()
            .filter(|r| r.get("ok").and_then(Value::as_bool) != Some(true))
        {
            let label = ["id", "key"]
                .iter()
                .map(|k| str_of(r, k))
                .find(|s| !s.is_empty())
                .unwrap_or_default();
            push_line(
                out,
                &format!(
                    "fail [{}] {label}: {}",
                    num_of(r, "index"),
                    str_of(r, "error")
                ),
            );
        }
    }
}

fn task_line(t: &Value, with_detail: bool) -> String {
    let kind = str_of(t, "kind");
    let req = if kind == "request" { " REQ" } else { "" };
    let mut line = format!(
        "{} [{}{req}] {}",
        str_of(t, "id"),
        str_of(t, "status"),
        opt_str_of(t, "owner")
    );
    let title = str_of(t, "title");
    if with_detail && !title.is_empty() {
        line.push_str(&format!(" — {title}"));
    }
    if with_detail {
        for key in ["url", "ci", "review", "head", "writer", "repro_cmd"] {
            let v = str_of(t, key);
            if !v.is_empty() {
                line.push_str(&format!(" {key}={v}"));
            }
        }
        for key in ["scope", "depends_on", "doc_refs", "reviewers"] {
            let v = join(t, key);
            if !v.is_empty() {
                line.push_str(&format!(" {key}=[{v}]"));
            }
        }
        let acceptance = str_of(t, "acceptance");
        if !acceptance.is_empty() {
            line.push_str(&format!(" accept: {acceptance}"));
        }
    }
    line
}

fn proposal_line(p: &Value) -> String {
    let votes: Vec<String> = p
        .get("votes")
        .and_then(Value::as_array)
        .map(|vs| {
            vs.iter()
                .map(|v| format!("{}={}", str_of(v, "agent_id"), str_of(v, "stance")))
                .collect()
        })
        .unwrap_or_default();
    let mut line = format!(
        "{} [{} r{}/{}] {}",
        str_of(p, "id"),
        str_of(p, "status"),
        num_of(p, "round"),
        num_of(p, "max_rounds"),
        str_of(p, "title"),
    );
    for key in ["key", "thread_id"] {
        let v = str_of(p, key);
        if !v.is_empty() {
            line.push_str(&format!(" {key}={v}"));
        }
    }
    if !votes.is_empty() {
        line.push_str(&format!(" votes: {}", votes.join(", ")));
    }
    line
}

fn handoff_line(h: &Value, with_content: bool) -> String {
    let mut line = format!("{} [{}]", str_of(h, "id"), str_of(h, "status"));
    let keys: &[&str] = if with_content {
        &["from", "to", "task_id", "accepted_by"]
    } else {
        &["to", "task_id"]
    };
    for key in keys {
        let v = str_of(h, key);
        if !v.is_empty() {
            line.push_str(&format!(" {key}={v}"));
        }
    }
    if h.get("durable").and_then(Value::as_bool) == Some(true) {
        line.push_str(" durable");
    }
    let summary = str_of(h, "summary");
    if with_content && !summary.is_empty() {
        line.push_str(&format!(" — {summary}"));
    }
    line
}

fn action_line(a: &Value) -> String {
    let mut line = format!(
        "#{} {} {} by {}",
        num_of(a, "seq"),
        str_of(a, "kind"),
        str_of(a, "target"),
        str_of(a, "actor")
    );
    for key in ["sha", "claim_id", "by_request"] {
        let v = str_of(a, key);
        if !v.is_empty() {
            line.push_str(&format!(" {key}={v}"));
        }
    }
    let status = str_of(a, "status");
    if !status.is_empty() && status != "recorded" {
        line.push_str(&format!(" [{status}]"));
    }
    let note = str_of(a, "note");
    if !note.is_empty() {
        line.push_str(&format!(" — {note}"));
    }
    line
}

fn message_line(m: &Value) -> String {
    let thread = str_of(m, "thread_id");
    let thread_note = if thread.is_empty() {
        String::new()
    } else {
        format!(" thread={thread}")
    };
    let to = join(m, "to");
    // Same tags as the brief: a retracted or corrected message must not read as current.
    let seqs = |key: &str| -> Vec<i64> {
        m.get(key)
            .and_then(Value::as_array)
            .map(|a| a.iter().filter_map(Value::as_i64).collect())
            .unwrap_or_default()
    };
    let tags = crate::brief::format_msg_correction_tags(
        &seqs("corrects"),
        &seqs("retracts"),
        m.get("corrected_by").and_then(Value::as_i64),
        m.get("retracted_by").and_then(Value::as_i64),
    );
    format!(
        "[#{} {}{thread_note}] {} -> {}: {}{tags}",
        num_of(m, "seq"),
        str_of(m, "kind"),
        str_of(m, "from"),
        if to.is_empty() { "#all" } else { &to },
        str_of(m, "body")
    )
}

fn conflict_line(c: &Value) -> String {
    let intent = str_of(c, "intent");
    format!(
        "conflict: {} ({}, {}) holds {} as claim {} — {}",
        str_of(c, "owner"),
        str_of(c, "mode"),
        str_of(c, "owner_status"),
        join(c, "overlapping_globs"),
        str_of(c, "claim_id"),
        if intent.is_empty() {
            "no intent"
        } else {
            &intent
        }
    )
}

/// `lease 20m (to 22:43Z)` from `ttl_seconds` and `lease_expires_at`.
fn lease_note(c: &Value) -> String {
    let ttl = c.get("ttl_seconds").and_then(Value::as_i64);
    let until = c
        .get("lease_expires_at")
        .and_then(Value::as_str)
        .and_then(|ts| ts.get(11..16));
    match (ttl, until) {
        (Some(t), Some(u)) => format!("lease {} (to {u}Z)", short_duration(t)),
        (Some(t), None) => format!("lease {}", short_duration(t)),
        (None, Some(u)) => format!("lease to {u}Z"),
        (None, None) => String::new(),
    }
}

fn short_duration(secs: i64) -> String {
    if secs >= 3600 && secs % 3600 == 0 {
        format!("{}h", secs / 3600)
    } else if secs >= 60 {
        format!("{}m", secs / 60)
    } else {
        format!("{secs}s")
    }
}

/// Generic compact rendering for anything without a dedicated renderer: `key: value` lines,
/// scalar arrays joined inline, object arrays one line per item. Nulls and empty values are
/// dropped.
fn generic(out: &mut String, indent: usize, val: &Value) {
    let Some(obj) = val.as_object() else {
        if !is_empty(val) {
            push_line(out, &format!("{}{}", " ".repeat(indent), scalar(val)));
        }
        return;
    };
    let pad = " ".repeat(indent);
    for (key, v) in obj {
        if is_empty(v) {
            continue;
        }
        match v {
            Value::Object(_) => {
                push_line(out, &format!("{pad}{key}:"));
                generic(out, indent + 2, v);
            }
            Value::Array(items) if items.iter().any(|i| i.is_object() || i.is_array()) => {
                push_line(out, &format!("{pad}{key}:"));
                for item in items {
                    push_line(out, &format!("{pad}- {}", inline(item)));
                }
            }
            Value::Array(items) => {
                push_line(out, &format!("{pad}{key}: {}", join_values(items)));
            }
            _ => push_line(out, &format!("{pad}{key}: {}", scalar(v))),
        }
    }
}

/// One-line `k=v` rendering of an object inside a list.
fn inline(val: &Value) -> String {
    let Some(obj) = val.as_object() else {
        return scalar(val);
    };
    obj.iter()
        .filter(|(_, v)| !is_empty(v))
        .map(|(k, v)| match v {
            Value::Array(items) if items.iter().all(|i| !i.is_object() && !i.is_array()) => {
                format!("{k}=[{}]", join_values(items))
            }
            Value::Object(_) | Value::Array(_) => {
                format!("{k}={}", serde_json::to_string(v).unwrap_or_default())
            }
            _ => format!("{k}={}", scalar(v)),
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn is_empty(v: &Value) -> bool {
    match v {
        Value::Null => true,
        Value::String(s) => s.is_empty(),
        Value::Array(a) => a.is_empty(),
        Value::Object(o) => o.is_empty(),
        _ => false,
    }
}

fn scalar(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Null => String::new(),
        other => other.to_string(),
    }
}

fn str_of(v: &Value, key: &str) -> String {
    v.get(key).map(scalar).unwrap_or_default()
}

fn opt_str_of(v: &Value, key: &str) -> String {
    let s = str_of(v, key);
    if s.is_empty() {
        "-".to_string()
    } else {
        s
    }
}

fn num_of(v: &Value, key: &str) -> i64 {
    v.get(key).and_then(Value::as_i64).unwrap_or(0)
}

fn join(v: &Value, key: &str) -> String {
    v.get(key).map(join_value).unwrap_or_default()
}

fn join_value(v: &Value) -> String {
    match v {
        Value::Array(items) => join_values(items),
        other => scalar(other),
    }
}

fn join_values(items: &[Value]) -> String {
    items.iter().map(scalar).collect::<Vec<_>>().join(", ")
}

fn take_str(rest: &mut Map<String, Value>, key: &str) -> Option<String> {
    match rest.remove(key) {
        Some(Value::String(s)) if !s.is_empty() => Some(s),
        _ => None,
    }
}

fn take_array(rest: &mut Map<String, Value>, key: &str) -> Vec<Value> {
    match rest.remove(key) {
        Some(Value::Array(items)) => items,
        _ => Vec::new(),
    }
}

fn push_line(out: &mut String, line: &str) {
    if !out.is_empty() && !out.ends_with('\n') {
        out.push('\n');
    }
    out.push_str(line);
    out.push('\n');
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn claim_ack_is_one_line_and_caps_lane_warnings() {
        let val = json!({
            "claim": {
                "id": "C1", "mode": "exclusive", "globs": ["src/a.rs"], "status": "active",
                "ttl_seconds": 1200, "lease_expires_at": "2026-12-09T22:43:55Z",
                "agent_id": "me", "worktree": "/tmp/x", "created_at": "2026-12-09T22:23:55Z"
            },
            "conflicts": [],
            "lane_warnings": ["w1", "w2", "w3", "w4", "w5"],
            "inbox_hint": "2 unread"
        });
        let text = render_ok("parley_claim", Some("acquire"), &val);
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(
            lines[0],
            "ok claim C1 [exclusive] src/a.rs — lease 20m (to 22:43Z)"
        );
        assert_eq!(lines.iter().filter(|l| l.starts_with("lane: w")).count(), 3);
        assert!(text.contains("(+2 more overlapping task(s)"));
        assert_eq!(*lines.last().unwrap(), "inbox: 2 unread");
        assert!(
            !text.contains("worktree"),
            "echo fields are dropped: {text}"
        );
    }

    #[test]
    fn conflicts_name_owner_and_claim() {
        let val = json!({
            "claim": { "id": "C2", "mode": "exclusive", "globs": ["src/a.rs"], "status": "active" },
            "conflicts": [{
                "claim_id": "C1", "owner": "peer", "owner_status": "active", "mode": "exclusive",
                "worktree": "/tmp/x", "intent": "refactor", "overlapping_globs": ["src/**"]
            }]
        });
        let text = render_ok("parley_claim", Some("acquire"), &val);
        assert!(
            text.contains("conflict: peer (exclusive, active) holds src/** as claim C1 — refactor")
        );
        let err = render_err(&json!({ "error": "strict conflict", "exit_code": 3,
            "conflicts": val["conflicts"] }));
        assert!(err.starts_with("error: strict conflict\nconflict: peer"));
    }

    #[test]
    fn unknown_keys_fall_through_to_generic_rendering() {
        let val = json!({
            "task": { "id": "T-1", "status": "open", "owner": null, "title": "x" },
            "new_field": { "a": 1, "b": [1, 2], "c": null },
            "items": [{ "k": "v", "n": [] }]
        });
        let text = render_ok("parley_task", Some("upsert"), &val);
        assert!(text.starts_with("ok task T-1 [open] -\n"), "{text}");
        assert!(text.contains("new_field:\n  a: 1\n  b: 1, 2\n"), "{text}");
        assert!(text.contains("items:\n- k=v\n"), "{text}");
    }

    #[test]
    fn wait_timeout_is_short_and_wake_lists_messages() {
        let idle = json!({ "woke_up": false, "timed_out": true, "since_seq": 7, "latest_seq": 7,
            "messages": [], "proposals": [{ "id": "P1" }] });
        assert_eq!(
            render_ok("parley_wait", None, &idle),
            "timed out: nothing new since #7 (1 proposal(s) still open)\n"
        );
        let woke = json!({ "woke_up": true, "timed_out": false, "since_seq": 7, "latest_seq": 9,
            "messages": [{ "seq": 9, "kind": "question", "from": "a", "to": ["@b"],
                "thread_id": "t", "body": "ready?" }], "proposals": [] });
        assert_eq!(
            render_ok("parley_wait", None, &woke),
            "woke (#7 -> #9)\n[#9 question thread=t] a -> @b: ready?\n"
        );
    }

    #[test]
    fn vote_outcome_reports_ratification_and_keeps_extra_fields() {
        let val = json!({
            "proposal": { "id": "P1", "status": "ratified", "round": 1, "max_rounds": 3,
                "title": "Use text", "key": "fmt", "thread_id": "prop-p1",
                "votes": [{ "agent_id": "a", "stance": "agree" }] },
            "ratified_fact": { "id": "F1", "key": "fmt", "statement": "Use text" },
            "quorum_reached": true,
            "hint": "all leads agreed"
        });
        assert_eq!(
            render_ok("parley_propose", Some("vote"), &val),
            "ok proposal P1 [ratified r1/3] Use text key=fmt thread_id=prop-p1 votes: a=agree\n\
             ratified as fact `fmt` (F1)\n\
             hint: all leads agreed\n\
             quorum_reached: true\n"
        );
    }

    #[test]
    fn task_list_is_one_line_per_task() {
        let val = json!({ "total": 3, "remaining": 1, "tasks": [
            { "id": "T-1", "kind": "task", "status": "review", "owner": "a", "title": "One",
              "url": "https://x/pull/1", "scope": ["src/**"], "depends_on": [], "durable": false },
            { "id": "T-2", "kind": "request", "status": "open", "owner": null, "title": "Two" }
        ]});
        let text = render_ok("parley_task", Some("list"), &val);
        assert_eq!(
            text,
            "tasks: 2 shown of 3 (1 more; raise `limit` or filter)\n\
             - T-1 [review] a — One url=https://x/pull/1 scope=[src/**]\n\
             - T-2 [open REQ] - — Two\n"
        );
    }

    #[test]
    fn delivered_messages_keep_correction_and_retraction_tags() {
        let woke = json!({ "woke_up": true, "timed_out": false, "since_seq": 3, "latest_seq": 6,
        "messages": [
            { "seq": 4, "kind": "request", "from": "a", "to": ["@b"],
              "body": "delete the cache", "retracted_by": 6 },
            { "seq": 5, "kind": "info", "from": "a", "to": [],
              "body": "port is 8080", "corrects": [2] },
            { "seq": 6, "kind": "info", "from": "a", "to": ["@b"],
              "body": "ignore that", "retracts": [4] }
        ]});
        assert_eq!(
            render_ok("parley_wait", None, &woke),
            "woke (#3 -> #6)\n\
             [#4 request] a -> @b: delete the cache [retracted by #6]\n\
             [#5 info] a -> #all: port is 8080 (corrects #2)\n\
             [#6 info] a -> @b: ignore that (retracts #4)\n"
        );
    }

    #[test]
    fn batch_reports_ids_of_written_items_by_input_index() {
        let tasks = json!({ "succeeded": 2, "failed": 1, "results": [
            { "index": 0, "ok": true, "id": "T-1" },
            { "index": 1, "ok": false, "error": "title is required" },
            { "index": 2, "ok": true, "id": "01JGENERATED" }
        ]});
        let text = render_ok("parley_task", Some("batch"), &tasks);
        assert!(
            text.contains("batch: 2 succeeded, 1 failed\n"),
            "summary: {text}"
        );
        assert!(
            text.contains("ids: [0] T-1, [2] 01JGENERATED\n"),
            "generated ids must reach the caller: {text}"
        );
        assert!(text.contains("fail [1] : title is required\n"), "{text}");

        let facts = json!({ "succeeded": 1, "failed": 0, "results": [
            { "index": 0, "ok": true, "id": "F9", "key": "ci.gate" }
        ]});
        let text = render_ok("parley_fact", Some("batch"), &facts);
        assert!(text.contains("ids: [0] ci.gate (F9)\n"), "{text}");
    }
}
