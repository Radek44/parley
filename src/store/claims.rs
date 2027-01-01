use super::*;
use crate::queue::{QueuePlan, Waiter, SLOT_HOLD_SECONDS};
use crate::util::PathMatcher;

/// Who holds and who waits for a `resource:<slug>` pool of this repository.
struct PoolState {
    /// Holders, with the capacity each of them claimed with.
    holders: BTreeMap<String, Option<u32>>,
    /// In the order they came.
    queue: Vec<QueuedAgent>,
}

struct QueuedAgent {
    agent_id: String,
    capacity: u32,
    waiter: Waiter,
}

impl PoolState {
    /// The smallest capacity anyone in the pool goes by, leaving out `except`.
    fn capacity(&self, except: Option<&str>) -> Option<u32> {
        let held = self.holders.values().flatten().copied();
        let queued = self
            .queue
            .iter()
            .filter(|q| Some(q.agent_id.as_str()) != except)
            .map(|q| q.capacity);
        held.chain(queued).min()
    }

    fn plan(&self, now: DateTime<Utc>) -> QueuePlan {
        let waiters: Vec<Waiter> = self.queue.iter().map(|q| q.waiter.clone()).collect();
        let free = (self.capacity(None).unwrap_or(0) as usize).saturating_sub(self.holders.len());
        crate::queue::plan(&waiters, free, now)
    }
}

/// Why an agent has to wait for a slot.
struct MissingSlot {
    resource: String,
    capacity: u32,
    holders: usize,
    /// A slot is free, but this agent is first in line for it.
    held_for: Option<String>,
}

impl std::fmt::Display for MissingSlot {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let MissingSlot {
            resource,
            capacity,
            holders,
            held_for,
        } = self;
        match held_for {
            Some(agent) => write!(
                f,
                "the free slot of `{resource}` is held for `{agent}`, who is first in the queue"
            ),
            None => write!(f, "`{resource}` is at capacity ({holders}/{capacity} held)"),
        }
    }
}

