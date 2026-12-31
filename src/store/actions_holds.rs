use super::*;

impl Store {
    pub fn record_action(&self, req: ActionRecordRequest) -> Result<ActionRecordResult, AppError> {
        let kind = req.kind.trim().to_string();
        if kind.is_empty() {
            return Err(AppError::InvalidInput("action kind cannot be empty".into()));
        }
        let target = guard_text(
            "target",
            req.target.trim(),
            &self.config.security,
            req.allow_secret_like,
        )?;
        if target.is_empty() {
            return Err(AppError::InvalidInput(
                "action target cannot be empty".into(),
            ));
        }
        let sha = req
            .sha
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        let claim_id = req
            .claim_id
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        let by_request = req
            .by_request
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        let note = guard_opt_text(
            "note",
            req.note,
            &self.config.security,
            req.allow_secret_like,
        )?
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());

        let mut hold_warnings = Vec::new();
        let peer_holds =
            self.holds_matching_targets(std::slice::from_ref(&target), Some(&req.actor), None)?;
        if !peer_holds.is_empty() {
            let mut summary_parts = Vec::new();
            let mut notified_hold_owners = BTreeSet::new();
            for h in &peer_holds {
                summary_parts.push(format!(
                    "`{}` on `{}` held by @{} ({}: {})",
                    h.id, h.target, h.holder, h.age, h.reason
                ));
                if notified_hold_owners.insert(h.holder.clone()) {
                    let verb = if req.override_hold {
                        format!("overrode hold with `{kind}`")
                    } else {
                        format!("attempted `{kind}` on held target")
                    };
                    let _ = self.send_message(MessageSendRequest {
                        from: req.actor.clone(),
                        to: vec![format!("@{}", h.holder)],
                        kind: "warning".to_string(),
                        body: format!(
                            "@{} `{}` {verb} `{target}` (your hold `{}` on `{}`: {})",
                            h.holder, req.actor, h.id, h.target, h.reason
                        ),
                        refs: vec![target.clone()],
                        thread_id: None,
                        reply_to: None,
                        allow_secret_like: true,
                        allow_unknown_recipient: true,
                        ..Default::default()
                    });
                }
            }
            let joined = summary_parts.join("; ");
            if !req.override_hold {
                return Err(AppError::InvalidInput(format!(
                    "action `{kind}` on `{target}` is blocked by durable hold: {joined}; pass `--override-hold` to proceed (holder will be notified)"
                )));
            }
            hold_warnings.push(format!("durable hold overridden on `{target}`: {joined}"));
        }

        let now = fmt_ts(now_utc());
        let status = if req.planned { "planned" } else { "recorded" }.to_string();
        let planned_at = if req.planned { Some(now.clone()) } else { None };
        let completed_at = if req.planned { None } else { Some(now.clone()) };

        let mut closed_planned_ids = Vec::new();
        if !req.planned {
            let mut stmt = self.conn.prepare(
                "SELECT id FROM actions WHERE actor = ?1 AND kind = ?2 AND target = ?3 AND status = 'planned' ORDER BY seq ASC",
            )?;
            let ids = stmt
                .query_map(params![req.actor, kind, target], |row| {
                    row.get::<_, String>(0)
                })?
                .collect::<Result<Vec<_>, _>>()?;
            if !ids.is_empty() {
                self.conn.execute(
                    "UPDATE actions SET status = 'completed', completed_at = ?1 WHERE actor = ?2 AND kind = ?3 AND target = ?4 AND status = 'planned'",
                    params![now, req.actor, kind, target],
                )?;
                closed_planned_ids = ids;
            }
        }

        let id = new_ulid();
        let event_type = if req.planned {
            "action.planned"
        } else {
            "action.recorded"
        };
        let seq = self.append_event(
            &req.actor,
            event_type,
            Some(&id),
            &serde_json::json!({
                "id": id,
                "kind": kind,
                "target": target,
                "actor": req.actor,
                "sha": sha,
                "claim_id": claim_id,
                "note": note,
                "by_request": by_request,
                "status": status,
                "closed_planned_ids": closed_planned_ids,
            }),
        )?;

        self.conn.execute(
            "INSERT INTO actions (id, seq, kind, target, actor, sha, claim_id, note, by_request, status, planned_at, completed_at, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)",
            params![
                id,
                seq,
                kind,
                target,
                req.actor,
                sha,
                claim_id,
                note,
                by_request,
                status,
                planned_at,
                completed_at,
                now
            ],
        )?;

        // Warn when target overlaps active peer claims (directly or via a linked open task's url/scope).
        let mut warnings = hold_warnings;
        let mut notified_holders: BTreeSet<String> = BTreeSet::new();
        let active_claims = self.list_claims(false)?;
        let open_tasks = self.list_tasks(false)?;
        let matching_tasks: Vec<&Task> = open_tasks
            .iter()
            .filter(|t| {
                t.url
                    .as_deref()
                    .is_some_and(|u| action_targets_match(u, &target))
                    || t.scope.iter().any(|s| action_targets_match(s, &target))
            })
            .collect();

