use crate::config::Config;
use crate::durable;
use crate::error::AppError;
use crate::git::{changed_files_since_commit, worktree_dirty_paths, GitContext};
use crate::model::{
    ActionRecord, BriefBoardSummary, BriefFact, BriefHandoff, BriefMessage, BriefProposal,
    BriefResponse, BriefTask, Claim, ClaimSummary, Conflict, DocRef, Fact, Message,
    OrphanHandoffSummary, OrphanRequestSummary, PeerSummary, Proposal, RealityWarning, Session,
    SharedResourceSummary, StoppedPeerSummary, Task,
};
use crate::store::Store;
use crate::util::{
    canonical_str, estimate_tokens, globs_overlap, normalize_claim_target, normalize_repo_path,
    now_utc, parse_ts, path_matches_any_glob, path_matches_globs_with_exclusions,
};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

#[derive(Debug, Clone)]
pub struct BriefRequest {
    pub project_id: String,
    pub agent_id: String,
    pub harness: String,
    pub model: Option<String>,
    pub worktree: String,
    pub branch: Option<String>,
    pub task_id: Option<String>,
    pub summary: Option<String>,
    pub parent_agent_id: Option<String>,
    pub scope: Vec<String>,
    pub mode: String,
    pub since_seq: Option<i64>,
    pub max_tokens: Option<usize>,
    pub ack: bool,
    pub replaces: Option<String>,
}

/// Measured token/impact metadata captured when building one `BriefResponse`.
#[derive(Debug, Clone, Default)]
pub struct BriefTelemetryMeta {
    pub unbounded_tokens: usize,
    pub saved_tokens_exact: usize,
    pub docs_filtered: usize,
    pub cross_peer_pinned_facts: usize,
    pub cross_peer_messages: usize,
    pub cross_peer_handoffs: usize,
    pub cross_peer_requests: usize,
    pub reality_warnings: usize,
    pub conflicts_surfaced: usize,
    pub truncated: bool,
    pub empty_brief: bool,
}

pub fn build_brief(
    store: &Store,
    config: &Config,
    git: Option<&GitContext>,
    cwd: &Path,
    req: BriefRequest,
) -> Result<BriefResponse, AppError> {
    build_brief_with_meta(store, config, git, cwd, req).map(|(resp, _)| resp)
}