impl Store {
    pub fn list_claims(&self, include_inactive: bool) -> Result<Vec<Claim>, AppError> {
        let now = now_utc();
        self.sweep_leases(now)?;

        let sql = if include_inactive {
            "SELECT id, agent_id, worktree, globs_json, exclusions_json, mode, capacity, intent, status, ttl_seconds, created_at, lease_expires_at, held_by FROM claims ORDER BY created_at DESC"
        } else {
            "SELECT id, agent_id, worktree, globs_json, exclusions_json, mode, capacity, intent, status, ttl_seconds, created_at, lease_expires_at, held_by FROM claims WHERE status IN ('active', 'stale') ORDER BY created_at DESC"
        };
        let mut stmt = self.conn.prepare(sql)?;
        let rows = stmt
            .query_map([], |row| {
                let globs_json: String = row.get(3)?;
                let exclusions_json: String = row.get(4)?;
                let cap_opt: Option<i64> = row.get(6)?;
                let globs: Vec<String> = serde_json::from_str(&globs_json).unwrap_or_default();
                let exclusions: Vec<String> =
                    serde_json::from_str(&exclusions_json).unwrap_or_default();
                Ok(Claim {
                    id: row.get(0)?,
                    agent_id: row.get(1)?,
                    worktree: row.get(2)?,
                    globs,
                    exclusions,
                    mode: row.get(5)?,
                    capacity: cap_opt.and_then(|v| u32::try_from(v).ok()),
                    intent: row.get(7)?,
                    held_by: row.get(12)?,
                    status: row.get(8)?,
                    ttl_seconds: row.get(9)?,
                    created_at: row.get(10)?,
                    lease_expires_at: row.get(11)?,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;

        let mut stmt_blocked = self
            .conn
            .prepare("SELECT agent_id FROM sessions WHERE status IN ('blocked', 'away')")?;
        let blocked_agents: std::collections::HashSet<String> = stmt_blocked
            .query_map([], |row| row.get(0))?
            .collect::<Result<Vec<_>, _>>()?
            .into_iter()
            .collect();

        let mut out = Vec::new();
        for mut c in rows {
            if blocked_agents.contains(&c.agent_id) && (c.status == "active" || c.status == "stale")
            {
                c.status = "active".to_string();
            } else {
                c.status = self.effective_status(&c.status, &c.lease_expires_at, now);
            }
            if include_inactive || c.status == "active" || c.status == "stale" {
                out.push(c);
            }
        }
        Ok(out)
    }

    /// Finds claim overlaps against other agents' active/stale claims.
    pub fn find_conflicts_for_globs(
        &self,
        agent_id: &str,
        incoming_globs: &[String],
        incoming_mode: &str,
    ) -> Result<Vec<Conflict>, AppError> {
        self.find_conflicts_for_globs_excluding(agent_id, incoming_globs, &[], incoming_mode)
    }

    /// Claims on any of these files, with the files each one covers. The names are taken as they
    /// are: `[` or `*` in the name of a file has no special meaning.
    pub fn claims_on_files(&self, files: &[String]) -> Result<Vec<(Claim, Vec<String>)>, AppError> {
        // Claims whose lease ran out since the last sweep don't count any more.
        self.last_swept_ms.set(None);
        self.sweep_leases(now_utc())?;
        let mut out = Vec::new();
        for claim in self.list_claims(false)? {
            let covers = PathMatcher::new(&claim.globs);
            let except = PathMatcher::new(&claim.exclusions);
            let hit: Vec<String> = files
                .iter()
                .filter(|f| covers.matches(f) && !except.matches(f))
                .cloned()
                .collect();
            if !hit.is_empty() {
                out.push((claim, hit));
            }
        }
        Ok(out)
    }

    /// Like [`Self::find_conflicts_for_globs`], for a scope that has parts carved out of it
    /// (`incoming_exclusions`): another agent's claim on a carved-out path is not a conflict.
    pub fn find_conflicts_for_globs_excluding(
        &self,
        agent_id: &str,
        incoming_globs: &[String],
        incoming_exclusions: &[String],
        incoming_mode: &str,
    ) -> Result<Vec<Conflict>, AppError> {
        let active_claims = self.list_claims(false)?;
        let sessions = self.list_sessions(false)?;
        let mut conflicts = Vec::new();

        for claim in active_claims {
            if claim.agent_id == agent_id || claim.status == "expired" {
                continue;
            }
            if incoming_mode == "shared" && claim.mode == "shared" {
                continue;
            }
            let overlapping = globs_overlap_with_exclusions(
                &claim.globs,
                &claim.exclusions,
                incoming_globs,
                incoming_exclusions,
            );
            if !overlapping.is_empty() {
                let branch = sessions
                    .iter()
                    .find(|s| s.agent_id == claim.agent_id)
                    .and_then(|s| s.branch.clone());
                conflicts.push(Conflict {
                    claim_id: claim.id,
                    owner: claim.agent_id,
                    owner_status: claim.status,
                    mode: claim.mode,
                    branch,
                    worktree: claim.worktree,
                    intent: claim.intent,
                    overlapping_globs: overlapping,
                });
            }
        }
        Ok(conflicts)
    }

    pub fn acquire_claim(
        &self,
        req: ClaimAcquireRequest,
        repo_root: Option<&Path>,
    ) -> Result<ClaimAcquireResult, AppError> {
        if req.globs.is_empty() {
            return Err(AppError::InvalidInput(
                "at least one path/glob, `lane:<slug>`, or `resource:<slug>` is required".into(),
            ));
        }
        for raw in &req.globs {
            let trimmed = raw.trim();
            if matches!(
                trimmed.to_ascii_lowercase().as_str(),
                "list" | "ls" | "show" | "status" | "mine"
            ) {
                return Err(AppError::InvalidInput(format!(
                    "`{trimmed}` looks like a subcommand, not a path/glob; to list claims, run `parley status` (or `parley claim --list`), or pass `./{trimmed}` if you meant a file"
                )));
            }
        }
        let mut mode = req.mode.to_ascii_lowercase();
        if mode != "exclusive" && mode != "shared" {
            return Err(AppError::InvalidInput(format!(
                "invalid claim mode `{mode}`; expected `exclusive` or `shared`"
            )));
        }
        if let Some(cap) = req.capacity {
            if cap < 1 {
                return Err(AppError::InvalidInput(
                    "resource `--capacity` must be >= 1".into(),
                ));
            }
            mode = "shared".to_string();
        }
        if !req.check_only {
            if let Some(sess) = self.get_session(&req.agent_id)? {
                if sess.observer {
                    return Err(AppError::InvalidInput(format!(
                        "session `{}` is in observer mode and cannot acquire claims; re-run `parley join` without `--observer` to claim files",
                        req.agent_id
                    )));
                }
            }
        }

        let norm_globs = self.expand_claim_targets(&req.globs, repo_root)?;
        if req.capacity.is_some() && norm_globs.iter().any(|g| !g.starts_with("resource:")) {
            return Err(AppError::InvalidInput(
                "`--capacity` is only supported on `resource:<slug>` targets".into(),
            ));
        }

        // Check protected path hotspots.
        let mut protected_warnings = Vec::new();
        if !self.config.protected.globs.is_empty() {
            let mut norm_prot = Vec::new();
            for pg in &self.config.protected.globs {
                if let Ok(np) = normalize_repo_path(pg, repo_root) {
                    norm_prot.push(np);
                }
            }
            let mut matched = Vec::new();
            for g in &norm_globs {
                if is_virtual_target(g) {
                    continue;
                }
                for p in &norm_prot {
                    if globs_overlap(g, p) {
                        matched.push(g.clone());
                    }
                }
            }
            matched.sort();
            matched.dedup();
            if !matched.is_empty() {
                let note = self
                    .config
                    .protected
                    .note
                    .as_deref()
                    .unwrap_or("shared/protected hotspot — coordinate before editing");
                protected_warnings.push(format!(
                    "protected path(s) [{}]: {}",
                    matched.join(", "),
                    note
                ));
            }
        }

        // Walks the worktree, so it runs before the store is locked.
        let mut unmatched_warnings = Vec::new();
        if !self.config.lanes.is_empty() {
            for g in &norm_globs {
                let slug = g.strip_prefix("lane:");
                if slug.is_some_and(|s| !self.config.lanes.contains_key(s)) {
                    let known: Vec<&str> = self.config.lanes.keys().map(String::as_str).collect();
                    unmatched_warnings.push(format!(
                        "`{g}` is not in `[lanes]` of the config, so it covers no files; defined lanes: {}",
                        known.join(", ")
                    ));
                }
            }
        }
        if mode == "exclusive" {
            if let Some(root) = repo_root {
                for g in &norm_globs {
                    if !is_virtual_target(g) && !is_url(g) && !glob_matches_repo_path(root, g) {
                        unmatched_warnings.push(format!(
                            "exclusive glob `{g}` matched no existing path in the worktree"
                        ));
                    }
                }
            }
        }

        let decide = |req| {
            self.decide_claim(
                req,
                mode,
                norm_globs,
                protected_warnings,
                unmatched_warnings,
                repo_root,
            )
        };
        if req.check_only {
            return decide(req);
        }
        // The look at who holds what and the save are one step: whoever comes second sees
        // the first one's claim. A refusal is an outcome too, and keeps what was recorded
        // on the way (such as the note to the holder of a hold).
        self.in_write_tx(|| match decide(req) {
            Err(err @ (AppError::InvalidInput(_) | AppError::StrictConflict { .. })) => {
                Ok(Err(err))
            }
            Err(err) => Err(err),
            Ok(res) => Ok(Ok(res)),
        })?
    }

    /// Normalizes targets, and adds the files that a configured `lane:<slug>` stands for.
    fn expand_claim_targets(
        &self,
        targets: &[String],
        repo_root: Option<&Path>,
    ) -> Result<Vec<String>, AppError> {
        let mut out = Vec::with_capacity(targets.len());
        for t in targets {
            let norm = normalize_claim_target(t, repo_root)?;
            if let Some(lane_globs) = norm
                .strip_prefix("lane:")
                .and_then(|slug| self.config.lanes.get(slug))
            {
                for lg in lane_globs {
                    out.push(normalize_repo_path(lg, repo_root)?);
                }
            }
            out.push(norm);
        }
        out.sort();
        out.dedup();
        Ok(out)
    }

    /// Decides on a validated claim request and saves the outcome. Callers other than a
    /// dry run hold the write lock.
    fn decide_claim(
        &self,
        req: ClaimAcquireRequest,
        mode: String,
        norm_globs: Vec<String>,
        protected_warnings: Vec<String>,
        unmatched_warnings: Vec<String>,
        repo_root: Option<&Path>,
    ) -> Result<ClaimAcquireResult, AppError> {
        let now = now_utc();
        // A lease that ran out since the last sweep ends here for good. Otherwise its
        // owner could renew it after someone else got the claim.
        self.last_swept_ms.set(None);
        self.sweep_leases(now)?;

        let expired_external_advisories = self.collect_expired_external_advisories(
            &req.agent_id,
            &norm_globs,
            req.ack_expired,
            now,
        )?;

        let mut warnings = Vec::new();
        let peer_holds =
            self.holds_matching_targets(&norm_globs, Some(&req.agent_id), repo_root)?;
        if !peer_holds.is_empty() {
            let mut summary_parts = Vec::new();
            let mut notified_holders = BTreeSet::new();
            for h in &peer_holds {
                summary_parts.push(format!(
                    "`{}` on `{}` held by @{} ({}: {})",
                    h.id, h.target, h.holder, h.age, h.reason
                ));
                if !req.check_only && notified_holders.insert(h.holder.clone()) {
                    let action_desc = if req.override_hold {
                        "overrode durable hold"
                    } else {
                        "attempted claim on held target"
                    };
                    let _ = self.send_message(MessageSendRequest {
                        from: req.agent_id.clone(),
                        to: vec![format!("@{}", h.holder)],
                        kind: "warning".to_string(),
                        body: format!(
                            "@{} `{}` {action_desc} `{}` (your hold `{}` on `{}`: {})",
                            h.holder,
                            req.agent_id,
                            norm_globs.join(", "),
                            h.id,
                            h.target,
                            h.reason
                        ),
                        refs: norm_globs.clone(),
                        thread_id: None,
                        reply_to: None,
                        allow_secret_like: true,
                        allow_unknown_recipient: true,
                        ..Default::default()
                    });
                }
            }
            let joined = summary_parts.join("; ");
            if !req.check_only && !req.override_hold {
                return Err(AppError::InvalidInput(format!(
                    "target is under durable hold: {joined}; pass `--override-hold` to proceed (holder will be notified)"
                )));
            }
            warnings.push(format!("durable hold active on target: {joined}"));
        }

        let conflicts = self.find_conflicts_for_globs(&req.agent_id, &norm_globs, &mode)?;
        let lane_warnings = self.compute_lane_warnings(&req.agent_id, &norm_globs, repo_root)?;
        let takeover_hints =
            self.same_worktree_takeover_hints(&req.agent_id, &req.worktree, &conflicts, req.force)?;
        if norm_globs.iter().any(|g| g.starts_with("lane:"))
            && req
                .intent
                .as_deref()
                .map(str::trim)
                .unwrap_or("")
                .is_empty()
        {
            warnings.push(
                "lane claim has no `--intent`; pass `--intent \"...\"` so peers know what this lane is doing"
                    .to_string(),
            );
        }
        warnings.extend(unmatched_warnings);
        let strict = req.strict || self.config.claims.is_strict();
        let has_blocking = conflicts
            .iter()
            .any(|c| c.owner_status == "active" && (c.mode == "exclusive" || mode == "exclusive"));

        let pool_slot = match req.capacity {
            Some(cap) if !req.force && !(strict && has_blocking) => {
                if !req.check_only {
                    self.settle_resource_queues(now)?;
                }
                let mut missing = None;
                for res in &norm_globs {
                    missing = self.missing_slot(res, &req.agent_id, cap, now)?;
                    if missing.is_some() {
                        break;
                    }
                }
                missing
            }
            _ => None,
        };
        if let Some(missing) = pool_slot {
            // Only the flag refuses. In a repository that is strict by default an agent can
            // still queue, because waiting takes nothing from anyone.
            if req.strict {
                return Err(AppError::StrictConflict {
                    message: missing.to_string(),
                    conflicts,
                });
            }
            let mut res = ClaimAcquireResult {
                conflicts,
                protected_warnings,
                lane_warnings,
                takeover_hints,
                warnings,
                expired_external_advisories,
                ..Default::default()
            };
            if missing.held_for.is_some() {
                res.warnings.push(missing.to_string());
            }
            if !req.check_only {
                let (entry, pos) = self.enqueue_resource_waiter(
                    &missing.resource,
                    &req.agent_id,
                    missing.capacity,
                    req.intent.as_deref(),
                )?;
                self.append_event(
                    &req.agent_id,
                    "resource.queued",
                    Some(&entry.id),
                    &serde_json::json!({
                        "resource": missing.resource,
                        "capacity": missing.capacity,
                        "holders": missing.holders,
                        "position": pos,
                    }),
                )?;
                res.queued = Some(entry);
                res.queue_position = Some(pos);
            }
            return Ok(res);
        }

        if req.check_only {
            if strict && !req.force && has_blocking {
                return Err(AppError::StrictConflict {
                    message: format!(
                        "claim check failed: {} active conflict(s) detected",
                        conflicts.len()
                    ),
                    conflicts,
                });
            }
            return Ok(ClaimAcquireResult {
                conflicts,
                protected_warnings,
                lane_warnings,
                takeover_hints,
                warnings,
                expired_external_advisories,
                ..Default::default()
            });
        }

        if strict && !req.force && has_blocking {
            return Err(AppError::StrictConflict {
                message: format!(
                    "strict claim rejected: overlaps with {} active claim(s); message the owner, ask with request_release, or force to take over",
                    conflicts.len()
                ),
                conflicts,
            });
        }

        let clean_reason = req
            .reason
            .as_ref()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());

        let mut stolen_ids = Vec::new();
        let mut partially_stolen_ids = Vec::new();
        if req.force && !conflicts.is_empty() {
            let has_active_owner = conflicts.iter().any(|c| c.owner_status == "active");
            if has_active_owner && clean_reason.is_none() {
                return Err(AppError::InvalidInput(
                    "force-stealing an active claim requires `--reason \"<why>\"`; for a polite handoff use `parley claim --request-release <claim-id> --reason \"...\"`".into(),
                ));
            }
            for c in &conflicts {
                let (fully_removed, remaining_globs, new_exclusions) = self.carve_claim_globs(
                    &c.claim_id,
                    &norm_globs,
                    &req.agent_id,
                    "stolen",
                    "claim.stolen",
                    "claim.partially_stolen",
                    clean_reason.as_deref().or(req.intent.as_deref()),
                )?;
                stolen_ids.push(c.claim_id.clone());
                if !fully_removed {
                    partially_stolen_ids.push(c.claim_id.clone());
                }
                let reason_text = clean_reason
                    .as_deref()
                    .or(req.intent.as_deref())
                    .unwrap_or("no reason given");
                let body = if fully_removed {
                    format!(
                        "Claim {} ({}) was force-taken by {} (reason: {}).",
                        c.claim_id,
                        c.overlapping_globs.join(", "),
                        req.agent_id,
                        reason_text
                    )
                } else {
                    format!(
                        "Claim {} had [{}] partially force-taken by {} (reason: {}); remaining globs [{}] now exclude [{}].",
                        c.claim_id,
                        norm_globs.join(", "),
                        req.agent_id,
                        reason_text,
                        remaining_globs.join(", "),
                        new_exclusions.join(", "),
                    )
                };
                let _ = self.send_message(MessageSendRequest {
                    from: req.agent_id.clone(),
                    to: vec![format!("@{}", c.owner)],
                    kind: "warning".to_string(),
                    body,
                    refs: norm_globs.clone(),
                    thread_id: None,
                    reply_to: None,
                    allow_secret_like: true,
                    allow_unknown_recipient: true,
                    ..Default::default()
                });
            }
        }

        let default_ttl = self.config.leases.claim_ttl_seconds.max(1);
        let now_str = fmt_ts(now);
        let globs_json = serde_json::to_string(&norm_globs)
            .map_err(|e| AppError::Internal(anyhow::anyhow!(e)))?;

        struct ExistingClaimRow {
            id: String,
            ttl_seconds: Option<i64>,
            lease_expires_at: String,
            created_at: String,
            held_by: Option<String>,
            exclusions_json: String,
            capacity: Option<i64>,
        }
        let existing_same: Option<ExistingClaimRow> = self
            .conn
            .query_row(
                "SELECT id, ttl_seconds, lease_expires_at, created_at, held_by, exclusions_json, capacity FROM claims WHERE agent_id = ?1 AND globs_json = ?2 AND mode = ?3 AND status IN ('active', 'stale') LIMIT 1",
                params![req.agent_id, globs_json, mode],
                |row| {
                    Ok(ExistingClaimRow {
                        id: row.get(0)?,
                        ttl_seconds: row.get(1)?,
                        lease_expires_at: row.get(2)?,
                        created_at: row.get(3)?,
                        held_by: row.get(4)?,
                        exclusions_json: row.get(5)?,
                        capacity: row.get(6)?,
                    })
                },
            )
            .optional()?;

        for res in norm_globs.iter().filter(|g| g.starts_with("resource:")) {
            self.conn.execute(
                "UPDATE resource_queues SET status = 'granted' WHERE resource = ?1 AND agent_id = ?2 AND status = 'waiting'",
                params![res, req.agent_id],
            )?;
        }

        let resolved_capacity = req.capacity.or_else(|| {
            existing_same
                .as_ref()
                .and_then(|p| p.capacity)
                .and_then(|v| u32::try_from(v).ok())
        });
        let cap_db: Option<i64> = resolved_capacity.map(i64::from);

        let is_new_claim = existing_same.is_none();
        let claim = if let Some(prev) = existing_same {
            let ttl = req
                .ttl_seconds
                .or(prev.ttl_seconds)
                .unwrap_or(default_ttl)
                .max(1);
            let candidate = now + Duration::seconds(ttl);
            let existing_exp = parse_ts(&prev.lease_expires_at).unwrap_or(now);
            let exp_str = fmt_ts(existing_exp.max(candidate));
            let next_held_by = req.held_by.clone().or(prev.held_by);
            let next_exclusions: Vec<String> = if conflicts.is_empty() || req.force {
                Vec::new()
            } else {
                serde_json::from_str(&prev.exclusions_json).unwrap_or_default()
            };
            let next_excl_json = serde_json::to_string(&next_exclusions)
                .map_err(|e| AppError::Internal(anyhow::anyhow!(e)))?;
            self.conn.execute(
                "UPDATE claims SET status = 'active', intent = COALESCE(?2, intent), lease_expires_at = ?3, worktree = ?4, ttl_seconds = ?5, held_by = ?6, exclusions_json = ?7, capacity = ?8 WHERE id = ?1",
                params![prev.id, req.intent, exp_str, req.worktree, ttl, next_held_by, next_excl_json, cap_db],
            )?;
            Claim {
                id: prev.id,
                agent_id: req.agent_id,
                worktree: req.worktree,
                globs: norm_globs,
                exclusions: next_exclusions,
                mode,
                capacity: resolved_capacity,
                intent: req.intent,
                held_by: next_held_by,
                status: "active".to_string(),
                ttl_seconds: Some(ttl),
                created_at: prev.created_at,
                lease_expires_at: exp_str,
            }
        } else {
            let ttl = req.ttl_seconds.unwrap_or(default_ttl).max(1);
            let exp_str = fmt_ts(now + Duration::seconds(ttl));
            let id = new_ulid();
            self.conn.execute(
                "INSERT INTO claims (id, agent_id, worktree, globs_json, exclusions_json, mode, capacity, intent, held_by, status, ttl_seconds, created_at, lease_expires_at) VALUES (?1, ?2, ?3, ?4, '[]', ?5, ?6, ?7, ?8, 'active', ?9, ?10, ?11)",
                params![id, req.agent_id, req.worktree, globs_json, mode, cap_db, req.intent, req.held_by, ttl, now_str, exp_str],
            )?;
            self.append_event(
                &req.agent_id,
                "claim.acquired",
                Some(&id),
                &serde_json::json!({ "globs": norm_globs, "mode": mode, "capacity": resolved_capacity, "intent": req.intent, "held_by": req.held_by }),
            )?;
            Claim {
                id,
                agent_id: req.agent_id,
                worktree: req.worktree,
                globs: norm_globs,
                exclusions: Vec::new(),
                mode,
                capacity: resolved_capacity,
                intent: req.intent,
                held_by: req.held_by,
                status: "active".to_string(),
                ttl_seconds: Some(ttl),
                created_at: now_str,
                lease_expires_at: exp_str,
            }
        };

        let remaining_conflicts = if req.force { Vec::new() } else { conflicts };
        // A claim granted over a live one leaves two owners. Tell the one who was there
        // first, once, when the overlapping claim is created (not on every renewal).
        let mut contested_owners: Vec<String> = Vec::new();
        for c in &remaining_conflicts {
            if c.owner != claim.agent_id && !contested_owners.contains(&c.owner) {
                contested_owners.push(c.owner.clone());
            }
        }
        if is_new_claim {
            let intent_note = claim
                .intent
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(|i| format!(" (their intent: {i})"))
                .unwrap_or_default();
            let live_claims = self.list_claims(false)?;
            for owner in &contested_owners {
                // A conflict lists the owner's paths. The owner also has to hear which paths
                // the new claim took.
                let mut held = BTreeSet::new();
                let mut claimed = BTreeSet::new();
                for c in remaining_conflicts.iter().filter(|c| &c.owner == owner) {
                    held.extend(c.overlapping_globs.iter().cloned());
                    if let Some(theirs) = live_claims.iter().find(|l| l.id == c.claim_id) {
                        claimed.extend(globs_overlap_with_exclusions(
                            &claim.globs,
                            &claim.exclusions,
                            &theirs.globs,
                            &theirs.exclusions,
                        ));
                    }
                }
                let held: Vec<String> = held.into_iter().collect();
                let claimed: Vec<String> = claimed.into_iter().collect();
                // In separate worktrees "we each edit our own part" still ends in a git
                // merge, and adjacent edits conflict there. Say so, with the way out.
                let other_worktree = remaining_conflicts
                    .iter()
                    .any(|c| &c.owner == owner && c.worktree != claim.worktree);
                let merge_note = if other_worktree {
                    " You work in different worktrees, so both edits meet in a git merge: take turns, and whoever edits second merges the first one's branch before editing."
                } else {
                    ""
                };
                let _ = self.send_message(MessageSendRequest {
                    from: claim.agent_id.clone(),
                    to: vec![format!("@{owner}")],
                    kind: "warning".to_string(),
                    // Both paths come first: the hook before a tool call shows 80 characters.
                    body: format!(
                        "`{}` claimed [{}] while you hold [{}]{intent_note}. You both own it now: agree who keeps it, then the other releases.{merge_note}",
                        claim.agent_id,
                        claimed.join(", "),
                        held.join(", "),
                    ),
                    refs: held,
                    thread_id: None,
                    reply_to: None,
                    allow_secret_like: true,
                    allow_unknown_recipient: true,
                    ..Default::default()
                });
            }
        }
        let _ = self.notify_previous_holders_of_ended_claims(
            &claim.agent_id,
            &claim.globs,
            claim.intent.as_deref(),
            &stolen_ids,
            &contested_owners,
            now,
        );
        Ok(ClaimAcquireResult {
            claim: Some(claim),
            conflicts: remaining_conflicts,
            queued: None,
            queue_position: None,
            stolen_ids,
            partially_stolen_ids,
            protected_warnings,
            lane_warnings,
            takeover_hints,
            warnings,
            expired_external_advisories,
            renewed: !is_new_claim,
        })
    }

    fn collect_expired_external_advisories(
        &self,
        agent_id: &str,
        norm_globs: &[String],
        ack_expired: bool,
        now: DateTime<Utc>,
    ) -> Result<Vec<ExternalWriterAdvisory>, AppError> {
        let hours = self.config.leases.external_expiry_advisory_hours;
        if hours <= 0 {
            return Ok(Vec::new());
        }
        let cutoff = fmt_ts(now - Duration::hours(hours));
        let now_str = fmt_ts(now);
        let mut stmt = self.conn.prepare(
            "SELECT id, agent_id, globs_json, exclusions_json, held_by, COALESCE(ended_at, lease_expires_at)
             FROM claims
             WHERE status = 'expired'
               AND held_by IS NOT NULL
               AND external_advisory_acked_at IS NULL
               AND COALESCE(ended_at, lease_expires_at) >= ?1
             ORDER BY COALESCE(ended_at, lease_expires_at) DESC",
        )?;
        let rows = stmt
            .query_map(params![cutoff], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?,
                    row.get::<_, String>(4)?,
                    row.get::<_, String>(5)?,
                ))
            })?
            .collect::<Result<Vec<_>, _>>()?;

        let mut matched_ids = Vec::new();
        let mut advisories = Vec::new();
        for (claim_id, owner, globs_json, exclusions_json, held_by, expired_at) in rows {
            let globs: Vec<String> = serde_json::from_str(&globs_json).unwrap_or_default();
            let exclusions: Vec<String> =
                serde_json::from_str(&exclusions_json).unwrap_or_default();
            let overlap = globs_overlap_with_exclusions(norm_globs, &[], &globs, &exclusions);
            if overlap.is_empty() {
                continue;
            }
            matched_ids.push(claim_id.clone());
            let scope_desc =
                globs_overlap_with_exclusions(&globs, &exclusions, norm_globs, &[]).join(", ");
            let message = format!(
                "earlier external writer `{held_by}` (claimed by `@{owner}`) held [{scope_desc}] and expired at {expired_at}; external process state is unknown (pass `--ack-expired` once confirmed finished)"
            );
            advisories.push(ExternalWriterAdvisory {
                claim_id,
                agent_id: owner,
                held_by,
                overlapping_globs: overlap,
                expired_at,
                message,
            });
        }

        if ack_expired && !matched_ids.is_empty() {
            for id in &matched_ids {
                self.conn.execute(
                    "UPDATE claims SET external_advisory_acked_at = ?2, external_advisory_acked_by = ?3 WHERE id = ?1",
                    params![id, now_str, agent_id],
                )?;
            }
            self.append_event(
                agent_id,
                "claim.external_advisory_acked",
                None,
                &serde_json::json!({ "claim_ids": matched_ids }),
            )?;
            return Ok(Vec::new());
        }

        Ok(advisories)
    }