        let norm_target = normalize_scope_target(&target, None).unwrap_or_else(|_| target.clone());
        let target_globs = vec![norm_target];
        for claim in active_claims {
            if claim.agent_id == req.actor {
                continue;
            }
            let direct_overlap =
                !globs_overlap_with_exclusions(&target_globs, &[], &claim.globs, &claim.exclusions)
                    .is_empty()
                    || claim.globs.iter().any(|g| action_targets_match(g, &target));

            let linked_task_ids: Vec<String> = matching_tasks
                .iter()
                .filter(|t| {
                    t.owner.as_deref().map(|o| o.trim_start_matches('@')) == Some(&claim.agent_id)
                        || (!t.scope.is_empty()
                            && !globs_overlap_with_exclusions(
                                &t.scope,
                                &[],
                                &claim.globs,
                                &claim.exclusions,
                            )
                            .is_empty())
                })
                .map(|t| t.id.clone())
                .collect();

            if !direct_overlap && linked_task_ids.is_empty() {
                continue;
            }
            let reason = if direct_overlap && !linked_task_ids.is_empty() {
                format!(
                    "scope overlap + linked task(s): {}",
                    linked_task_ids.join(", ")
                )
            } else if direct_overlap {
                format!("scope [{}]", claim.globs.join(", "))
            } else {
                format!("linked task(s): {}", linked_task_ids.join(", "))
            };
            warnings.push(format!(
                "external action `{kind}` on `{target}` overlaps active claim `{}` held by `{}` ({reason})",
                claim.id, claim.agent_id
            ));
            if notified_holders.insert(claim.agent_id.clone()) {
                let verb = if req.planned {
                    format!("planned `{kind}`")
                } else {
                    format!("recorded `{kind}`")
                };
                let note_suffix = note
                    .as_deref()
                    .map(|n| format!(" — {n}"))
                    .unwrap_or_default();
                let _ = self.send_message(MessageSendRequest {
                    from: req.actor.clone(),
                    to: vec![format!("@{}", claim.agent_id)],
                    kind: "warning".to_string(),
                    body: format!(
                        "@{} `{}` {verb} on `{target}`{note_suffix}, which overlaps your active claim `{}` ({reason})",
                        claim.agent_id, req.actor, claim.id
                    ),
                    refs: vec![target.clone()],
                    thread_id: None,
                    reply_to: None,
                    allow_secret_like: true,
                    allow_unknown_recipient: true,
                    ..Default::default()
                });
            }
        }