pub fn build_brief_with_meta(
    store: &Store,
    config: &Config,
    git: Option<&GitContext>,
    cwd: &Path,
    req: BriefRequest,
) -> Result<(BriefResponse, BriefTelemetryMeta), AppError> {
    let mode = req.mode.to_ascii_lowercase();
    if mode != "full" && mode != "delta" {
        return Err(AppError::InvalidInput(format!(
            "invalid brief mode `{mode}`; expected `full` or `delta`"
        )));
    }

    let repo_root = git.map(|g| g.repo_root.as_path());
    let durable_root = repo_root.unwrap_or(cwd);
    let _ = durable::ingest_durable(store, durable_root);

    let caller_session = store.upsert_session(
        &req.agent_id,
        &req.harness,
        req.model.as_deref(),
        &req.worktree,
        req.branch.as_deref(),
        req.task_id.as_deref(),
        req.summary.as_deref(),
        req.parent_agent_id.as_deref(),
        None,
        true,
        None,
    )?;

    if let Some(ref old_id) = req.replaces {
        store.replace_agent(&req.agent_id, old_id)?;
    }

    let is_fresh_cursor = req.since_seq.is_none() && store.get_cursor_opt(&req.agent_id)?.is_none();
    let cursor = match req.since_seq {
        Some(s) => s,
        None => store.get_cursor(&req.agent_id)?,
    };
    let latest_seq = store.latest_seq()?;

    let mut norm_scope = Vec::with_capacity(req.scope.len());
    for s in &req.scope {
        let norm = normalize_claim_target(s, repo_root)?;
        if let Some(lane_slug) = norm.strip_prefix("lane:") {
            if let Some(lane_globs) = config.lanes.get(lane_slug) {
                for lg in lane_globs {
                    norm_scope.push(normalize_repo_path(lg, repo_root)?);
                }
            }
        }
        norm_scope.push(norm);
    }

    let sessions = store.list_sessions(false)?;
    let claims = store.list_claims(false)?;
    let my_claims: Vec<&Claim> = claims
        .iter()
        .filter(|c| c.agent_id == req.agent_id)
        .collect();

    let mut caller_globs = norm_scope.clone();
    for c in &my_claims {
        caller_globs.extend(c.globs.iter().cloned());
    }
    caller_globs.sort();
    caller_globs.dedup();

    // Tier 1a: Active claim conflicts overlapping caller scope or held exclusive claims.
    // Each own claim is checked with its own carve-outs, so a path the caller released to
    // a peer (accept-release, release-part) is not reported back as a conflict.
    let mut conflicts: Vec<Conflict> = Vec::new();
    let mut add_conflicts = |found: Vec<Conflict>| {
        for c in found {
            match conflicts.iter_mut().find(|k| k.claim_id == c.claim_id) {
                Some(known) => {
                    for g in c.overlapping_globs {
                        if !known.overlapping_globs.contains(&g) {
                            known.overlapping_globs.push(g);
                        }
                    }
                }
                None => conflicts.push(c),
            }
        }
    };
    if !norm_scope.is_empty() {
        add_conflicts(store.find_conflicts_for_globs(&req.agent_id, &norm_scope, "exclusive")?);
    }
    for c in my_claims.iter().filter(|c| c.mode != "shared") {
        add_conflicts(store.find_conflicts_for_globs_excluding(
            &req.agent_id,
            &c.globs,
            &c.exclusions,
            "exclusive",
        )?);
    }

    // Tier 1b & Tier 5: Partition active facts into pinned invariants (Tier 1) and normal facts (Tier 5).
    let active_facts = store.list_active_facts()?;
    let mut pinned_facts: Vec<BriefFact> = Vec::new();
    let mut unpinned_raw: Vec<(u8, Fact)> = Vec::new();
    let mut cross_peer_pinned_facts = 0usize;
    let mut pin_ids: Vec<String> = Vec::new();

    for f in active_facts {
        if f.pinned {
            if f.author != req.agent_id {
                cross_peer_pinned_facts += 1;
            }
            pin_ids.push(f.id.clone());
            pinned_facts.push(BriefFact {
                key: f.key,
                statement: f.statement,
                pinned: true,
                doc_refs: f.doc_refs,
                evidence: f.evidence,
            });
        } else {
            let prio = if !caller_globs.is_empty()
                && f.scope
                    .iter()
                    .any(|fs| caller_globs.iter().any(|cg| globs_overlap(fs, cg)))
            {
                0
            } else if f.scope.is_empty() {
                1
            } else {
                2
            };
            unpinned_raw.push((prio, f));
        }
    }
    unpinned_raw.sort_by(|a, b| {
        a.0.cmp(&b.0)
            .then_with(|| b.1.created_at.cmp(&a.1.created_at))
    });

    // Tier 1c & Tier 2: Proposals partitioned into `needs_human` (Tier 1) vs `open` (Tier 2).
    let open_props_raw = store.list_proposals(true)?;
    let mut tier1_needs_human: Vec<BriefProposal> = Vec::new();
    let mut tier2_proposals: Vec<BriefProposal> = Vec::new();
    // thread id -> "the caller still has to vote", for every proposal that is still open.
    let mut open_proposal_threads: BTreeMap<String, bool> = BTreeMap::new();
    let proposals_listed = mode == "full" || cursor == 0;
    for p in open_props_raw {
        open_proposal_threads.insert(
            p.thread_id.clone(),
            !p.votes.iter().any(|v| v.agent_id == req.agent_id),
        );
        let mut bp = to_brief_proposal(&p);
        // Whoever still has to vote gets the text they are voting on.
        if !p.votes.iter().any(|v| v.agent_id == req.agent_id) {
            bp.body = Some(clip_chars(&p.body, 600));
        }
        if p.status == "needs_human" {
            tier1_needs_human.push(bp);
        } else if mode == "full" || cursor == 0 {
            tier2_proposals.push(bp);
        }
    }

    // Messages since cursor (excluding seqs already delivered and marked read in message_reads).
    let read_seqs = store.list_read_message_seqs(&req.agent_id, cursor)?;
    let all_new_msgs = store.list_messages_since(cursor)?;
    let relevant_msgs: Vec<Message> = all_new_msgs
        .into_iter()
        .filter(|m| is_message_relevant(m, &req.agent_id) && !read_seqs.contains(&m.seq))
        .collect();

    let mut tier1_blockers: Vec<BriefMessage> = Vec::new();
    let mut tier2_direct: Vec<BriefMessage> = Vec::new();
    let mut tier4_broadcast_raw: Vec<(BriefMessage, String)> = Vec::new();
    let mut folded_superseded_seqs: Vec<i64> = Vec::new();
    let unread_seq_set: BTreeSet<i64> = relevant_msgs.iter().map(|m| m.seq).collect();

    for m in relevant_msgs {
        if m.retracted_by.is_some()
            || m.corrected_by
                .is_some_and(|corr| unread_seq_set.contains(&corr))
        {
            folded_superseded_seqs.push(m.seq);
            continue;
        }
        // The message that announces a proposal repeats the proposal. Show one of them:
        // the proposal section when this brief lists proposals, the message otherwise,
        // and neither once the vote is cast or the proposal is closed.
        if is_proposal_announcement(&m) {
            let awaiting_my_vote = m
                .thread_id
                .as_ref()
                .and_then(|t| open_proposal_threads.get(t))
                .copied();
            if proposals_listed || awaiting_my_vote != Some(true) {
                folded_superseded_seqs.push(m.seq);
                continue;
            }
        }
        // Same for a release request: its own section carries it while it is pending, and
        // once it is answered or expired the announcement has nothing left to ask.
        if release_request_announcement_id(&m).is_some() {
            folded_superseded_seqs.push(m.seq);
            continue;
        }
        let directed_to_me = m.to.iter().any(|t| is_direct_target(t, &req.agent_id));
        let updates_already_read = m
            .corrects
            .iter()
            .chain(m.retracts.iter())
            .any(|&orig_seq| cursor >= orig_seq || read_seqs.contains(&orig_seq));
        let created_at = m.created_at.clone();
        let bm = to_brief_message(m);
        if (directed_to_me && bm.kind == "blocker") || bm.kind == "intent" {
            tier1_blockers.push(bm);
        } else if directed_to_me || updates_already_read || bm.kind == "request" {
            // A broadcast request (a proposal waiting for votes, an ask to everyone) needs an
            // answer, so it travels with the direct messages and is never dropped as old news.
            tier2_direct.push(bm);
        } else {
            tier4_broadcast_raw.push((bm, created_at));
        }
    }

    let mut older_broadcasts_omitted: usize = 0;
    let mut skipped_broadcast_seqs: Vec<i64> = Vec::new();
    if is_fresh_cursor && !tier4_broadcast_raw.is_empty() {
        if config.brief.initial_broadcast_hours > 0 {
            let cutoff = now_utc() - chrono::Duration::hours(config.brief.initial_broadcast_hours);
            let mut kept = Vec::with_capacity(tier4_broadcast_raw.len());
            for (bm, created_at) in tier4_broadcast_raw {
                let recent = parse_ts(&created_at).is_ok_and(|ts| ts >= cutoff);
                if recent {
                    kept.push((bm, created_at));
                } else {
                    skipped_broadcast_seqs.push(bm.seq);
                    older_broadcasts_omitted += 1;
                }
            }
            tier4_broadcast_raw = kept;
        }
        let cap = config.brief.initial_broadcast_limit;
        if tier4_broadcast_raw.len() > cap {
            let drop_count = tier4_broadcast_raw.len() - cap;
            for (bm, _) in tier4_broadcast_raw.drain(..drop_count) {
                skipped_broadcast_seqs.push(bm.seq);
                older_broadcasts_omitted += 1;
            }
        }
    }
    let tier4_broadcast: Vec<BriefMessage> =
        tier4_broadcast_raw.into_iter().map(|(bm, _)| bm).collect();

    // Tier 2b: Pending handoffs.
    let mut pending_handoffs_raw = store.list_handoffs(true)?;
    pending_handoffs_raw.sort_by_key(|h| {
        let direct =
            h.to.as_deref()
                .is_some_and(|t| is_direct_target(t, &req.agent_id));
        let task_match = req.task_id.is_some() && req.task_id == h.task_id;
        let branch_match = req.branch.is_some() && req.branch == h.branch;
        (
            !(direct || task_match || branch_match),
            std::cmp::Reverse(h.created_at.clone()),
        )
    });

    let mut all_handoffs: Vec<BriefHandoff> = Vec::new();
    let mut other_pending_handoffs: usize = 0;
    for h in pending_handoffs_raw {
        let incoming_to_me = h.from != req.agent_id
            && h.to
                .as_deref()
                .is_none_or(|t| is_direct_target(t, &req.agent_id));
        if incoming_to_me {
            all_handoffs.push(BriefHandoff {
                id: h.id,
                from: h.from,
                task_id: h.task_id,
                summary: h.summary,
                remaining: h.remaining,
            });
        } else {
            other_pending_handoffs += 1;
        }
    }

    // Tier 3: Active, stale, and blocked peers. In delta mode, still surface blocked peers
    // so coordinators immediately notice when a peer is waiting on human approval.
    let all_peers: Vec<PeerSummary> = sessions
        .iter()
        .filter(|s| {
            !(mode == "delta" && cursor > 0)
                || (s.status == "blocked" && s.agent_id != req.agent_id)
        })
        .map(|s| {
            let peer_claims = claims
                .iter()
                .filter(|c| c.agent_id == s.agent_id)
                .map(|c| ClaimSummary {
                    globs: c.globs.clone(),
                    exclusions: c.exclusions.clone(),
                    mode: c.mode.clone(),
                    capacity: c.capacity,
                    intent: c.intent.clone(),
                    held_by: c.held_by.clone(),
                })
                .collect();
            PeerSummary {
                agent_id: s.agent_id.clone(),
                harness: s.harness.clone(),
                model: s.model.clone(),
                branch: s.branch.clone(),
                task_id: s.task_id.clone(),
                parent_agent_id: s.parent_agent_id.clone(),
                observer: s.observer,
                status: s.status.clone(),
                blocked_reason: s.blocked_reason.clone(),
                blocked_since: s.blocked_since.clone(),
                claims: peer_claims,
            }
        })
        .collect();

    // Tier 2d, Tier 2e & Tier 4b: Partition incoming requests, caller's own tasks, other open tasks,
    // collapse completed/cancelled tasks to a count, and build a compact board summary.
    let all_tasks_raw = store.list_tasks(true)?;
    let all_sessions_for_board = store.list_sessions(true)?;
    let owner_status_map: BTreeMap<String, String> = all_sessions_for_board
        .into_iter()
        .map(|s| (s.agent_id, s.status))
        .collect();
    let latest_notes_map = store.latest_task_notes_map()?;
    let changed_task_ids: BTreeSet<String> = if cursor > 0 && latest_seq > cursor {
        store.list_task_ids_changed_since(cursor)?
    } else {
        BTreeSet::new()
    };
    let mut all_incoming_requests: Vec<BriefTask> = Vec::new();
    let mut my_tasks: Vec<BriefTask> = Vec::new();
    let mut other_tasks: Vec<BriefTask> = Vec::new();
    let mut done_tasks_count: usize = 0;
    let mut board_counts: BTreeMap<String, usize> = BTreeMap::new();
    let mut board_total_open: usize = 0;
    let mut board_unattended: usize = 0;
    let mut changed_since_cursor: Vec<BriefTask> = Vec::new();
    let mut action_targets: Vec<String> = caller_globs.clone();
    for t in all_tasks_raw {
        let changed_recent = changed_task_ids.contains(&t.id);
        let is_done = t.status == "done" || t.status == "cancelled";
        if is_done {
            done_tasks_count += 1;
        }
        let unattended = !is_done
            && t.owner.as_ref().is_some_and(|o| {
                !matches!(
                    owner_status_map.get(o).map(String::as_str),
                    Some("active" | "stale" | "blocked" | "away")
                )
            });
        let latest_note = latest_notes_map
            .get(&t.id)
            .map(|n| format!("{}: {}", n.author, n.body));
        if !is_done {
            board_total_open += 1;
            if unattended {
                board_unattended += 1;
            }
            *board_counts.entry(t.status.clone()).or_insert(0) += 1;
        }
        let is_incoming = !is_done && is_incoming_request_for(&t, &req.agent_id, &caller_globs);
        let is_mine = !is_done && t.owner.as_deref() == Some(req.agent_id.as_str());
        if is_mine || is_incoming {
            if let Some(ref u) = t.url {
                if !action_targets.contains(u) {
                    action_targets.push(u.clone());
                }
            }
            for s in &t.scope {
                if !action_targets.contains(s) {
                    action_targets.push(s.clone());
                }
            }
        }
        let bt = BriefTask {
            id: t.id,
            kind: t.kind,
            title: t.title,
            status: t.status,
            owner: t.owner,
            scope: t.scope,
            repro_cmd: t.repro_cmd,
            url: t.url,
            ci: t.ci,
            review: t.review,
            writer: t.writer,
            observed_at: t.observed_at,
            owner_only: t.owner_only,
            latest_note,
            unattended,
        };
        if changed_recent && changed_since_cursor.len() < 5 {
            changed_since_cursor.push(bt.clone());
        }
        if is_done {
            continue;
        }
        if is_incoming {
            all_incoming_requests.push(bt);
        } else if mode == "full" || cursor == 0 {
            if is_mine {
                my_tasks.push(bt);
            } else {
                other_tasks.push(bt);
            }
        }
    }
    let board_summary = if board_total_open > 0 || !changed_since_cursor.is_empty() {
        Some(BriefBoardSummary {
            total_open: board_total_open,
            unattended_count: board_unattended,
            counts: board_counts,
            changed_since_cursor,
        })
    } else {
        None
    };
    for a in store.list_actions(None, 50)? {
        if a.actor == req.agent_id && !action_targets.contains(&a.target) {
            action_targets.push(a.target);
        }
    }
    let actions_since = if mode == "delta" && cursor > 0 {
        cursor
    } else {
        0
    };
    let recent_actions: Vec<ActionRecord> = if action_targets.is_empty() {
        Vec::new()
    } else {
        store.list_actions_for_targets(&action_targets, actions_since, 10)?
    };
    let exposed_done_tasks_count = if mode == "full" || cursor == 0 {
        done_tasks_count
    } else {
        0
    };

    // Tier 5: Unpinned facts + scoped reference doc pointers. A delta brief lists only the
    // facts of others that no earlier brief had room for or that were recorded since, oldest
    // first. They have a mark of their own: the read cursor stays behind when a message is
    // left out, and passes a fact that is.
    let only_new_facts = mode == "delta" && cursor > 0;
    let (facts_since, mut new_fact_ids) = match (
        req.since_seq,
        store.hook_mark(&req.agent_id, MARK_BRIEF_FACTS)?,
    ) {
        (since_seq, Some((seen_seq, waiting, _))) => (
            since_seq.filter(|_| only_new_facts).unwrap_or(seen_seq),
            waiting
                .unwrap_or_default()
                .split(',')
                .filter(|id| !id.is_empty())
                .map(str::to_string)
                .collect(),
        ),
        (_, None) if cursor > 0 => (cursor, Vec::new()),
        // Nothing is news in the first brief of an agent.
        (_, None) => (latest_seq, Vec::new()),
    };
    new_fact_ids.extend(store.fact_ids_recorded_between(facts_since, latest_seq, &req.agent_id)?);
    let mut new_fact_order: BTreeMap<String, usize> = BTreeMap::new();
    for (i, id) in new_fact_ids.into_iter().enumerate() {
        new_fact_order.entry(id).or_insert(i);
    }
    if only_new_facts {
        unpinned_raw.retain(|(_, f)| new_fact_order.contains_key(&f.id));
        unpinned_raw.sort_by_key(|(_, f)| new_fact_order.get(&f.id).copied());
    }
    let all_facts: Vec<(String, BriefFact)> = unpinned_raw
        .into_iter()
        .map(|(_, f)| {
            let statement = if only_new_facts && f.statement.chars().count() > NEW_FACT_CHARS {
                format!(
                    "{} (cut; `parley status` shows all of it)",
                    clip_chars(&f.statement, NEW_FACT_CHARS)
                )
            } else {
                f.statement
            };
            let fact = BriefFact {
                key: f.key,
                statement,
                pinned: false,
                doc_refs: f.doc_refs,
                evidence: f.evidence,
            };
            (f.id, fact)
        })
        .collect();

    let all_relevant_docs: Vec<DocRef> = if mode == "delta" && cursor > 0 {
        Vec::new()
    } else {
        select_relevant_docs(config, &caller_globs)
    };
    let docs_filtered = if mode == "delta" && cursor > 0 {
        0
    } else {
        config.docs.len().saturating_sub(all_relevant_docs.len())
    };

    // Tier 6: Git Reality Reconciliation (scoped strictly to caller + active/stale peer worktrees).
    let facts_for_reality = store.list_active_facts()?;
    let mut all_reality = compute_reality_warnings(
        store,
        config,
        git,
        &req.agent_id,
        &req.worktree,
        &sessions,
        &claims,
        &facts_for_reality,
    );
    if latest_seq > cursor {
        for (owner, globs, expired_at) in store.expired_claims_since(cursor)? {
            if owner != req.agent_id && !caller_globs.is_empty() {
                let overlapping: Vec<String> = globs
                    .into_iter()
                    .filter(|g| caller_globs.iter().any(|cg| globs_overlap(g, cg)))
                    .collect();
                if !overlapping.is_empty() {
                    let total_count = overlapping.len();
                    all_reality.push(RealityWarning {
                        kind: "peer_claim_expired".to_string(),
                        worktree: None,
                        paths: overlapping.into_iter().take(10).collect(),
                        total_count,
                        detail: Some(format!(
                            "peer `{owner}` claim expired at {expired_at}; scope is now free"
                        )),
                    });
                }
            }
        }
    }

    let mut lost_claim_ids: Vec<String> = Vec::new();
    let mut lost_claim_warnings: Vec<RealityWarning> = Vec::new();
    for (lost, ended_at) in store.list_unreported_lost_claims_for_agent(&req.agent_id)? {
        let mut holders: Vec<String> = Vec::new();
        for active in &claims {
            if active.agent_id == req.agent_id
                || (active.status != "active" && active.status != "stale")
            {
                continue;
            }
            let overlaps = !crate::util::globs_overlap_with_exclusions(
                &lost.globs,
                &lost.exclusions,
                &active.globs,
                &active.exclusions,
            )
            .is_empty();
            if overlaps {
                let desc = match active
                    .intent
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    Some(intent) => format!("`{}` (intent: {intent})", active.agent_id),
                    None => format!("`{}`", active.agent_id),
                };
                if !holders.contains(&desc) {
                    holders.push(desc);
                }
            }
        }
        let detail = if holders.is_empty() {
            format!(
                "your claim on [{}] {} at {ended_at}; scope is free — re-claim if work is still active",
                lost.globs.join(", "),
                lost.status
            )
        } else {
            format!(
                "your claim on [{}] {} at {ended_at}; now held by {}",
                lost.globs.join(", "),
                lost.status,
                holders.join(", ")
            )
        };
        let total_count = lost.globs.len();
        lost_claim_warnings.push(RealityWarning {
            kind: "claim_expired".to_string(),
            worktree: None,
            paths: lost.globs.into_iter().take(10).collect(),
            total_count,
            detail: Some(detail),
        });
        lost_claim_ids.push(lost.id);
    }

    // A delta brief repeats the pinned invariants only when the set changed since this
    // session last saw it; they are otherwise a fixed cost on every call.
    pin_ids.sort();
    let pins_fingerprint = format!("{}|{}", caller_session.joined_at, pin_ids.join(","));
    let mut pinned_unchanged = 0usize;
    if mode == "delta"
        && cursor > 0
        && !pinned_facts.is_empty()
        && seen_fingerprint(store, &req.agent_id, MARK_BRIEF_PINS)?.as_deref()
            == Some(pins_fingerprint.as_str())
    {
        pinned_unchanged = pinned_facts.len();
        pinned_facts.clear();
        cross_peer_pinned_facts = 0;
    }

    // Token-budgeted assembly.
    let max_tokens = req.max_tokens.unwrap_or_else(|| {
        if mode == "delta" {
            config.brief.delta_max_tokens
        } else {
            config.brief.default_max_tokens
        }
    });

    let mut ws_warnings = lost_claim_warnings;
    let (stopped_peers, orphaned_handoffs, orphaned_requests): (
        Vec<StoppedPeerSummary>,
        Vec<OrphanHandoffSummary>,
        Vec<OrphanRequestSummary>,
    ) = if mode == "full" || cursor == 0 {
        let now = now_utc();
        let orphans = store.list_orphan_pending_handoffs()?;
        if !orphans.is_empty() {
            let preview: Vec<String> = orphans
                .iter()
                .take(3)
                .map(|h| format!("`{}` -> `{}`", h.id, h.to.as_deref().unwrap_or("-")))
                .collect();
            ws_warnings.push(RealityWarning {
                kind: "orphan_handoffs".to_string(),
                worktree: None,
                paths: Vec::new(),
                total_count: orphans.len(),
                detail: Some(format!(
                    "{} orphan pending handoff(s) addressed to unknown recipient(s): {} (retarget with `parley handoff amend <id> --to <agent>` or `dismiss`)",
                    orphans.len(),
                    preview.join(", ")
                )),
            });
        }
        (
            store.list_stopped_peer_summaries(now)?,
            store.list_orphaned_handoffs(now)?,
            store.list_orphaned_requests(now)?,
        )
    } else {
        (Vec::new(), Vec::new(), Vec::new())
    };
    // The remedy it names is a brief that acknowledges, so one that does says nothing.
    if !req.ack {
        if let Some(detail) = store.stale_cursor_detail(&req.agent_id, cursor)? {
            ws_warnings.push(RealityWarning {
                kind: "stale_cursor".to_string(),
                worktree: None,
                paths: Vec::new(),
                total_count: 0,
                detail: Some(detail),
            });
        }
    }
    if !(mode == "delta" && cursor > 0) {
        for warning in &config.warnings {
            ws_warnings.push(RealityWarning {
                kind: "config_warning".to_string(),
                worktree: None,
                paths: Vec::new(),
                total_count: 0,
                detail: Some(warning.clone()),
            });
        }
    }
    ws_warnings.extend(workspace_warnings(
        store,
        &req.agent_id,
        &req.worktree,
        cursor,
        &sessions,
        git.is_some(),
    )?);

    // Same for the shared-worktree notice: once per session unless the sharers change.
    let worktree_fingerprint = ws_warnings
        .iter()
        .find(|w| w.kind == "shared_worktree")
        .map(|w| {
            format!(
                "{}|{}",
                caller_session.joined_at,
                w.detail.as_deref().unwrap_or_default()
            )
        })
        .unwrap_or_default();
    if mode == "delta"
        && cursor > 0
        && !worktree_fingerprint.is_empty()
        && seen_fingerprint(store, &req.agent_id, MARK_BRIEF_WORKTREE)?.as_deref()
            == Some(worktree_fingerprint.as_str())
    {
        ws_warnings.retain(|w| w.kind != "shared_worktree");
    }

    let mut delivered_msg_seqs: Vec<i64> = tier1_blockers.iter().map(|m| m.seq).collect();
    delivered_msg_seqs.extend(folded_superseded_seqs);
    let mut omitted_msg_seqs: Vec<i64> = Vec::new();

    let superseded_handoffs_for_me =
        store.count_superseded_handoffs_for_agent_since(&req.agent_id, cursor)?;

    let open_questions_raw: Vec<BriefMessage> =
        if mode == "full" || cursor == 0 || latest_seq > cursor {
            store
                .list_open_questions(Some(&req.agent_id))?
                .into_iter()
                .filter(|m| release_request_announcement_id(m).is_none())
                .filter(|m| {
                    !is_proposal_announcement(m)
                        || (!proposals_listed
                            && m.thread_id
                                .as_ref()
                                .and_then(|t| open_proposal_threads.get(t))
                                .copied()
                                == Some(true))
                })
                .map(to_brief_message)
                .collect()
        } else {
            Vec::new()
        };

    let release_requests = store.list_pending_release_requests(Some(&req.agent_id))?;
    let mut resource_queues = store.list_resource_queues(true)?;
    let mut shared_resources: Vec<SharedResourceSummary> = Vec::new();
    if !config.shared_resources.is_empty() {
        for (res, cfg) in &config.shared_resources {
            let (summary, _claims, mut sq) =
                crate::shared_pool::summary(res, cfg, durable_root, &req.project_id)?;
            if norm_scope.iter().any(|s| s == res) {
                for h in &summary.holders {
                    if !(h.project_id == req.project_id && h.agent_id == req.agent_id) {
                        conflicts.push(Conflict {
                            claim_id: h.claim_id.clone(),
                            owner: if h.project_id == req.project_id {
                                h.agent_id.clone()
                            } else {
                                format!("{}@{}", h.agent_id, h.project_id)
                            },
                            owner_status: "active".to_string(),
                            mode: "shared".to_string(),
                            branch: None,
                            worktree: format!("shared:{}", h.project_id),
                            overlapping_globs: vec![res.clone()],
                            intent: h.intent.clone(),
                        });
                    }
                }
            }
            shared_resources.push(summary);
            resource_queues.append(&mut sq);
        }
    }
    let holds = if mode == "full" || cursor == 0 {
        store.list_holds(false, None, repo_root)?
    } else {
        Vec::new()
    };

    let mut resp = BriefResponse {
        project_id: req.project_id.clone(),
        agent_id: req.agent_id.clone(),
        mode: mode.clone(),
        cursor,
        next_cursor: latest_seq,
        unread_remaining: 0,
        estimated_tokens: 0,
        truncated: false,
        no_change: false,
        observer: caller_session.observer,
        omitted: BTreeMap::new(),
        conflicts,
        release_requests,
        resource_queues,
        shared_resources,
        holds,
        pinned_facts,
        pinned_unchanged,
        open_proposals: tier1_needs_human,
        peers: Vec::new(),
        stopped_peers,
        orphaned_handoffs,
        orphaned_requests,
        unread_messages: tier1_blockers,
        open_questions: Vec::new(),
        pending_handoffs: Vec::new(),
        other_pending_handoffs,
        superseded_handoffs_for_me,
        incoming_requests: Vec::new(),
        board_summary,
        recent_actions,
        tasks: Vec::new(),
        done_tasks_count: exposed_done_tasks_count,
        facts: Vec::new(),
        relevant_docs: Vec::new(),
        reality_warnings: Vec::new(),
    };

    let mut used_tokens = estimate_json_tokens(&resp).max(40);
    let docs_unbounded_tokens: usize = if mode == "delta" && cursor > 0 {
        0
    } else {
        config.docs.iter().map(estimate_json_tokens).sum()
    };
    let unbounded_tokens = estimate_json_tokens(&resp)
        + ws_warnings.iter().map(estimate_json_tokens).sum::<usize>()
        + tier2_direct.iter().map(estimate_json_tokens).sum::<usize>()
        + tier2_proposals
            .iter()
            .map(estimate_json_tokens)
            .sum::<usize>()
        + all_handoffs.iter().map(estimate_json_tokens).sum::<usize>()
        + all_incoming_requests
            .iter()
            .map(estimate_json_tokens)
            .sum::<usize>()
        + my_tasks.iter().map(estimate_json_tokens).sum::<usize>()
        + all_peers.iter().map(estimate_json_tokens).sum::<usize>()
        + tier4_broadcast
            .iter()
            .map(estimate_json_tokens)
            .sum::<usize>()
        + other_tasks.iter().map(estimate_json_tokens).sum::<usize>()
        + all_facts
            .iter()
            .map(|(_, f)| estimate_json_tokens(f))
            .sum::<usize>()
        + docs_unbounded_tokens
        + all_reality.iter().map(estimate_json_tokens).sum::<usize>();

    // Tier 2a: Direct unread messages. They are what a brief is for, so they come first
    // and carry their own allowance: fixed sections can never push one to the next call.
    let mut direct_used = 0usize;
    for msg in tier2_direct {
        let cost = estimate_json_tokens(&msg);
        if used_tokens + cost <= max_tokens
            || direct_used + cost <= max_tokens
            || resp.unread_messages.is_empty()
        {
            delivered_msg_seqs.push(msg.seq);
            resp.unread_messages.push(msg);
            used_tokens += cost;
            direct_used += cost;
        } else {
            omitted_msg_seqs.push(msg.seq);
            *resp.omitted.entry("messages".to_string()).or_insert(0) += 1;
        }
    }

    // Budgeted workspace warnings after direct messages.
    for rw in ws_warnings {
        let cost = estimate_json_tokens(&rw);
        // A setting that is being ignored is always reported, even when the brief is full.
        if rw.kind == "config_warning" || used_tokens + cost <= max_tokens {
            resp.reality_warnings.push(rw);
            used_tokens += cost;
        } else {
            *resp
                .omitted
                .entry("reality_warnings".to_string())
                .or_insert(0) += 1;
        }
    }

    // Tier 2b: Open proposals.
    for prop in tier2_proposals {
        let cost = estimate_json_tokens(&prop);
        // A proposal waiting for the caller's vote (it carries its text) is never dropped
        // for budget: its announcement was folded into it, so dropping it here would let
        // an acknowledged brief pass over a vote the agent was never shown.
        if used_tokens + cost <= max_tokens || prop.body.is_some() {
            resp.open_proposals.push(prop);
            used_tokens += cost;
        } else {
            *resp.omitted.entry("proposals".to_string()).or_insert(0) += 1;
        }
    }

    // Tier 2c: Pending handoffs.
    for h in all_handoffs {
        let cost = estimate_json_tokens(&h);
        if used_tokens + cost <= max_tokens {
            resp.pending_handoffs.push(h);
            used_tokens += cost;
        } else {
            *resp.omitted.entry("handoffs".to_string()).or_insert(0) += 1;
        }
    }

    // Tier 2d: Incoming cross-lane requests targeting caller's lane or ownership.
    for req_task in all_incoming_requests {
        let cost = estimate_json_tokens(&req_task);
        if used_tokens + cost <= max_tokens {
            resp.incoming_requests.push(req_task);
            used_tokens += cost;
        } else {
            *resp
                .omitted
                .entry("incoming_requests".to_string())
                .or_insert(0) += 1;
        }
    }

    // Tier 2e: Caller's own open tasks (prioritized before peers and general tasks).
    for t in my_tasks {
        let cost = estimate_json_tokens(&t);
        if used_tokens + cost <= max_tokens {
            resp.tasks.push(t);
            used_tokens += cost;
        } else {
            *resp.omitted.entry("tasks".to_string()).or_insert(0) += 1;
        }
    }

    // Tier 2f: Unanswered open questions & request messages addressed to caller.
    for q in open_questions_raw {
        // Already in this brief as an unread message: flag it there, do not repeat it.
        if let Some(unread) = resp.unread_messages.iter_mut().find(|m| m.seq == q.seq) {
            unread.awaits_reply = true;
            continue;
        }
        let cost = estimate_json_tokens(&q);
        if used_tokens + cost <= max_tokens {
            resp.open_questions.push(q);
            used_tokens += cost;
        } else {
            *resp
                .omitted
                .entry("open_questions".to_string())
                .or_insert(0) += 1;
        }
    }

    // Tier 3: Peers.
    for p in all_peers {
        let cost = estimate_json_tokens(&p);
        if used_tokens + cost <= max_tokens {
            resp.peers.push(p);
            used_tokens += cost;
        } else {
            *resp.omitted.entry("peers".to_string()).or_insert(0) += 1;
        }
    }

    // Tier 4a: Broadcast / topic messages, oldest first. One that does not fit stays unread,
    // and so does everything after it, so the next brief continues exactly there.
    let mut budget_spent = false;
    for msg in tier4_broadcast {
        // Already listed as an open question in this brief: delivered, not repeated.
        if resp.open_questions.iter().any(|q| q.seq == msg.seq) {
            delivered_msg_seqs.push(msg.seq);
            continue;
        }
        let cost = estimate_json_tokens(&msg);
        // Every brief carries at least one message, so a backlog always shrinks.
        let allow_first = resp.unread_messages.is_empty();
        if !budget_spent && (used_tokens + cost <= max_tokens || allow_first) {
            used_tokens += cost;
            delivered_msg_seqs.push(msg.seq);
            resp.unread_messages.push(msg);
        } else {
            budget_spent = true;
            omitted_msg_seqs.push(msg.seq);
            *resp.omitted.entry("messages".to_string()).or_insert(0) += 1;
        }
    }
    if older_broadcasts_omitted > 0 {
        *resp
            .omitted
            .entry("older_broadcasts".to_string())
            .or_insert(0) += older_broadcasts_omitted;
    }

    // Tier 4b: Remaining open tasks.
    for t in other_tasks {
        let cost = estimate_json_tokens(&t);
        if used_tokens + cost <= max_tokens {
            resp.tasks.push(t);
            used_tokens += cost;
        } else {
            *resp.omitted.entry("tasks".to_string()).or_insert(0) += 1;
        }
    }

    // Tier 5a: Non-pinned active facts. A new one that does not fit waits for the next delta
    // brief, and a delta brief without a message carries at least one, so none waits forever.
    let mut waiting_facts: Vec<String> = Vec::new();
    for (id, f) in all_facts {
        let cost = estimate_json_tokens(&f);
        let allow_first =
            only_new_facts && resp.facts.is_empty() && resp.unread_messages.is_empty();
        if used_tokens + cost <= max_tokens || allow_first {
            resp.facts.push(f);
            used_tokens += cost;
        } else {
            if new_fact_order.contains_key(&id) {
                waiting_facts.push(id);
            }
            *resp.omitted.entry("facts".to_string()).or_insert(0) += 1;
        }
    }

    // Tier 5b: Scoped shared reference doc pointers (~20 tokens each).
    for d in all_relevant_docs {
        let cost = estimate_json_tokens(&d);
        if used_tokens + cost <= max_tokens {
            resp.relevant_docs.push(d);
            used_tokens += cost;
        } else {
            *resp.omitted.entry("docs".to_string()).or_insert(0) += 1;
        }
    }

    // Tier 6: Git reality warnings.
    for rw in all_reality {
        let cost = estimate_json_tokens(&rw);
        if used_tokens + cost <= max_tokens {
            resp.reality_warnings.push(rw);
            used_tokens += cost;
        } else {
            *resp
                .omitted
                .entry("reality_warnings".to_string())
                .or_insert(0) += 1;
        }
    }

    resp.unread_remaining = omitted_msg_seqs.len();
    let safe_next_cursor = if let Some(&min_omitted) = omitted_msg_seqs.iter().min() {
        (min_omitted - 1).max(cursor)
    } else {
        latest_seq.max(cursor)
    };
    resp.next_cursor = safe_next_cursor;
    resp.truncated = !resp.omitted.is_empty();
    resp.estimated_tokens = estimate_json_tokens(&resp);

    let cross_peer_messages = resp
        .unread_messages
        .iter()
        .filter(|m| m.from != req.agent_id)
        .count();
    let cross_peer_handoffs = resp
        .pending_handoffs
        .iter()
        .filter(|h| h.from != req.agent_id)
        .count();
    let empty_brief = mode == "delta"
        && resp.conflicts.is_empty()
        && resp.release_requests.is_empty()
        && resp.resource_queues.is_empty()
        && resp
            .shared_resources
            .iter()
            .all(|s| s.holders.is_empty() && s.queue.is_empty())
        && resp.open_proposals.is_empty()
        && resp.unread_messages.is_empty()
        && resp.pending_handoffs.is_empty()
        && resp.incoming_requests.is_empty()
        && resp
            .board_summary
            .as_ref()
            .is_none_or(|b| b.changed_since_cursor.is_empty())
        && resp.recent_actions.is_empty()
        && resp.facts.is_empty()
        && resp.reality_warnings.is_empty();
    // Pins still present here are new to this session (unchanged ones were dropped above),
    // so a brief that carries any is never "no change".
    let is_no_change = empty_brief
        && cursor > 0
        && resp.pinned_facts.is_empty()
        && resp.other_pending_handoffs == 0
        && resp.superseded_handoffs_for_me == 0
        && resp.unread_remaining == 0
        && resp.open_questions.is_empty()
        && !resp
            .peers
            .iter()
            .any(|p| p.status == "blocked" && p.agent_id != req.agent_id);
    if is_no_change {
        resp.no_change = true;
        resp.pinned_facts.clear();
        resp.board_summary = None;
        resp.estimated_tokens = estimate_json_tokens(&resp);
    }

    let meta = BriefTelemetryMeta {
        unbounded_tokens: unbounded_tokens.max(resp.estimated_tokens),
        saved_tokens_exact: unbounded_tokens.saturating_sub(resp.estimated_tokens),
        docs_filtered,
        cross_peer_pinned_facts,
        cross_peer_messages,
        cross_peer_handoffs,
        cross_peer_requests: resp.incoming_requests.len(),
        reality_warnings: resp.reality_warnings.len(),
        conflicts_surfaced: resp.conflicts.len(),
        truncated: resp.truncated,
        empty_brief,
    };

    if req.ack {
        waiting_facts.sort_by_key(|id| new_fact_order.get(id).copied());
        store.set_hook_mark(
            &req.agent_id,
            MARK_BRIEF_FACTS,
            latest_seq,
            Some(&waiting_facts.join(",")),
        )?;
        store.set_hook_mark(
            &req.agent_id,
            MARK_BRIEF_PINS,
            latest_seq,
            Some(&pins_fingerprint),
        )?;
        store.set_hook_mark(
            &req.agent_id,
            MARK_BRIEF_WORKTREE,
            latest_seq,
            Some(&worktree_fingerprint),
        )?;
        if !lost_claim_ids.is_empty() {
            store.mark_claim_losses_reported(&lost_claim_ids)?;
        }
        if omitted_msg_seqs.is_empty() {
            if latest_seq > cursor {
                store.advance_cursor(&req.agent_id, latest_seq)?;
                store.prune_message_reads(&req.agent_id, latest_seq)?;
            }
        } else {
            let mut acked_seqs = delivered_msg_seqs;
            acked_seqs.extend(skipped_broadcast_seqs);
            let applied = store.ack_delivered_messages(&req.agent_id, &acked_seqs, latest_seq)?;
            resp.next_cursor = applied;
        }
    }

    if mode == "full" {
        let md = format_brief_markdown(&resp);
        store.write_brief_md_projection(&md);
    }

    Ok((resp, meta))
}