    fn same_worktree_takeover_hints(
        &self,
        caller_agent: &str,
        caller_worktree: &str,
        conflicts: &[Conflict],
        force: bool,
    ) -> Result<Vec<String>, AppError> {
        if force || conflicts.is_empty() {
            return Ok(Vec::new());
        }
        let caller_canon = canonical_str(caller_worktree);
        let mut hints = Vec::new();
        for c in conflicts {
            if let Some(owner_sess) = self.get_session(&c.owner)? {
                let owner_inactive = owner_sess.status != "active" || c.owner_status != "active";
                if owner_inactive && canonical_str(&owner_sess.worktree) == caller_canon {
                    hints.push(format!(
                        "overlapping claim `{}` belongs to inactive identity `{}` (session: {}, claim: {}) in this same worktree; pass `--force` to take over or pin `--agent {}` / `eval \"$(parley whoami --export)\"` to keep one identity",
                        c.claim_id, c.owner, owner_sess.status, c.owner_status, caller_agent
                    ));
                }
            }
        }
        Ok(hints)
    }

    fn compute_lane_warnings(
        &self,
        agent_id: &str,
        norm_globs: &[String],
        repo_root: Option<&Path>,
    ) -> Result<Vec<String>, AppError> {
        let mut implied_lanes = BTreeSet::new();
        for g in norm_globs {
            if g.starts_with("lane:") {
                implied_lanes.insert(g.clone());
            } else if !is_virtual_target(g) {
                for (slug, lane_globs) in &self.config.lanes {
                    if lane_globs.iter().any(|lg| {
                        normalize_repo_path(lg, repo_root)
                            .map(|ng| globs_overlap(g, &ng))
                            .unwrap_or(false)
                    }) {
                        implied_lanes.insert(format!("lane:{slug}"));
                    }
                }
            }
        }

        let sessions = self.list_sessions(true)?;
        let session_status = |owner: &str| -> &str {
            sessions
                .iter()
                .find(|s| s.agent_id == owner)
                .map(|s| s.status.as_str())
                .unwrap_or("unknown")
        };

        let mut warnings = Vec::new();
        for task in self.list_tasks(false)? {
            let Some(ref owner) = task.owner else {
                continue;
            };
            if owner == agent_id || task.scope.is_empty() {
                continue;
            }
            let overlaps = task.scope.iter().any(|ts| {
                implied_lanes.contains(ts) || norm_globs.iter().any(|cg| globs_overlap(ts, cg))
            });
            if overlaps {
                let st = session_status(owner);
                warnings.push(format!(
                    "scope overlaps open task `{}` [{}] owned by `{}` ({}) [{}]",
                    task.id,
                    task.status,
                    owner,
                    st,
                    task.scope.join(", ")
                ));
            }
        }
        Ok(warnings)
    }