        let action = ActionRecord {
            id,
            seq,
            kind,
            target,
            actor: req.actor,
            sha,
            claim_id,
            note,
            by_request,
            status,
            planned_at,
            completed_at,
            created_at: now,
        };
        Ok(ActionRecordResult {
            action,
            closed_planned_ids,
            warnings,
        })
    }

    pub fn list_actions(
        &self,
        target: Option<&str>,
        limit: usize,
    ) -> Result<Vec<ActionRecord>, AppError> {
        let mut stmt = self.conn.prepare(
            "SELECT id, seq, kind, target, actor, sha, claim_id, note, by_request, status, planned_at, completed_at, created_at
             FROM actions ORDER BY seq ASC",
        )?;
        let rows = stmt
            .query_map([], row_to_action)?
            .collect::<Result<Vec<_>, _>>()?;
        if let Some(t_filter) = target.map(str::trim).filter(|s| !s.is_empty()) {
            let mut matched: Vec<ActionRecord> = rows
                .into_iter()
                .filter(|r| action_targets_match(&r.target, t_filter))
                .collect();
            if limit > 0 && matched.len() > limit {
                matched = matched.split_off(matched.len() - limit);
            }
            Ok(matched)
        } else {
            let mut desc: Vec<ActionRecord> = rows.into_iter().rev().collect();
            if limit > 0 && desc.len() > limit {
                desc.truncate(limit);
            }
            Ok(desc)
        }
    }

    pub fn list_actions_for_targets(
        &self,
        targets: &[String],
        since_seq: i64,
        limit: usize,
    ) -> Result<Vec<ActionRecord>, AppError> {
        if targets.is_empty() {
            return Ok(Vec::new());
        }
        let mut stmt = self.conn.prepare(
            "SELECT id, seq, kind, target, actor, sha, claim_id, note, by_request, status, planned_at, completed_at, created_at
             FROM actions WHERE seq > ?1 ORDER BY seq ASC",
        )?;
        let rows = stmt
            .query_map(params![since_seq], row_to_action)?
            .collect::<Result<Vec<_>, _>>()?;
        let mut matched: Vec<ActionRecord> = rows
            .into_iter()
            .filter(|r| targets.iter().any(|t| action_targets_match(&r.target, t)))
            .collect();
        if limit > 0 && matched.len() > limit {
            matched = matched.split_off(matched.len() - limit);
        }
        Ok(matched)
    }

    pub fn write_brief_md_projection(&self, md: &str) {
        let path = self.store_dir.join("brief.md");
        let _ = atomic_write(&path, md.as_bytes());
    }

    pub fn set_hold(
        &self,
        holder: &str,
        raw_target: &str,
        raw_reason: &str,
        until: Option<&str>,
        allow_secret_like: bool,
        repo_root: Option<&Path>,
    ) -> Result<Hold, AppError> {
        let target = Self::normalize_hold_target(raw_target, repo_root)?;
        let reason = guard_text(
            "reason",
            raw_reason.trim(),
            &self.config.security,
            allow_secret_like,
        )?;
        if reason.is_empty() {
            return Err(AppError::InvalidInput(
                "hold `--reason` cannot be empty".into(),
            ));
        }
        let now = now_utc();
        let now_str = fmt_ts(now);
        let until_at = until
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|u| Self::parse_hold_until(u, now))
            .transpose()?;

        self.expire_lapsed_holds(now)?;

        // Update existing active hold by the same holder on the same target if present.
        let existing_id: Option<String> = self
            .conn
            .query_row(
                "SELECT id FROM holds WHERE status = 'active' AND target = ?1 AND holder = ?2 LIMIT 1",
                params![target, holder],
                |row| row.get(0),
            )
            .optional()?;

        let id = match existing_id {
            Some(eid) => {
                self.conn.execute(
                    "UPDATE holds SET reason = ?2, until_at = ?3 WHERE id = ?1",
                    params![eid, reason, until_at],
                )?;
                eid
            }
            None => {
                let nid = new_ulid();
                self.conn.execute(
                    "INSERT INTO holds (id, target, holder, reason, until_at, status, created_at, cleared_at, cleared_by)
                     VALUES (?1, ?2, ?3, ?4, ?5, 'active', ?6, NULL, NULL)",
                    params![nid, target, holder, reason, until_at, now_str],
                )?;
                nid
            }
        };

        self.append_event(
            holder,
            "hold.set",
            Some(&id),
            &serde_json::json!({
                "id": id,
                "target": target,
                "holder": holder,
                "reason": reason,
                "until_at": until_at,
            }),
        )?;

        Ok(Hold {
            id,
            target,
            holder: holder.to_string(),
            reason,
            until_at,
            status: "active".to_string(),
            created_at: now_str.clone(),
            cleared_at: None,
            cleared_by: None,
            age: format_relative_age(&now_str, now),
        })
    }

    pub fn release_hold(
        &self,
        actor: &str,
        target_or_id: &str,
        repo_root: Option<&Path>,
    ) -> Result<usize, AppError> {
        let trimmed = target_or_id.trim();
        if trimmed.is_empty() {
            return Err(AppError::InvalidInput(
                "hold target or id cannot be empty".into(),
            ));
        }
        let now = now_utc();
        let now_str = fmt_ts(now);
        self.expire_lapsed_holds(now)?;

        let norm =
            Self::normalize_hold_target(trimmed, repo_root).unwrap_or_else(|_| trimmed.to_string());
        let active = self.list_holds(false, None, repo_root)?;
        let mut released = 0usize;
        for h in active {
            if h.id == trimmed || action_targets_match(&h.target, &norm) {
                let n = self.conn.execute(
                    "UPDATE holds SET status = 'cleared', cleared_at = ?2, cleared_by = ?3 WHERE id = ?1 AND status = 'active'",
                    params![h.id, now_str, actor],
                )?;
                if n > 0 {
                    released += n;
                    self.append_event(
                        actor,
                        "hold.cleared",
                        Some(&h.id),
                        &serde_json::json!({ "id": h.id, "target": h.target, "cleared_by": actor }),
                    )?;
                }
            }
        }
        Ok(released)
    }

    pub fn list_holds(
        &self,
        include_inactive: bool,
        target_filter: Option<&str>,
        repo_root: Option<&Path>,
    ) -> Result<Vec<Hold>, AppError> {
        let now = now_utc();
        self.expire_lapsed_holds(now)?;

        let sql = if include_inactive {
            "SELECT id, target, holder, reason, until_at, status, created_at, cleared_at, cleared_by FROM holds ORDER BY created_at DESC"
        } else {
            "SELECT id, target, holder, reason, until_at, status, created_at, cleared_at, cleared_by FROM holds WHERE status = 'active' ORDER BY created_at DESC"
        };
        let mut stmt = self.conn.prepare(sql)?;
        let mut rows = stmt
            .query_map([], |row| {
                let created_at: String = row.get(6)?;
                let age = format_relative_age(&created_at, now);
                Ok(Hold {
                    id: row.get(0)?,
                    target: row.get(1)?,
                    holder: row.get(2)?,
                    reason: row.get(3)?,
                    until_at: row.get(4)?,
                    status: row.get(5)?,
                    created_at,
                    cleared_at: row.get(7)?,
                    cleared_by: row.get(8)?,
                    age,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;

        if let Some(raw_filter) = target_filter.map(str::trim).filter(|s| !s.is_empty()) {
            let norm = Self::normalize_hold_target(raw_filter, repo_root)
                .unwrap_or_else(|_| raw_filter.to_string());
            rows.retain(|h| h.id == raw_filter || action_targets_match(&h.target, &norm));
        }
        Ok(rows)
    }

    pub fn holds_matching_targets(
        &self,
        targets: &[String],
        exclude_holder: Option<&str>,
        repo_root: Option<&Path>,
    ) -> Result<Vec<Hold>, AppError> {
        if targets.is_empty() {
            return Ok(Vec::new());
        }
        let active = self.list_holds(false, None, repo_root)?;
        if active.is_empty() {
            return Ok(Vec::new());
        }

        let mut expanded: Vec<String> = targets.to_vec();
        if let Ok(open_tasks) = self.list_tasks(false) {
            for t in open_tasks {
                let linked = targets.iter().any(|cand| {
                    cand == &t.id
                        || t.url
                            .as_deref()
                            .is_some_and(|u| action_targets_match(u, cand))
                        || t.scope.iter().any(|s| action_targets_match(s, cand))
                });
                if linked {
                    expanded.push(t.id.clone());
                    if let Some(ref u) = t.url {
                        expanded.push(u.clone());
                    }
                    expanded.extend(t.scope);
                }
            }
        }

        let excl = exclude_holder.map(|h| h.trim().trim_start_matches('@'));
        let mut matched = Vec::new();
        for h in active {
            if let Some(eh) = excl {
                if h.holder.trim().trim_start_matches('@') == eh {
                    continue;
                }
            }
            if expanded.iter().any(|t| action_targets_match(&h.target, t)) {
                matched.push(h);
            }
        }
        Ok(matched)
    }

    pub(super) fn active_holds_for_task_parts(
        &self,
        task_id: &str,
        url: Option<&str>,
        scope: &[String],
        repo_root: Option<&Path>,
    ) -> Result<Vec<Hold>, AppError> {
        let mut targets = vec![task_id.to_string()];
        if let Some(u) = url {
            targets.push(u.to_string());
        }
        targets.extend(scope.iter().cloned());
        self.holds_matching_targets(&targets, None, repo_root)
    }

    fn expire_lapsed_holds(&self, now: DateTime<Utc>) -> Result<(), AppError> {
        let now_str = fmt_ts(now);
        self.conn.execute(
            "UPDATE holds SET status = 'expired' WHERE status = 'active' AND until_at IS NOT NULL AND until_at < ?1",
            params![now_str],
        )?;
        Ok(())
    }

    fn normalize_hold_target(raw: &str, repo_root: Option<&Path>) -> Result<String, AppError> {
        let t = raw.trim();
        if t.is_empty() {
            return Err(AppError::InvalidInput("hold target cannot be empty".into()));
        }
        if let Some(num) = t.strip_prefix("pr#") {
            let trimmed = num.trim();
            if !trimmed.is_empty() && trimmed.chars().all(|c| c.is_ascii_digit()) {
                return Ok(format!("pr:{trimmed}"));
            }
        }
        normalize_scope_target(t, repo_root)
    }

    fn parse_hold_until(raw: &str, now: DateTime<Utc>) -> Result<String, AppError> {
        let trimmed = raw.trim();
        if let Ok(ts) = parse_ts(trimmed) {
            return Ok(fmt_ts(ts));
        }
        let lower = trimmed.to_ascii_lowercase();
        let (num_part, unit) = lower.split_at(lower.len().saturating_sub(1));
        if let Ok(val) = num_part.parse::<i64>() {
            if val > 0 {
                let dur = match unit {
                    "s" => Some(Duration::seconds(val)),
                    "m" => Some(Duration::minutes(val)),
                    "h" => Some(Duration::hours(val)),
                    "d" => Some(Duration::days(val)),
                    "w" => Some(Duration::weeks(val)),
                    _ => None,
                };
                if let Some(d) = dur {
                    return Ok(fmt_ts(now + d));
                }
            }
        }
        Err(AppError::InvalidInput(format!(
            "invalid hold `--until` value `{raw}`; expected RFC3339 timestamp or duration like `30m`, `4h`, `2d`"
        )))
    }
}