/// `hook_marks` surfaces remembering which fixed sections a session has already been shown.
const MARK_BRIEF_PINS: &str = "brief_pins";
const MARK_BRIEF_WORKTREE: &str = "brief_worktree";
/// Up to which event new facts were looked at, and the ids of those that did not fit.
const MARK_BRIEF_FACTS: &str = "brief_facts";

/// How much of a new fact a delta brief shows. A ratified proposal becomes a fact with its
/// whole text, which would fill the brief.
const NEW_FACT_CHARS: usize = 400;

fn seen_fingerprint(
    store: &Store,
    agent_id: &str,
    surface: &str,
) -> Result<Option<String>, AppError> {
    Ok(store
        .hook_mark(agent_id, surface)?
        .and_then(|(_, fp, _)| fp))
}

/// The `request` broadcast that `parley_propose create` posts to open the proposal thread.
fn is_proposal_announcement(m: &Message) -> bool {
    m.kind == "request"
        && m.thread_id
            .as_deref()
            .is_some_and(|t| t.starts_with("prop-"))
        && m.body.starts_with("Proposal `")
}

/// The direct `request` that `parley claim --request-release` sends to the claim owner;
/// returns the release request id it announces.
fn release_request_announcement_id(m: &Message) -> Option<&str> {
    if m.kind != "request" {
        return None;
    }
    let rest = m.body.strip_prefix("Release request `")?;
    let (id, tail) = rest.split_once('`')?;
    tail.starts_with(" for claim `").then_some(id)
}