    /// Gives up the targets, or everything. A claim that a target covers ends; a wider claim
    /// goes on without the released part. Afterwards the agent holds nothing of the targets.
    pub fn release_claims(
        &self,
        agent_id: &str,
        globs: Option<&[String]>,
        release_all: bool,
        repo_root: Option<&Path>,
    ) -> Result<ReleaseReport, AppError> {
        self.in_write_tx(|| {
            let targets = self.expand_claim_targets(globs.unwrap_or_default(), repo_root)?;
            let mut report = ReleaseReport::default();
            for c in self.list_claims(false)? {
                if c.agent_id != agent_id {
                    continue;
                }
                let given_up = if release_all {
                    c.globs.clone()
                } else {
                    // What the claim already excludes isn't held, so there is nothing to give up.
                    globs_overlap_with_exclusions(&targets, &[], &c.globs, &c.exclusions)
                };
                if given_up.is_empty() {
                    continue;
                }
                let (ended, ..) = self.carve_claim_globs(
                    &c.id,
                    &given_up,
                    agent_id,
                    "released",
                    "claim.released",
                    "claim.released",
                    None,
                )?;
                if ended {
                    report.released_ids.push(c.id);
                } else {
                    self.accept_covered_release_requests(agent_id, &c.id, &given_up)?;
                    report.partly_released.extend(self.get_claim(&c.id)?);
                }
            }
            if release_all {
                self.conn.execute(
                    "UPDATE resource_queues SET status = 'cancelled' WHERE agent_id = ?1 AND status = 'waiting'",
                    params![agent_id],
                )?;
            }
            for target in targets.iter().filter(|t| t.starts_with("resource:")) {
                self.conn.execute(
                    "UPDATE resource_queues SET status = 'cancelled' WHERE resource = ?1 AND agent_id = ?2 AND status = 'waiting'",
                    params![target, agent_id],
                )?;
            }
            self.settle_resource_queues(now_utc())?;
            Ok(report)
        })
    }