fn to_brief_proposal(p: &Proposal) -> BriefProposal {
    let summary = p
        .votes
        .iter()
        .map(|v| format!("{}:{}", v.agent_id, v.stance))
        .collect::<Vec<_>>()
        .join(", ");
    BriefProposal {
        id: p.id.clone(),
        key: p.key.clone(),
        title: p.title.clone(),
        status: p.status.clone(),
        round: p.round,
        max_rounds: p.max_rounds,
        author: p.author.clone(),
        thread_id: p.thread_id.clone(),
        votes_summary: summary,
        body: None,
    }
}

fn clip_chars(text: &str, max: usize) -> String {
    let text = text.trim();
    if text.chars().count() <= max {
        text.to_string()
    } else {
        let mut out: String = text.chars().take(max).collect();
        out.push('…');
        out
    }
}

fn select_relevant_docs(config: &Config, caller_globs: &[String]) -> Vec<DocRef> {
    let mut scoped = Vec::new();
    let mut global = Vec::new();
    for doc in &config.docs {
        if doc.scope.is_empty() {
            global.push(doc.clone());
        } else if !caller_globs.is_empty()
            && doc
                .scope
                .iter()
                .any(|ds| caller_globs.iter().any(|cg| globs_overlap(ds, cg)))
        {
            scoped.push(doc.clone());
        }
    }
    scoped.extend(global);
    scoped
}

fn estimate_json_tokens<T: serde::Serialize>(val: &T) -> usize {
    serde_json::to_string(val)
        .map(|s| estimate_tokens(&s))
        .unwrap_or(0)
}

fn is_direct_target(target: &str, agent_id: &str) -> bool {
    let trimmed = target.trim();
    trimmed == format!("@{agent_id}") || trimmed == agent_id
}

fn is_incoming_request_for(t: &Task, agent_id: &str, caller_globs: &[String]) -> bool {
    if t.kind != "request" {
        return false;
    }
    if t.owner.as_deref() == Some(agent_id) {
        return true;
    }
    if t.owner.is_none() && t.updated_by != agent_id {
        return t
            .scope
            .iter()
            .any(|s| caller_globs.iter().any(|g| globs_overlap(s, g)));
    }
    false
}

fn is_message_relevant(m: &Message, agent_id: &str) -> bool {
    if m.from == agent_id {
        return false;
    }
    m.to.iter().any(|t| {
        let trimmed = t.trim();
        trimmed == "#all" || trimmed.starts_with('#') || is_direct_target(trimmed, agent_id)
    })
}

/// Warnings about the caller's checkout itself: its branch was switched since the
/// caller last acknowledged a brief, or other live sessions share the same worktree
/// (so `git checkout` / commits by one agent land on the others).
fn workspace_warnings(
    store: &Store,
    my_agent_id: &str,
    my_worktree: &str,
    cursor: i64,
    sessions: &[Session],
    has_git_worktree: bool,
) -> Result<Vec<RealityWarning>, AppError> {
    let mut warnings = Vec::new();

    let changes = store.branch_changes_since(my_agent_id, cursor)?;
    if let (Some((first_from, _)), Some((_, last_to))) = (changes.first(), changes.last()) {
        let show = |b: &Option<String>| b.clone().unwrap_or_else(|| "(detached)".to_string());
        warnings.push(RealityWarning {
            kind: "branch_changed".to_string(),
            worktree: Some(my_worktree.to_string()),
            paths: Vec::new(),
            total_count: 0,
            detail: Some(format!(
                "branch changed from `{}` to `{}` since your last brief; verify before committing",
                show(first_from),
                show(last_to)
            )),
        });
    }

    if has_git_worktree {
        let my_canon = canonical_str(my_worktree);
        let sharers: Vec<String> = sessions
            .iter()
            .filter(|s| s.agent_id != my_agent_id)
            // The person at `parley watch` reads; they do not check out or commit.
            .filter(|s| s.harness != "human")
            .filter(|s| s.status == "active" || s.status == "stale")
            .filter(|s| canonical_str(&s.worktree) == my_canon)
            .map(|s| s.agent_id.clone())
            .collect();
        if !sharers.is_empty() {
            let n = sharers.len();
            warnings.push(RealityWarning {
                kind: "shared_worktree".to_string(),
                worktree: Some(my_worktree.to_string()),
                paths: Vec::new(),
                total_count: 0,
                detail: Some(format!(
                    "{n} other active session(s) share this worktree: {}; a checkout or commit by one affects all. Prefer separate `git worktree`s",
                    sharers.join(", ")
                )),
            });
        }
    }

    if let Some(notice) = store.upgrade_notice_for_current_build()? {
        warnings.push(RealityWarning {
            kind: "parley_upgraded".to_string(),
            worktree: None,
            paths: Vec::new(),
            total_count: 0,
            detail: Some(notice),
        });
    }

    Ok(warnings)
}