    /// Releases exactly one active claim of `agent_id`, named by its id. Other claims of
    /// the same agent stay, including ones that overlap it (`src/**` next to `src/a.rs`).
    pub fn release_claim_by_id(
        &self,
        agent_id: &str,
        claim_id: &str,
    ) -> Result<Vec<String>, AppError> {
        self.in_write_tx(|| {
            let claim = self
                .get_claim(claim_id)?
                .filter(|c| {
                    c.agent_id == agent_id && matches!(c.status.as_str(), "active" | "stale")
                })
                .ok_or_else(|| {
                    AppError::InvalidInput(format!(
                        "claim `{claim_id}` is not an active claim of yours"
                    ))
                })?;
            self.conn.execute(
                "UPDATE claims SET status = 'released', ended_at = ?2, ended_by = ?3 WHERE id = ?1",
                params![claim.id, fmt_ts(now_utc()), agent_id],
            )?;
            self.append_event(
                agent_id,
                "claim.released",
                Some(&claim.id),
                &serde_json::json!({ "globs": claim.globs }),
            )?;
            self.settle_resource_queues(now_utc())?;
            Ok(vec![claim.id])
        })
    }

    fn enqueue_resource_waiter(
        &self,
        resource: &str,
        agent_id: &str,
        capacity: u32,
        intent: Option<&str>,
    ) -> Result<(ResourceQueueEntry, usize), AppError> {
        let existing: Option<ResourceQueueEntry> = self
            .conn
            .query_row(
                "SELECT id, resource, agent_id, capacity, intent, status, created_at \
                 FROM resource_queues WHERE resource = ?1 AND agent_id = ?2 AND status = 'waiting' \
                 ORDER BY rowid ASC LIMIT 1",
                params![resource, agent_id],
                |row| {
                    let cap_i: i64 = row.get(3)?;
                    Ok(ResourceQueueEntry {
                        id: row.get(0)?,
                        resource: row.get(1)?,
                        agent_id: row.get(2)?,
                        capacity: u32::try_from(cap_i).unwrap_or(1),
                        intent: row.get(4)?,
                        status: row.get(5)?,
                        created_at: row.get(6)?,
                    })
                },
            )
            .optional()?;

        let entry = if let Some(mut prev) = existing {
            if intent.is_some() {
                self.conn.execute(
                    "UPDATE resource_queues SET capacity = ?2, intent = ?3 WHERE id = ?1",
                    params![prev.id, i64::from(capacity), intent],
                )?;
                prev.intent = intent.map(str::to_string);
            } else {
                self.conn.execute(
                    "UPDATE resource_queues SET capacity = ?2 WHERE id = ?1",
                    params![prev.id, i64::from(capacity)],
                )?;
            }
            prev.capacity = capacity;
            prev
        } else {
            let id = new_ulid();
            let created_at = fmt_ts(now_utc());
            self.conn.execute(
                "INSERT INTO resource_queues (id, resource, agent_id, capacity, intent, status, created_at) \
                 VALUES (?1, ?2, ?3, ?4, ?5, 'waiting', ?6)",
                params![id, resource, agent_id, i64::from(capacity), intent, created_at],
            )?;
            ResourceQueueEntry {
                id,
                resource: resource.to_string(),
                agent_id: agent_id.to_string(),
                capacity,
                intent: intent.map(str::to_string),
                status: "waiting".to_string(),
                created_at,
            }
        };

        let mut stmt = self.conn.prepare(
            "SELECT id FROM resource_queues WHERE resource = ?1 AND status = 'waiting' ORDER BY rowid ASC",
        )?;
        let ids: Vec<String> = stmt
            .query_map(params![resource], |row| row.get(0))?
            .collect::<Result<Vec<_>, _>>()?;
        let pos = ids
            .iter()
            .position(|id| id == &entry.id)
            .map(|i| i + 1)
            .unwrap_or(1);
        Ok((entry, pos))
    }