/// Inspects ONLY the caller's worktree plus worktrees owned by active/stale sessions
/// so repositories with dozens of old historical worktrees stay fast.
#[allow(clippy::too_many_arguments)]
fn compute_reality_warnings(
    store: &Store,
    config: &Config,
    git: Option<&GitContext>,
    my_agent_id: &str,
    my_worktree: &str,
    sessions: &[Session],
    claims: &[Claim],
    facts: &[Fact],
) -> Vec<RealityWarning> {
    let Some(g) = git else {
        return Vec::new();
    };

    let mut warnings = Vec::new();
    let my_canon = canonical_str(my_worktree);

    let mut target_worktrees: BTreeSet<String> = BTreeSet::new();
    target_worktrees.insert(my_worktree.to_string());
    for s in sessions {
        if (s.status == "active" || s.status == "stale") && Path::new(&s.worktree).is_dir() {
            target_worktrees.insert(s.worktree.clone());
        }
    }

    let mut seen_canon: BTreeSet<String> = BTreeSet::new();
    let mut my_dirty_all = Vec::new();

    for wt_str in target_worktrees {
        let wt_canon = canonical_str(&wt_str);
        if !seen_canon.insert(wt_canon.clone()) {
            continue;
        }
        let dirty = if let Some(cached) =
            store.get_cached_git_status(&wt_canon, config.brief.git_cache_ttl_seconds)
        {
            cached
        } else {
            let paths = worktree_dirty_paths(Path::new(&wt_str));
            store.set_cached_git_status(&wt_canon, &paths);
            paths
        };

        let code_dirty: Vec<String> = dirty
            .into_iter()
            .filter(|p| !p.starts_with(".parley/") && !p.starts_with(".agent-sync/"))
            .collect();

        if code_dirty.is_empty() {
            continue;
        }

        if wt_canon == my_canon {
            my_dirty_all = code_dirty.clone();
            let my_active: Vec<&Claim> = claims
                .iter()
                .filter(|c| c.agent_id == my_agent_id && c.status != "expired")
                .collect();

            let unclaimed: Vec<String> = code_dirty
                .into_iter()
                .filter(|p| {
                    !my_active
                        .iter()
                        .any(|c| path_matches_globs_with_exclusions(p, &c.globs, &c.exclusions))
                })
                .collect();
            if !unclaimed.is_empty() {
                let total_count = unclaimed.len();
                warnings.push(RealityWarning {
                    kind: "unclaimed_dirty".to_string(),
                    worktree: Some(wt_str),
                    paths: unclaimed.into_iter().take(10).collect(),
                    total_count,
                    detail: Some(
                        "dirty files in your worktree not covered by your active claims".into(),
                    ),
                });
            }
        } else {
            let foreign_active: Vec<&Claim> = claims
                .iter()
                .filter(|c| canonical_str(&c.worktree) == wt_canon && c.status != "expired")
                .collect();
            let unclaimed: Vec<String> = code_dirty
                .into_iter()
                .filter(|p| {
                    !foreign_active
                        .iter()
                        .any(|c| path_matches_globs_with_exclusions(p, &c.globs, &c.exclusions))
                })
                .collect();
            if !unclaimed.is_empty() {
                let total_count = unclaimed.len();
                warnings.push(RealityWarning {
                    kind: "foreign_dirty".to_string(),
                    worktree: Some(wt_str),
                    paths: unclaimed.into_iter().take(10).collect(),
                    total_count,
                    detail: Some("unclaimed dirty files in active peer worktree".into()),
                });
            }
        }
    }

    for f in facts {
        let Some(ref ev) = f.evidence else {
            continue;
        };
        let Some(ref commit) = ev.commit else {
            continue;
        };
        if f.scope.is_empty() {
            continue;
        }
        let mut touched = changed_files_since_commit(&g.repo_root, commit).unwrap_or_default();
        touched.extend(my_dirty_all.iter().cloned());
        let affected: Vec<String> = touched
            .into_iter()
            .filter(|p| path_matches_any_glob(p, &f.scope))
            .collect();
        if !affected.is_empty() {
            let total_count = affected.len();
            warnings.push(RealityWarning {
                kind: "stale_evidence".to_string(),
                worktree: None,
                paths: affected.into_iter().take(10).collect(),
                total_count,
                detail: Some(format!(
                    "fact `{}` evidence ({commit}) predates changes in scope",
                    f.key
                )),
            });
        }
    }

    warnings
}

fn to_brief_message(m: Message) -> BriefMessage {
    BriefMessage {
        seq: m.seq,
        from: m.from,
        to: m.to,
        kind: m.kind,
        body: m.body,
        thread_id: m.thread_id,
        reply_to: m.reply_to,
        corrects: m.corrects,
        retracts: m.retracts,
        corrected_by: m.corrected_by,
        retracted_by: m.retracted_by,
        awaits_reply: false,
    }
}

pub fn format_msg_correction_tags(
    corrects: &[i64],
    retracts: &[i64],
    corrected_by: Option<i64>,
    retracted_by: Option<i64>,
) -> String {
    let mut parts = Vec::new();
    if !corrects.is_empty() {
        let seqs: Vec<String> = corrects.iter().map(|s| format!("#{s}")).collect();
        parts.push(format!("(corrects {})", seqs.join(", ")));
    }
    if !retracts.is_empty() {
        let seqs: Vec<String> = retracts.iter().map(|s| format!("#{s}")).collect();
        parts.push(format!("(retracts {})", seqs.join(", ")));
    }
    if let Some(c) = corrected_by {
        parts.push(format!("[corrected by #{c}]"));
    }
    if let Some(r) = retracted_by {
        parts.push(format!("[retracted by #{r}]"));
    }
    if parts.is_empty() {
        String::new()
    } else {
        format!(" {}", parts.join(" "))
    }
}

/// Renders `BriefResponse` as compact, high-signal Markdown.
pub fn format_brief_markdown(b: &BriefResponse) -> String {
    if b.no_change {
        return format!("no change since seq {}\n", b.cursor);
    }
    let mut out = String::new();
    let rem_note = if b.unread_remaining > 0 {
        format!(" | {} unread remaining", b.unread_remaining)
    } else {
        String::new()
    };
    out.push_str(&format!(
        "## parley brief (`{}` | project: `{}` | mode: `{}` | cursor: {} -> {} | ~{} tokens{})\n",
        b.agent_id, b.project_id, b.mode, b.cursor, b.next_cursor, b.estimated_tokens, rem_note
    ));
    if b.observer {
        out.push_str("> Observer session: read-only mode (cannot acquire claims; re-run `parley join` without `--observer` to claim/edit).\n");
    }

    if !b.pinned_facts.is_empty() {
        out.push_str("\n### Pinned Invariants\n");
        for f in &b.pinned_facts {
            out.push_str(&format!("- [PIN] `{}`: {}\n", f.key, f.statement));
        }
    } else if b.pinned_unchanged > 0 {
        out.push_str(&format!(
            "\n_{} pinned invariant(s) unchanged and still in force._\n",
            b.pinned_unchanged
        ));
    }

    if !b.conflicts.is_empty() {
        out.push_str("\n### Conflicts\n");
        for c in &b.conflicts {
            out.push_str(&format!(
                "- **{}** ({}, {}): `{}` — {}\n",
                c.owner,
                c.mode,
                c.owner_status,
                c.overlapping_globs.join(", "),
                c.intent.as_deref().unwrap_or("no intent")
            ));
        }
    }

    if !b.release_requests.is_empty() {
        out.push_str("\n### Pending Claim Release Requests\n");
        for r in &b.release_requests {
            out.push_str(&format!(
                "- `{}` from **{}** for claim `{}` ([{}]): {} (expires: {}; `parley claim --accept-release {}` or `--decline-release {}`)\n",
                r.id,
                r.requester,
                r.claim_id,
                r.globs.join(", "),
                r.reason,
                r.expires_at,
                r.id,
                r.id
            ));
        }
    }

    if !b.holds.is_empty() {
        out.push_str("\n### Active Holds\n");
        for h in &b.holds {
            let until = h
                .until_at
                .as_deref()
                .map(|u| format!(", until {u}"))
                .unwrap_or_else(|| ", until cleared".to_string());
            out.push_str(&format!(
                "- `{}` `{}` held by **{}** ({}{until}): {}\n",
                h.id, h.target, h.holder, h.age, h.reason
            ));
        }
    }

    if !b.shared_resources.is_empty() {
        out.push_str("\n### Shared Resources\n");
        for sr in &b.shared_resources {
            let holder_list = if sr.holders.is_empty() {
                "none".to_string()
            } else {
                sr.holders
                    .iter()
                    .map(|h| {
                        let base = if h.project_id == b.project_id {
                            h.agent_id.clone()
                        } else {
                            format!("{}@{}", h.agent_id, h.project_id)
                        };
                        match h.intent.as_deref() {
                            Some(i) => format!("{base} ({i})"),
                            None => base,
                        }
                    })
                    .collect::<Vec<_>>()
                    .join(", ")
            };
            out.push_str(&format!(
                "- `{}` [{}/{} held]: {}; waiting: {}\n",
                sr.resource,
                sr.holders.len(),
                sr.capacity,
                holder_list,
                sr.queue.len()
            ));
        }
    }

    if !b.resource_queues.is_empty() {
        out.push_str("\n### Resource Queues\n");
        for (idx, q) in b.resource_queues.iter().enumerate() {
            out.push_str(&format!(
                "- `{}` **{}** (#{} waiting, cap={}{})\n",
                q.resource,
                q.agent_id,
                idx + 1,
                q.capacity,
                q.intent
                    .as_deref()
                    .map(|i| format!(", intent: {i}"))
                    .unwrap_or_default()
            ));
        }
    }

    let blocked_peers: Vec<&PeerSummary> =
        b.peers.iter().filter(|p| p.status == "blocked").collect();
    if !blocked_peers.is_empty() {
        out.push_str("\n### Blocked on Human\n");
        for p in blocked_peers {
            let reason = p
                .blocked_reason
                .as_deref()
                .unwrap_or("waiting on human input");
            let since = p
                .blocked_since
                .as_deref()
                .map(|t| format!(" (since {t})"))
                .unwrap_or_default();
            out.push_str(&format!("- **{}**: {reason}{since}\n", p.agent_id));
        }
    }

    let needs_human: Vec<&BriefProposal> = b
        .open_proposals
        .iter()
        .filter(|p| p.status == "needs_human")
        .collect();
    if !needs_human.is_empty() {
        out.push_str("\n### Needs Human Decision\n");
        for p in needs_human {
            out.push_str(&format!(
                "- `{}` **{}** (round {}/{}, thread `{}`): [{}]\n",
                p.id, p.title, p.round, p.max_rounds, p.thread_id, p.votes_summary
            ));
        }
    }

    if !b.incoming_requests.is_empty() {
        out.push_str("\n### Incoming Requests\n");
        for t in &b.incoming_requests {
            let scope = if t.scope.is_empty() {
                String::new()
            } else {
                format!(" scope=[{}]", t.scope.join(", "))
            };
            let repro = t
                .repro_cmd
                .as_deref()
                .map(|c| format!(" | repro: `{c}`"))
                .unwrap_or_default();
            out.push_str(&format!(
                "- `{}` [REQ/{}] **{}**{}{}\n",
                t.id, t.status, t.title, scope, repro
            ));
        }
    }

    if !b.open_questions.is_empty() {
        out.push_str("\n### Open Questions & Requests\n");
        for q in &b.open_questions {
            let thread_note = q
                .thread_id
                .as_deref()
                .map(|t| format!(" thread={t}"))
                .unwrap_or_default();
            out.push_str(&format!(
                "- [#{} {}{}] **{}** -> `{}`: {} (reply with `parley msg --answers {} ...` or `parley ack {}`)\n",
                q.seq,
                q.kind,
                thread_note,
                q.from,
                q.to.join(", "),
                q.body,
                q.seq,
                q.seq
            ));
        }
    }

    let older_broadcasts = b.omitted.get("older_broadcasts").copied().unwrap_or(0);
    if !b.unread_messages.is_empty() || older_broadcasts > 0 {
        out.push_str("\n### Unread Messages\n");
        for m in &b.unread_messages {
            let thread_note = m
                .thread_id
                .as_deref()
                .map(|t| format!(" thread={t}"))
                .unwrap_or_default();
            let tags = format_msg_correction_tags(
                &m.corrects,
                &m.retracts,
                m.corrected_by,
                m.retracted_by,
            );
            let reply = if m.awaits_reply {
                format!(
                    " (open: reply with `parley msg --answers {} ...` or `parley ack {}`)",
                    m.seq, m.seq
                )
            } else {
                String::new()
            };
            out.push_str(&format!(
                "- [#{} {}{}] **{}** -> `{}`: {}{tags}{reply}\n",
                m.seq,
                m.kind,
                thread_note,
                m.from,
                m.to.join(", "),
                m.body
            ));
        }
        if older_broadcasts > 0 {
            out.push_str(&format!(
                "- ({older_broadcasts} older broadcast(s) omitted; run `parley wait --since-seq 0 --timeout 1` to read them)\n"
            ));
        }
    }

    let open_only: Vec<&BriefProposal> = b
        .open_proposals
        .iter()
        .filter(|p| p.status != "needs_human")
        .collect();
    if !open_only.is_empty() {
        out.push_str("\n### Open Proposals\n");
        for p in open_only {
            out.push_str(&format!(
                "- `{}` **{}** (round {}/{}, thread `{}`): [{}]\n",
                p.id, p.title, p.round, p.max_rounds, p.thread_id, p.votes_summary
            ));
            if let Some(body) = &p.body {
                out.push_str(&format!(
                    "  - Your vote is pending. Text: {}\n",
                    body.replace('\n', " ")
                ));
            }
        }
    }

    if !b.pending_handoffs.is_empty()
        || b.other_pending_handoffs > 0
        || b.superseded_handoffs_for_me > 0
    {
        out.push_str("\n### Pending Handoffs\n");
        for h in &b.pending_handoffs {
            let task = h.task_id.as_deref().unwrap_or("-");
            out.push_str(&format!(
                "- `{}` from **{}** (task `{}`): {}\n",
                h.id, h.from, task, h.summary
            ));
            if !h.remaining.is_empty() {
                out.push_str(&format!("  - Remaining: {}\n", h.remaining.join("; ")));
            }
        }
        if b.other_pending_handoffs > 0 {
            out.push_str(&format!(
                "- ({} other pending handoff(s) not addressed to `{}`; inspect with `parley handoff list`)\n",
                b.other_pending_handoffs, b.agent_id
            ));
        }
        if b.superseded_handoffs_for_me > 0 {
            out.push_str(&format!(
                "- ({} handoff(s) for you were replaced since seq {})\n",
                b.superseded_handoffs_for_me, b.cursor
            ));
        }
    }

    if !b.peers.is_empty() {
        out.push_str("\n### Active Peers\n");
        for p in &b.peers {
            let branch = p.branch.as_deref().unwrap_or("-");
            let task = p.task_id.as_deref().unwrap_or("-");
            let claims_str = if p.claims.is_empty() {
                "no claims".to_string()
            } else {
                p.claims
                    .iter()
                    .map(|c| {
                        let hb = c
                            .held_by
                            .as_deref()
                            .map(|h| format!(" held_by={h}"))
                            .unwrap_or_default();
                        let cap = c.capacity.map(|n| format!(" cap={n}")).unwrap_or_default();
                        let excl = if c.exclusions.is_empty() {
                            String::new()
                        } else {
                            format!(" excl=[{}]", c.exclusions.join(","))
                        };
                        format!("{} [{}{cap}{hb}{excl}]", c.globs.join(","), c.mode)
                    })
                    .collect::<Vec<_>>()
                    .join("; ")
            };
            let obs_note = if p.observer { " [observer]" } else { "" };
            let blk_note = p
                .blocked_reason
                .as_deref()
                .map(|r| {
                    if p.status == "away" {
                        format!(", away: `{r}`")
                    } else {
                        format!(", blocked: `{r}`")
                    }
                })
                .unwrap_or_default();
            out.push_str(&format!(
                "- **{}** ({}{obs_note}, status: `{}`, branch: `{}`, task: `{}`{blk_note}): {}\n",
                p.agent_id, p.harness, p.status, branch, task, claims_str
            ));
        }
    }

    if !b.stopped_peers.is_empty() {
        out.push_str("\n### Stopped Peers\n");
        for sp in &b.stopped_peers {
            let reason = sp
                .reason
                .as_deref()
                .map(|r| format!(": {r}"))
                .unwrap_or_default();
            out.push_str(&format!(
                "- **{}** (stopped {}{reason})\n",
                sp.agent_id, sp.age
            ));
        }
    }

    if !b.orphaned_handoffs.is_empty() {
        out.push_str("\n### Orphaned Handoffs (Stopped/Expired/Unknown Recipients)\n");
        for oh in &b.orphaned_handoffs {
            let task_note = oh
                .task_id
                .as_deref()
                .map(|t| format!(" (task `{t}`)"))
                .unwrap_or_default();
            out.push_str(&format!(
                "- `{}` -> **{}** ({}) from **{}**{task_note}: {}\n",
                oh.id, oh.to, oh.recipient_status, oh.from, oh.summary
            ));
        }
    }

    if !b.orphaned_requests.is_empty() {
        out.push_str("\n### Unanswered Requests to Stopped/Expired Peers\n");
        for orq in &b.orphaned_requests {
            out.push_str(&format!(
                "- `#{}` from **{}** -> {} ({}): {}\n",
                orq.seq,
                orq.from,
                orq.to.join(", "),
                orq.recipient_status,
                orq.body_preview
            ));
        }
    }

    if let Some(ref bs) = b.board_summary {
        let cols: Vec<String> = bs.counts.iter().map(|(k, v)| format!("{k}={v}")).collect();
        let unatt = if bs.unattended_count > 0 {
            format!(", {} unattended", bs.unattended_count)
        } else {
            String::new()
        };
        out.push_str(&format!(
            "\n### Task Board ({} open{unatt}: {})\n",
            bs.total_open,
            if cols.is_empty() {
                "none".to_string()
            } else {
                cols.join(", ")
            }
        ));
        for t in &bs.changed_since_cursor {
            let owner = t.owner.as_deref().unwrap_or("unassigned");
            let unatt_tag = if t.unattended { " [unattended]" } else { "" };
            let note = t
                .latest_note
                .as_deref()
                .map(|n| format!(" — {n}"))
                .unwrap_or_default();
            out.push_str(&format!(
                "- [changed] `{}` [{}] **{}** (owner: {owner}{unatt_tag}){note}\n",
                t.id, t.status, t.title
            ));
        }
    }

    if !b.recent_actions.is_empty() {
        out.push_str(&format!(
            "\n### Recent External Actions ({})\n",
            b.recent_actions.len()
        ));
        for a in &b.recent_actions {
            let tag = if a.status == "planned" {
                " [planned]"
            } else {
                ""
            };
            let sha = a
                .sha
                .as_deref()
                .map(|s| format!(" sha={s}"))
                .unwrap_or_default();
            let req_note = a
                .by_request
                .as_deref()
                .map(|r| format!(" by_request={r}"))
                .unwrap_or_default();
            let note = a
                .note
                .as_deref()
                .map(|n| format!(" — {n}"))
                .unwrap_or_default();
            out.push_str(&format!(
                "- `#{}` `{}` on `{}` by `{}`{tag}{sha}{req_note}{note}\n",
                a.seq, a.kind, a.target, a.actor
            ));
        }
    }

    if !b.tasks.is_empty() || b.done_tasks_count > 0 {
        out.push_str("\n### Open Tasks & Requests\n");
        for t in &b.tasks {
            let owner = t.owner.as_deref().unwrap_or("unassigned");
            let unatt_tag = if t.unattended { " [unattended]" } else { "" };
            let tag = if t.kind == "request" { "[REQ] " } else { "" };
            let lock = if t.owner_only { " [owner-only]" } else { "" };
            let ci_note =
                t.ci.as_deref()
                    .map(|c| format!(" ci={c}"))
                    .unwrap_or_default();
            let rev_note = t
                .review
                .as_deref()
                .map(|r| format!(" review={r}"))
                .unwrap_or_default();
            let repro = t
                .repro_cmd
                .as_deref()
                .map(|c| format!(" | repro: `{c}`"))
                .unwrap_or_default();
            let note = t
                .latest_note
                .as_deref()
                .map(|n| format!(" — {n}"))
                .unwrap_or_default();
            out.push_str(&format!(
                "- `{}` {tag}[{}] **{}** (owner: {owner}{unatt_tag}{ci_note}{rev_note}){lock}{repro}{note}\n",
                t.id, t.status, t.title
            ));
        }
        if b.done_tasks_count > 0 {
            out.push_str(&format!(
                "- ({} completed task(s) collapsed; inspect with `parley task list --all`)\n",
                b.done_tasks_count
            ));
        }
    }

    if !b.facts.is_empty() {
        out.push_str(if b.mode == "delta" && b.cursor > 0 {
            "\n### New Facts\n"
        } else {
            "\n### Active Facts\n"
        });
        for f in &b.facts {
            let docs = if f.doc_refs.is_empty() {
                String::new()
            } else {
                format!(" (docs: `{}`)", f.doc_refs.join(", "))
            };
            out.push_str(&format!("- `{}`: {}{}\n", f.key, f.statement, docs));
        }
    }

    if !b.relevant_docs.is_empty() {
        out.push_str("\n### Reference Docs (Read On Demand)\n");
        for d in &b.relevant_docs {
            let sec = d
                .section
                .as_deref()
                .map(|s| format!("#{s}"))
                .unwrap_or_default();
            out.push_str(&format!("- `{}{}` — {}\n", d.path, sec, d.summary));
        }
    }

    if !b.reality_warnings.is_empty() {
        out.push_str("\n### Git Reality Warnings\n");
        for w in &b.reality_warnings {
            let wt = w.worktree.as_deref().unwrap_or("repo");
            if w.paths.is_empty() && w.total_count == 0 {
                out.push_str(&format!(
                    "- `{}` ({}): {}\n",
                    w.kind,
                    wt,
                    w.detail.as_deref().unwrap_or("")
                ));
                continue;
            }
            out.push_str(&format!(
                "- `{}` ({}, {} files): `{}`{}\n",
                w.kind,
                wt,
                w.total_count,
                w.paths.join(", "),
                w.detail
                    .as_deref()
                    .map(|d| format!(" — {d}"))
                    .unwrap_or_default()
            ));
        }
    }

    if b.truncated {
        let omitted_str: Vec<String> = b.omitted.iter().map(|(k, v)| format!("{k}: {v}")).collect();
        out.push_str(&format!(
            "\n_Truncated due to token budget; omitted: {}_\n",
            omitted_str.join(", ")
        ));
    }

    out
}