    pub fn list_resource_queues(
        &self,
        waiting_only: bool,
    ) -> Result<Vec<ResourceQueueEntry>, AppError> {
        let sql = if waiting_only {
            "SELECT id, resource, agent_id, capacity, intent, status, created_at \
             FROM resource_queues WHERE status = 'waiting' ORDER BY resource ASC, rowid ASC"
        } else {
            "SELECT id, resource, agent_id, capacity, intent, status, created_at \
             FROM resource_queues ORDER BY created_at DESC LIMIT 100"
        };
        let mut stmt = self.conn.prepare(sql)?;
        let rows = stmt
            .query_map([], |row| {
                let cap_i: i64 = row.get(3)?;
                Ok(ResourceQueueEntry {
                    id: row.get(0)?,
                    resource: row.get(1)?,
                    agent_id: row.get(2)?,
                    capacity: u32::try_from(cap_i).unwrap_or(1),
                    intent: row.get(4)?,
                    status: row.get(5)?,
                    created_at: row.get(6)?,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    fn pool_state(&self, resource: &str) -> Result<PoolState, AppError> {
        let mut stmt = self.conn.prepare(
            "SELECT agent_id, globs_json, capacity FROM claims WHERE status IN ('active', 'stale')",
        )?;
        let claims: Vec<(String, String, Option<u32>)> = stmt
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?
            .collect::<Result<Vec<_>, _>>()?;
        let mut holders = BTreeMap::new();
        for (agent, globs_json, capacity) in claims {
            let globs: Vec<String> = serde_json::from_str(&globs_json).unwrap_or_default();
            if globs.iter().any(|g| g == resource) {
                let cap: &mut Option<u32> = holders.entry(agent).or_default();
                *cap = cap.iter().chain(&capacity).min().copied();
            }
        }

        let mut stmt = self.conn.prepare(
            "SELECT q.id, q.agent_id, q.capacity, q.notified_at, \
                    COALESCE(s.status IN ('expired', 'left', 'stopped'), 0) \
             FROM resource_queues q LEFT JOIN sessions s ON s.agent_id = q.agent_id \
             WHERE q.resource = ?1 AND q.status = 'waiting' ORDER BY q.rowid ASC",
        )?;
        let queue = stmt
            .query_map(params![resource], |row| {
                Ok(QueuedAgent {
                    agent_id: row.get(1)?,
                    capacity: row.get(2)?,
                    waiter: Waiter {
                        queue_id: row.get(0)?,
                        told_at: row
                            .get::<_, Option<String>>(3)?
                            .and_then(|t| parse_ts(&t).ok()),
                        gone: row.get(4)?,
                    },
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(PoolState { holders, queue })
    }

    /// Why `agent_id` can't have a slot of `resource` now, or `None` when it can: it holds one
    /// already, or one is left after those in front of it in the queue.
    fn missing_slot(
        &self,
        resource: &str,
        agent_id: &str,
        requested: u32,
        now: DateTime<Utc>,
    ) -> Result<Option<MissingSlot>, AppError> {
        let pool = self.pool_state(resource)?;
        if pool.holders.contains_key(agent_id) {
            return Ok(None);
        }
        let capacity = pool
            .capacity(Some(agent_id))
            .unwrap_or(requested)
            .min(requested);
        let holders = pool.holders.len();
        let dropped = pool.plan(now).drop;
        let ahead: Vec<&QueuedAgent> = pool
            .queue
            .iter()
            .take_while(|q| q.agent_id != agent_id)
            .filter(|q| !dropped.contains(&q.waiter.queue_id))
            .collect();
        if holders + ahead.len() < capacity as usize {
            return Ok(None);
        }
        let held_for = (holders < capacity as usize)
            .then(|| ahead.first().map(|q| q.agent_id.clone()))
            .flatten();
        Ok(Some(MissingSlot {
            resource: resource.to_string(),
            capacity,
            holders,
            held_for,
        }))
    }

    /// Holds every free slot for the agent whose turn it is and tells it, and passes on slots
    /// that nobody picked up in time.
    pub(super) fn settle_resource_queues(&self, now: DateTime<Utc>) -> Result<(), AppError> {
        let mut stmt = self
            .conn
            .prepare("SELECT DISTINCT resource FROM resource_queues WHERE status = 'waiting'")?;
        let resources: Vec<String> = stmt
            .query_map([], |row| row.get(0))?
            .collect::<Result<Vec<_>, _>>()?;
        for resource in resources {
            if !self.pool_state(&resource)?.plan(now).is_empty() {
                self.in_write_tx(|| self.settle_resource_queue(&resource, now))?;
            }
        }
        Ok(())
    }

    fn settle_resource_queue(&self, resource: &str, now: DateTime<Utc>) -> Result<(), AppError> {
        let pool = self.pool_state(resource)?;
        let plan = pool.plan(now);
        let capacity = pool.capacity(None).unwrap_or(1);
        let tell = |agent_id: &str, body: String| {
            self.send_message(MessageSendRequest {
                from: "system".to_string(),
                to: vec![format!("@{agent_id}")],
                kind: "info".to_string(),
                body,
                refs: vec![resource.to_string()],
                allow_secret_like: true,
                allow_unknown_recipient: true,
                ..Default::default()
            })
        };
        for q in &pool.queue {
            let id = &q.waiter.queue_id;
            if plan.untell.contains(id) {
                self.conn.execute(
                    "UPDATE resource_queues SET notified_at = NULL WHERE id = ?1",
                    params![id],
                )?;
            } else if plan.drop.contains(id) {
                self.conn.execute(
                    "UPDATE resource_queues SET status = 'lapsed' WHERE id = ?1",
                    params![id],
                )?;
                self.append_event(
                    "system",
                    "resource.queue_lapsed",
                    Some(id),
                    &serde_json::json!({ "resource": resource, "agent_id": q.agent_id }),
                )?;
                tell(
                    &q.agent_id,
                    format!(
                        "You lost your place in the queue for `{resource}`: a slot was free and you didn't take it in time. Claim it again to queue again."
                    ),
                )?;
            } else if plan.tell.contains(id) {
                self.conn.execute(
                    "UPDATE resource_queues SET notified_at = ?2 WHERE id = ?1",
                    params![id, fmt_ts(now)],
                )?;
                self.append_event(
                    "system",
                    "resource.slot_available",
                    Some(id),
                    &serde_json::json!({
                        "resource": resource,
                        "globs": [resource],
                        "next_agent": q.agent_id,
                        "capacity": capacity,
                    }),
                )?;
                tell(
                    &q.agent_id,
                    format!(
                        "Slot available on `{resource}`, held for you for {} minutes; take it with `parley claim {resource} --capacity {capacity}`. After that it goes to the next in the queue.",
                        SLOT_HOLD_SECONDS / 60
                    ),
                )?;
            }
        }
        Ok(())
    }

    pub fn get_claim(&self, claim_id: &str) -> Result<Option<Claim>, AppError> {
        let now = now_utc();
        let mut c: Option<Claim> = self
            .conn
            .query_row(
                "SELECT id, agent_id, worktree, globs_json, exclusions_json, mode, capacity, intent, held_by, status, ttl_seconds, created_at, lease_expires_at FROM claims WHERE id = ?1",
                params![claim_id],
                |row| {
                    let globs_json: String = row.get(3)?;
                    let exclusions_json: String = row.get(4)?;
                    let cap_opt: Option<i64> = row.get(6)?;
                    let globs: Vec<String> = serde_json::from_str(&globs_json).unwrap_or_default();
                    let exclusions: Vec<String> =
                        serde_json::from_str(&exclusions_json).unwrap_or_default();
                    Ok(Claim {
                        id: row.get(0)?,
                        agent_id: row.get(1)?,
                        worktree: row.get(2)?,
                        globs,
                        exclusions,
                        mode: row.get(5)?,
                        capacity: cap_opt.and_then(|v| u32::try_from(v).ok()),
                        intent: row.get(7)?,
                        held_by: row.get(8)?,
                        status: row.get(9)?,
                        ttl_seconds: row.get(10)?,
                        created_at: row.get(11)?,
                        lease_expires_at: row.get(12)?,
                    })
                },
            )
            .optional()?;
        if let Some(ref mut claim) = c {
            let blocked = self
                .get_session(&claim.agent_id)?
                .is_some_and(|s| s.status == "blocked" || s.status == "away");
            if blocked && (claim.status == "active" || claim.status == "stale") {
                claim.status = "active".to_string();
            } else {
                claim.status = self.effective_status(&claim.status, &claim.lease_expires_at, now);
            }
        }
        Ok(c)
    }

    #[allow(clippy::too_many_arguments)]
    fn carve_claim_globs(
        &self,
        claim_id: &str,
        carve_globs: &[String],
        actor: &str,
        final_status: &str,
        full_event: &str,
        partial_event: &str,
        reason: Option<&str>,
    ) -> Result<(bool, Vec<String>, Vec<String>), AppError> {
        let existing = self
            .get_claim(claim_id)?
            .ok_or_else(|| AppError::InvalidInput(format!("unknown claim `{claim_id}`")))?;

        let remaining: Vec<String> = existing
            .globs
            .iter()
            .filter(|g| !carve_globs.iter().any(|cg| glob_covers(cg, g)))
            .cloned()
            .collect();

        if remaining.is_empty() {
            let ended_at_str = fmt_ts(now_utc());
            self.conn.execute(
                "UPDATE claims SET status = ?2, ended_at = ?3, ended_by = ?4 WHERE id = ?1",
                params![claim_id, final_status, ended_at_str, actor],
            )?;
            self.append_event(
                actor,
                full_event,
                Some(claim_id),
                &serde_json::json!({
                    "displaced_agent": existing.agent_id,
                    "globs": existing.globs,
                    "reason": reason,
                }),
            )?;
            return Ok((true, Vec::new(), existing.exclusions));
        }

        let mut exclusions = existing.exclusions.clone();
        for cg in carve_globs {
            if remaining.iter().any(|rg| globs_overlap(rg, cg)) {
                exclusions.push(cg.clone());
            }
        }
        exclusions.sort();
        exclusions.dedup();

        let rem_json = serde_json::to_string(&remaining)
            .map_err(|e| AppError::Internal(anyhow::anyhow!(e)))?;
        let excl_json = serde_json::to_string(&exclusions)
            .map_err(|e| AppError::Internal(anyhow::anyhow!(e)))?;
        self.conn.execute(
            "UPDATE claims SET globs_json = ?2, exclusions_json = ?3 WHERE id = ?1",
            params![claim_id, rem_json, excl_json],
        )?;
        self.append_event(
            actor,
            partial_event,
            Some(claim_id),
            &serde_json::json!({
                "displaced_agent": existing.agent_id,
                "globs": carve_globs,
                "stolen_globs": carve_globs,
                "remaining_globs": remaining,
                "exclusions": exclusions,
                "reason": reason,
            }),
        )?;
        Ok((false, remaining, exclusions))
    }

    pub fn request_claim_release(
        &self,
        requester: &str,
        claim_id: &str,
        globs: Vec<String>,
        reason: &str,
        timeout_seconds: Option<i64>,
        repo_root: Option<&Path>,
    ) -> Result<ClaimReleaseRequest, AppError> {
        self.in_write_tx(|| {
        let claim = self
            .get_claim(claim_id)?
            .ok_or_else(|| AppError::InvalidInput(format!("unknown claim `{claim_id}`")))?;
        if claim.status != "active" && claim.status != "stale" {
            return Err(AppError::InvalidInput(format!(
                "claim `{claim_id}` is `{}` and not active",
                claim.status
            )));
        }
        if claim.agent_id == requester {
            return Err(AppError::InvalidInput(format!(
                "claim `{claim_id}` already belongs to `{requester}`; use `--release-part` or `parley release` instead"
            )));
        }
        let clean_reason = guard_text("reason", reason.trim(), &self.config.security, false)?;
        if clean_reason.is_empty() {
            return Err(AppError::InvalidInput(
                "release request requires non-empty `--reason`".into(),
            ));
        }

        let target_globs = if globs.is_empty() {
            claim.globs.clone()
        } else {
            let mut norm = Vec::with_capacity(globs.len());
            for g in &globs {
                norm.push(normalize_claim_target(g, repo_root)?);
            }
            norm.sort();
            norm.dedup();
            norm
        };

        let now = now_utc();
        let timeout_secs = timeout_seconds.unwrap_or(300).max(1);
        let created_at = fmt_ts(now);
        let expires_at = fmt_ts(now + Duration::seconds(timeout_secs));
        let id = new_ulid();
        let globs_json = serde_json::to_string(&target_globs)
            .map_err(|e| AppError::Internal(anyhow::anyhow!(e)))?;

        self.conn.execute(
            "INSERT INTO claim_release_requests (id, claim_id, requester, owner, globs_json, reason, status, timeout_seconds, created_at, expires_at) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, 'pending', ?7, ?8, ?9)",
            params![
                id,
                claim_id,
                requester,
                claim.agent_id,
                globs_json,
                clean_reason,
                timeout_secs,
                created_at,
                expires_at
            ],
        )?;
        self.append_event(
            requester,
            "claim.release_requested",
            Some(&id),
            &serde_json::json!({
                "claim_id": claim_id,
                "owner": claim.agent_id,
                "globs": target_globs,
                "reason": clean_reason,
                "timeout_seconds": timeout_secs,
            }),
        )?;
        let _ = self.send_message(MessageSendRequest {
            from: requester.to_string(),
            to: vec![format!("@{}", claim.agent_id)],
            kind: "request".to_string(),
            body: format!(
                "Release request `{id}` for claim `{claim_id}` [{}]: {clean_reason}. Accept with `parley claim --accept-release {id}` (or `parley claim --release-part {claim_id} {}`), or decline with `parley claim --decline-release {id}`.",
                target_globs.join(", "),
                target_globs.join(" "),
            ),
            refs: target_globs.clone(),
            thread_id: None,
            reply_to: None,
            allow_secret_like: true,
            allow_unknown_recipient: true,
            ..Default::default()
        });

        Ok(ClaimReleaseRequest {
            id,
            claim_id: claim_id.to_string(),
            requester: requester.to_string(),
            owner: claim.agent_id,
            globs: target_globs,
            reason: clean_reason,
            status: "pending".to_string(),
            timeout_seconds: timeout_secs,
            created_at,
            expires_at,
        })
        })
    }

    pub fn release_claim_part(
        &self,
        owner: &str,
        claim_id: &str,
        globs: Vec<String>,
        repo_root: Option<&Path>,
    ) -> Result<Claim, AppError> {
        self.in_write_tx(|| {
        let claim = self
            .get_claim(claim_id)?
            .ok_or_else(|| AppError::InvalidInput(format!("unknown claim `{claim_id}`")))?;
        if claim.agent_id != owner {
            return Err(AppError::InvalidInput(format!(
                "claim `{claim_id}` is owned by `{}`, not `{owner}`",
                claim.agent_id
            )));
        }
        if claim.status != "active" && claim.status != "stale" {
            return Err(AppError::InvalidInput(format!(
                "claim `{claim_id}` is `{}` and cannot be partially released",
                claim.status
            )));
        }
        if globs.is_empty() {
            return Err(AppError::InvalidInput(
                "pass at least one path/glob to `--release-part` (or use `parley release` for full release)".into(),
            ));
        }
        let mut norm = Vec::with_capacity(globs.len());
        for g in &globs {
            norm.push(normalize_claim_target(g, repo_root)?);
        }
        norm.sort();
        norm.dedup();

        let _ = self.carve_claim_globs(
            claim_id,
            &norm,
            owner,
            "released",
            "claim.released",
            "claim.released",
            Some("voluntary partial release"),
        )?;

        self.accept_covered_release_requests(owner, claim_id, &norm)?;
        self.get_claim(claim_id)?
            .ok_or_else(|| AppError::Internal(anyhow::anyhow!("claim disappeared after carve")))
        })
    }

    /// Closes the requests for `claim_id` that ask for nothing beyond `norm`, which its owner
    /// has just given up.
    fn accept_covered_release_requests(
        &self,
        owner: &str,
        claim_id: &str,
        norm: &[String],
    ) -> Result<(), AppError> {
        for req in self.list_pending_release_requests(Some(owner))? {
            if req.claim_id == claim_id
                && req
                    .globs
                    .iter()
                    .all(|rg| norm.iter().any(|ng| glob_covers(ng, rg)))
            {
                self.conn.execute(
                    "UPDATE claim_release_requests SET status = 'accepted' WHERE id = ?1",
                    params![req.id],
                )?;
                let _ = self.send_message(MessageSendRequest {
                    from: owner.to_string(),
                    to: vec![format!("@{}", req.requester)],
                    kind: "info".to_string(),
                    body: format!(
                        "Release request `{}` accepted by `{owner}`: carved out [{}] from claim `{claim_id}`.",
                        req.id,
                        norm.join(", ")
                    ),
                    refs: norm.to_vec(),
                    thread_id: None,
                    reply_to: None,
                    allow_secret_like: true,
                    allow_unknown_recipient: true,
                    ..Default::default()
                });
            }
        }
        Ok(())
    }

    fn get_release_request(&self, req_id: &str) -> Result<Option<ClaimReleaseRequest>, AppError> {
        self.conn
            .query_row(
                "SELECT id, claim_id, requester, owner, globs_json, reason, status, timeout_seconds, created_at, expires_at \
                 FROM claim_release_requests WHERE id = ?1",
                params![req_id],
                |row| {
                    let globs_json: String = row.get(4)?;
                    let globs: Vec<String> = serde_json::from_str(&globs_json).unwrap_or_default();
                    Ok(ClaimReleaseRequest {
                        id: row.get(0)?,
                        claim_id: row.get(1)?,
                        requester: row.get(2)?,
                        owner: row.get(3)?,
                        globs,
                        reason: row.get(5)?,
                        status: row.get(6)?,
                        timeout_seconds: row.get(7)?,
                        created_at: row.get(8)?,
                        expires_at: row.get(9)?,
                    })
                },
            )
            .optional()
            .map_err(Into::into)
    }

    pub fn accept_claim_release(
        &self,
        owner: &str,
        req_id: &str,
        repo_root: Option<&Path>,
    ) -> Result<(ClaimReleaseRequest, Claim), AppError> {
        self.in_write_tx(|| {
            let mut req = self.get_release_request(req_id)?.ok_or_else(|| {
                AppError::InvalidInput(format!("unknown release request `{req_id}`"))
            })?;
            if req.owner != owner {
                return Err(AppError::InvalidInput(format!(
                    "release request `{req_id}` belongs to owner `{}`, not `{owner}`",
                    req.owner
                )));
            }
            if req.status != "pending" {
                return Err(AppError::InvalidInput(format!(
                    "release request `{req_id}` is already `{}`",
                    req.status
                )));
            }
            let updated_claim =
                self.release_claim_part(owner, &req.claim_id, req.globs.clone(), repo_root)?;
            self.conn.execute(
                "UPDATE claim_release_requests SET status = 'accepted' WHERE id = ?1",
                params![req_id],
            )?;
            self.append_event(
                owner,
                "claim.release_accepted",
                Some(req_id),
                &serde_json::json!({ "claim_id": req.claim_id, "globs": req.globs }),
            )?;
            req.status = "accepted".to_string();
            Ok((req, updated_claim))
        })
    }

    pub fn decline_claim_release(
        &self,
        owner: &str,
        req_id: &str,
        reason: Option<&str>,
    ) -> Result<ClaimReleaseRequest, AppError> {
        self.in_write_tx(|| {
            let mut req = self.get_release_request(req_id)?.ok_or_else(|| {
                AppError::InvalidInput(format!("unknown release request `{req_id}`"))
            })?;
            if req.owner != owner {
                return Err(AppError::InvalidInput(format!(
                    "release request `{req_id}` belongs to owner `{}`, not `{owner}`",
                    req.owner
                )));
            }
            if req.status != "pending" {
                return Err(AppError::InvalidInput(format!(
                    "release request `{req_id}` is already `{}`",
                    req.status
                )));
            }
            let clean_reason = guard_opt_text(
                "reason",
                reason.map(str::to_string),
                &self.config.security,
                false,
            )?
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());

            self.conn.execute(
                "UPDATE claim_release_requests SET status = 'declined' WHERE id = ?1",
                params![req_id],
            )?;
            self.append_event(
                owner,
                "claim.release_declined",
                Some(req_id),
                &serde_json::json!({ "claim_id": req.claim_id, "reason": clean_reason }),
            )?;
            let _ = self.send_message(MessageSendRequest {
                from: owner.to_string(),
                to: vec![format!("@{}", req.requester)],
                kind: "info".to_string(),
                body: format!(
                    "Release request `{req_id}` for claim `{}` ([{}]) was declined by `{owner}`{}.",
                    req.claim_id,
                    req.globs.join(", "),
                    clean_reason
                        .as_deref()
                        .map(|r| format!(": {r}"))
                        .unwrap_or_default()
                ),
                refs: req.globs.clone(),
                thread_id: None,
                reply_to: None,
                allow_secret_like: true,
                allow_unknown_recipient: true,
                ..Default::default()
            });
            req.status = "declined".to_string();
            Ok(req)
        })
    }

    pub fn list_pending_release_requests(
        &self,
        owner: Option<&str>,
    ) -> Result<Vec<ClaimReleaseRequest>, AppError> {
        let sql = if owner.is_some() {
            "SELECT id, claim_id, requester, owner, globs_json, reason, status, timeout_seconds, created_at, expires_at \
             FROM claim_release_requests WHERE status = 'pending' AND owner = ?1 ORDER BY created_at ASC"
        } else {
            "SELECT id, claim_id, requester, owner, globs_json, reason, status, timeout_seconds, created_at, expires_at \
             FROM claim_release_requests WHERE status = 'pending' ORDER BY created_at ASC"
        };
        let mut stmt = self.conn.prepare(sql)?;
        let map_row = |row: &rusqlite::Row<'_>| -> rusqlite::Result<ClaimReleaseRequest> {
            let globs_json: String = row.get(4)?;
            let globs: Vec<String> = serde_json::from_str(&globs_json).unwrap_or_default();
            Ok(ClaimReleaseRequest {
                id: row.get(0)?,
                claim_id: row.get(1)?,
                requester: row.get(2)?,
                owner: row.get(3)?,
                globs,
                reason: row.get(5)?,
                status: row.get(6)?,
                timeout_seconds: row.get(7)?,
                created_at: row.get(8)?,
                expires_at: row.get(9)?,
            })
        };
        let rows = if let Some(o) = owner {
            stmt.query_map(params![o], map_row)?
                .collect::<Result<Vec<_>, _>>()?
        } else {
            stmt.query_map([], map_row)?
                .collect::<Result<Vec<_>, _>>()?
        };
        Ok(rows)
    }

    pub fn sweep_release_requests(&self, now: DateTime<Utc>) -> Result<(), AppError> {
        let now_str = fmt_ts(now);
        let expired: Vec<ClaimReleaseRequest> = {
            let mut stmt = self.conn.prepare(
                "SELECT id, claim_id, requester, owner, globs_json, reason, status, timeout_seconds, created_at, expires_at \
                 FROM claim_release_requests WHERE status = 'pending' AND expires_at <= ?1 ORDER BY created_at ASC",
            )?;
            let rows = stmt
                .query_map(params![now_str], |row| {
                    let globs_json: String = row.get(4)?;
                    let globs: Vec<String> = serde_json::from_str(&globs_json).unwrap_or_default();
                    Ok(ClaimReleaseRequest {
                        id: row.get(0)?,
                        claim_id: row.get(1)?,
                        requester: row.get(2)?,
                        owner: row.get(3)?,
                        globs,
                        reason: row.get(5)?,
                        status: row.get(6)?,
                        timeout_seconds: row.get(7)?,
                        created_at: row.get(8)?,
                        expires_at: row.get(9)?,
                    })
                })?
                .collect::<Result<Vec<_>, _>>()?;
            rows
        };

        if expired.is_empty() {
            return Ok(());
        }
        self.in_write_tx(|| self.promote_release_requests(expired))
    }

    fn promote_release_requests(&self, expired: Vec<ClaimReleaseRequest>) -> Result<(), AppError> {
        for req in expired {
            // Someone else may have settled it since the list was read.
            if self
                .get_release_request(&req.id)?
                .is_none_or(|r| r.status != "pending")
            {
                continue;
            }
            let owner_status = self
                .get_session(&req.owner)?
                .map(|s| s.status)
                .unwrap_or_else(|| "expired".to_string());
            // Never auto-promote away from an active, blocked-on-human, or intentionally paused session.
            if matches!(owner_status.as_str(), "active" | "blocked" | "away") {
                continue;
            }
            if let Some(claim) = self.get_claim(&req.claim_id)? {
                if claim.status == "active" || claim.status == "stale" {
                    let _ = self.carve_claim_globs(
                        &req.claim_id,
                        &req.globs,
                        "system",
                        "stolen",
                        "claim.stolen",
                        "claim.partially_stolen",
                        Some(&format!(
                            "release request {} timed out with owner {}",
                            req.id, owner_status
                        )),
                    )?;
                }
            }
            self.conn.execute(
                "UPDATE claim_release_requests SET status = 'promoted' WHERE id = ?1",
                params![req.id],
            )?;
            self.append_event(
                "system",
                "claim.release_promoted",
                Some(&req.id),
                &serde_json::json!({
                    "claim_id": req.claim_id,
                    "requester": req.requester,
                    "owner": req.owner,
                    "owner_status": owner_status,
                    "globs": req.globs,
                }),
            )?;
            let _ = self.send_message(MessageSendRequest {
                from: "system".to_string(),
                to: vec![format!("@{}", req.requester), format!("@{}", req.owner)],
                kind: "info".to_string(),
                body: format!(
                    "Release request `{}` for claim `{}` ([{}]) auto-promoted after owner `{}` became `{owner_status}`; `{}` may now acquire the scope.",
                    req.id,
                    req.claim_id,
                    req.globs.join(", "),
                    req.owner,
                    req.requester,
                ),
                refs: req.globs,
                thread_id: None,
                reply_to: None,
                allow_secret_like: true,
                allow_unknown_recipient: true,
                ..Default::default()
            });
        }
        Ok(())
    }
}
