use super::*;

impl Store {
    pub(super) fn read_handoff_tuple(row: &rusqlite::Row<'_>) -> rusqlite::Result<RawHandoffRow> {
        Ok(RawHandoffRow {
            payload: row.get(0)?,
            status: row.get(1)?,
            durable: row.get::<_, i64>(2)? != 0,
            accepted_by: row.get(3)?,
            dismissed_by: row.get(4)?,
        })
    }

    pub(super) fn decode_handoff_row(row: RawHandoffRow) -> Result<Handoff, AppError> {
        let mut h: Handoff = serde_json::from_str(&row.payload)
            .map_err(|e| AppError::Internal(anyhow::anyhow!(e)))?;
        h.status = row.status;
        h.durable = row.durable;
        h.accepted_by = row.accepted_by;
        if row.dismissed_by.is_some() {
            h.dismissed_by = row.dismissed_by;
        }
        Ok(h)
    }

    fn sanitize_recipient_id(raw: &str) -> Result<String, AppError> {
        let trimmed = raw.trim();
        let stripped = trimmed.trim_start_matches('@').trim();
        if stripped.is_empty() {
            return Err(AppError::InvalidInput(
                "recipient cannot be empty or `@` alone".into(),
            ));
        }
        if trimmed.starts_with('/')
            || stripped.contains('/')
            || stripped.contains('\\')
            || stripped.chars().any(char::is_whitespace)
        {
            return Err(AppError::InvalidInput(format!(
                "invalid recipient `{trimmed}`: placeholder or path-like ids are not allowed; pass a known agent id (see `parley status`)"
            )));
        }
        Ok(stripped.to_string())
    }

    fn closest_agent_ids(&self, target: &str, limit: usize) -> Result<Vec<String>, AppError> {
        let mut stmt = self
            .conn
            .prepare("SELECT agent_id FROM sessions ORDER BY last_seen_at DESC")?;
        let mut all = stmt
            .query_map([], |row| row.get::<_, String>(0))?
            .collect::<Result<Vec<_>, _>>()?;
        let needle = target.to_ascii_lowercase();
        all.sort_by_key(|aid| {
            let low = aid.to_ascii_lowercase();
            let contains = low.contains(&needle) || needle.contains(&low);
            let dist = Self::str_edit_distance(&needle, &low);
            (!contains, dist, low)
        });
        all.truncate(limit);
        Ok(all)
    }

    pub fn find_likely_successor(
        &self,
        old_agent_id: &str,
        now: DateTime<Utc>,
    ) -> Result<Option<(String, String)>, AppError> {
        let sessions = self.list_sessions(false)?;
        let live_ids: BTreeSet<String> = sessions
            .iter()
            .filter(|s| {
                s.agent_id != old_agent_id
                    && matches!(s.status.as_str(), "active" | "stale" | "blocked")
            })
            .map(|s| s.agent_id.clone())
            .collect();
        if live_ids.is_empty() {
            return Ok(None);
        }

        // 1. Explicit `--replaces <old_agent_id>` declaration wins first.
        if let Some(s) = sessions.iter().find(|s| {
            live_ids.contains(&s.agent_id) && s.replaces_agent_id.as_deref() == Some(old_agent_id)
        }) {
            return Ok(Some((
                s.agent_id.clone(),
                "declared replacement via `--replaces`".to_string(),
            )));
        }

        // 2. Live agent now holding a `lane:` or path claim overlapping `old_agent_id`'s latest claims.
        let mut old_claim_stmt = self.conn.prepare(
            "SELECT globs_json, exclusions_json FROM claims WHERE agent_id = ?1 ORDER BY created_at DESC LIMIT 10",
        )?;
        let old_claims: Vec<(Vec<String>, Vec<String>)> = old_claim_stmt
            .query_map(params![old_agent_id], |row| {
                let g: String = row.get(0)?;
                let e: String = row.get(1)?;
                Ok((
                    serde_json::from_str::<Vec<String>>(&g).unwrap_or_default(),
                    serde_json::from_str::<Vec<String>>(&e).unwrap_or_default(),
                ))
            })?
            .collect::<Result<Vec<_>, _>>()?;

        let mut old_lanes: Vec<String> = Vec::new();
        let mut old_all_globs: Vec<(Vec<String>, Vec<String>)> = Vec::new();
        for (globs, excls) in old_claims {
            for g in &globs {
                if g.starts_with("lane:") && !old_lanes.contains(g) {
                    old_lanes.push(g.clone());
                }
            }
            old_all_globs.push((globs, excls));
        }

        let live_claims = self.list_claims(false)?;
        // Check `lane:` claim overlap before arbitrary path overlap.
        if !old_lanes.is_empty() {
            for c in &live_claims {
                if !live_ids.contains(&c.agent_id) {
                    continue;
                }
                let matched_lanes: Vec<String> = c
                    .globs
                    .iter()
                    .filter(|g| {
                        g.starts_with("lane:") && old_lanes.iter().any(|og| globs_overlap(og, g))
                    })
                    .cloned()
                    .collect();
                if !matched_lanes.is_empty() {
                    return Ok(Some((
                        c.agent_id.clone(),
                        format!("now holds its lane claim(s) `{}`", matched_lanes.join(", ")),
                    )));
                }
            }
        }
        for c in &live_claims {
            if !live_ids.contains(&c.agent_id) {
                continue;
            }
            for (og, oe) in &old_all_globs {
                let overlap = globs_overlap_with_exclusions(og, oe, &c.globs, &c.exclusions);
                if !overlap.is_empty() {
                    return Ok(Some((
                        c.agent_id.clone(),
                        format!("now holds overlapping claim `{}`", overlap.join(", ")),
                    )));
                }
            }
        }

        // 3. Live agent owning open tasks in `old_agent_id`'s task/claim scope.
        let tasks = self.list_tasks(true)?;
        let mut old_scopes: Vec<String> = old_lanes;
        for (og, _) in &old_all_globs {
            for g in og {
                if !old_scopes.contains(g) {
                    old_scopes.push(g.clone());
                }
            }
        }
        for t in &tasks {
            let owned_by_old = t
                .owner
                .as_deref()
                .map(|o| o.trim().trim_start_matches('@') == old_agent_id)
                .unwrap_or(false);
            if owned_by_old {
                for s in &t.scope {
                    if !old_scopes.contains(s) {
                        old_scopes.push(s.clone());
                    }
                }
            }
        }
        if !old_scopes.is_empty() {
            for t in &tasks {
                if matches!(t.status.as_str(), "done" | "cancelled") {
                    continue;
                }
                let Some(owner) = t.owner.as_deref().map(|o| o.trim().trim_start_matches('@'))
                else {
                    continue;
                };
                if !live_ids.contains(owner) {
                    continue;
                }
                if t.scope
                    .iter()
                    .any(|s| old_scopes.iter().any(|os| globs_overlap(os, s)))
                {
                    return Ok(Some((
                        owner.to_string(),
                        format!("now owns open task `{}` in its scope", t.id),
                    )));
                }
            }
        }
        let _ = now;
        Ok(None)
    }

    pub fn replace_agent(
        &self,
        new_agent_id: &str,
        old_agent_id: &str,
    ) -> Result<ReplaceResult, AppError> {
        let old = Self::sanitize_recipient_id(old_agent_id)?;
        if old == new_agent_id {
            return Err(AppError::InvalidInput(format!(
                "`--replaces` agent `{old}` cannot be the same as caller `{new_agent_id}`"
            )));
        }
        let now_str = fmt_ts(now_utc());
        self.conn.execute(
            "UPDATE sessions SET replaces_agent_id = ?2 WHERE agent_id = ?1",
            params![new_agent_id, old],
        )?;

        let mut task_stmt = self.conn.prepare(
            "SELECT id, owner FROM tasks WHERE status NOT IN ('done', 'cancelled') AND owner IS NOT NULL",
        )?;
        let task_ids: Vec<String> = task_stmt
            .query_map([], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })?
            .collect::<Result<Vec<_>, _>>()?
            .into_iter()
            .filter(|(_, owner)| owner.trim().trim_start_matches('@') == old)
            .map(|(id, _)| id)
            .collect();
        let mut reassigned_tasks = 0usize;
        for tid in &task_ids {
            reassigned_tasks += self.conn.execute(
                "UPDATE tasks SET owner = ?2, updated_at = ?3 WHERE id = ?1",
                params![tid, new_agent_id, now_str],
            )?;
        }

        let mut h_stmt = self.conn.prepare(
            "SELECT payload_json, status, durable, accepted_by, dismissed_by
             FROM handoffs
             WHERE status = 'pending' AND recipient IS NOT NULL",
        )?;
        let h_rows = h_stmt
            .query_map([], Self::read_handoff_tuple)?
            .collect::<Result<Vec<_>, _>>()?;
        let mut reassigned_handoffs = 0usize;
        for raw in h_rows {
            let mut h = Self::decode_handoff_row(raw)?;
            if h.to.as_deref().map(|t| t.trim().trim_start_matches('@')) == Some(old.as_str()) {
                h.to = Some(new_agent_id.to_string());
                let payload_json = serde_json::to_string(&h)
                    .map_err(|e| AppError::Internal(anyhow::anyhow!(e)))?;
                reassigned_handoffs += self.conn.execute(
                    "UPDATE handoffs SET recipient = ?2, payload_json = ?3 WHERE id = ?1",
                    params![h.id, new_agent_id, payload_json],
                )?;
            }
        }

        self.append_event(
            new_agent_id,
            "session.replaces",
            Some(&old),
            &serde_json::json!({
                "old_agent_id": old,
                "new_agent_id": new_agent_id,
                "reassigned_tasks": reassigned_tasks,
                "reassigned_handoffs": reassigned_handoffs,
            }),
        )?;

        Ok(ReplaceResult {
            old_agent_id: old,
            new_agent_id: new_agent_id.to_string(),
            reassigned_tasks,
            reassigned_handoffs,
        })
    }

    pub(crate) fn validate_recipient_agent(
        &self,
        raw: &str,
        allow_unknown: bool,
        now: DateTime<Utc>,
    ) -> Result<(String, Vec<String>), AppError> {
        let agent_id = Self::sanitize_recipient_id(raw)?;
        #[allow(clippy::type_complexity)]
        let known: Option<(String, String, Option<String>, Option<String>, Option<String>, String)> = self
            .conn
            .query_row(
                "SELECT status, lease_expires_at, blocked_reason, stop_reason, stopped_at, last_seen_at FROM sessions WHERE agent_id = ?1 LIMIT 1",
                params![agent_id],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?, row.get(5)?)),
            )
            .optional()?;
        let mut warnings = Vec::new();
        match known {
            None => {
                if !allow_unknown {
                    let suggestions = self.closest_agent_ids(&agent_id, 3)?;
                    let hint = if suggestions.is_empty() {
                        "no sessions have joined this store yet".to_string()
                    } else {
                        format!(
                            "closest known agent(s): {}",
                            suggestions
                                .iter()
                                .map(|s| format!("`{s}`"))
                                .collect::<Vec<_>>()
                                .join(", ")
                        )
                    };
                    return Err(AppError::InvalidInput(format!(
                        "unknown recipient `{agent_id}`; {hint}. Pass `--allow-unknown-recipient` if the agent is planned"
                    )));
                }
                warnings.push(format!(
                    "recipient `@{agent_id}` matches no known session in this store"
                ));
            }
            Some((
                raw_status,
                lease_exp,
                blocked_reason,
                stop_reason,
                stopped_at,
                last_seen_at,
            )) => {
                let eff = self.effective_status(&raw_status, &lease_exp, now);
                let successor_note =
                    if matches!(eff.as_str(), "stopped" | "left" | "expired" | "stale") {
                        self.find_likely_successor(&agent_id, now)?
                            .map(|(succ, why)| format!("; likely successor: @{succ} ({why})"))
                            .unwrap_or_default()
                    } else {
                        String::new()
                    };
                if raw_status == "active" && matches!(eff.as_str(), "stale" | "expired") {
                    let age = format_relative_age(&lease_exp, now);
                    warnings.push(format!(
                        "recipient `@{agent_id}` lease has expired ({age}, effective status `{eff}`, un-swept){successor_note}"
                    ));
                } else if eff == "stopped" {
                    let anchor = stopped_at.as_deref().unwrap_or(&last_seen_at);
                    let age = format_relative_age(anchor, now);
                    let reason_note = stop_reason
                        .as_deref()
                        .or(blocked_reason.as_deref())
                        .map(|r| format!(" ({r})"))
                        .unwrap_or_default();
                    warnings.push(format!(
                        "recipient `@{agent_id}` stopped {age}{reason_note}{successor_note}"
                    ));
                } else if matches!(eff.as_str(), "away" | "blocked") {
                    let reason_note = blocked_reason
                        .as_deref()
                        .map(|r| format!(" ({r})"))
                        .unwrap_or_default();
                    warnings.push(format!(
                        "recipient `@{agent_id}` is currently `{eff}`{reason_note}"
                    ));
                } else if matches!(eff.as_str(), "expired" | "left") {
                    let anchor = if eff == "expired" {
                        &lease_exp
                    } else {
                        &last_seen_at
                    };
                    let age = format_relative_age(anchor, now);
                    let reason_note = blocked_reason
                        .as_deref()
                        .map(|r| format!(" ({r})"))
                        .unwrap_or_default();
                    warnings.push(format!(
                        "recipient `@{agent_id}` is `{eff}` ({age}){reason_note}{successor_note}"
                    ));
                }
            }
        }
        Ok((agent_id, warnings))
    }

    pub fn list_stopped_peer_summaries(
        &self,
        now: DateTime<Utc>,
    ) -> Result<Vec<StoppedPeerSummary>, AppError> {
        let mut stmt = self.conn.prepare(
            "SELECT agent_id, COALESCE(stopped_at, last_seen_at), COALESCE(stop_reason, summary)
             FROM sessions
             WHERE status = 'stopped'
             ORDER BY COALESCE(stopped_at, last_seen_at) DESC",
        )?;
        let rows = stmt
            .query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, Option<String>>(2)?,
                ))
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows
            .into_iter()
            .map(|(agent_id, stopped_at, reason)| {
                let age = format_relative_age(&stopped_at, now);
                StoppedPeerSummary {
                    agent_id,
                    stopped_at,
                    reason,
                    age,
                }
            })
            .collect())
    }

    pub fn list_orphaned_handoffs(
        &self,
        now: DateTime<Utc>,
    ) -> Result<Vec<OrphanHandoffSummary>, AppError> {
        let sessions = self.list_sessions(true)?;
        let mut status_by_agent: BTreeMap<String, String> = BTreeMap::new();
        for mut s in sessions {
            s.status = self.effective_status(&s.status, &s.lease_expires_at, now);
            status_by_agent.insert(s.agent_id, s.status);
        }
        let mut out = Vec::new();
        for h in self.list_handoffs(false)? {
            let Some(raw_to) = h.to.as_deref() else {
                continue;
            };
            let to = raw_to.trim().trim_start_matches('@');
            if to.is_empty() || to == "#all" {
                continue;
            }
            let st = status_by_agent
                .get(to)
                .map(String::as_str)
                .unwrap_or("unknown");
            if matches!(st, "stopped" | "expired" | "unknown") {
                out.push(OrphanHandoffSummary {
                    id: h.id,
                    from: h.from,
                    to: to.to_string(),
                    recipient_status: st.to_string(),
                    summary: h.summary,
                    task_id: h.task_id,
                });
            }
        }
        Ok(out)
    }

    pub fn list_orphaned_requests(
        &self,
        now: DateTime<Utc>,
    ) -> Result<Vec<OrphanRequestSummary>, AppError> {
        let sessions = self.list_sessions(true)?;
        let mut status_by_agent: BTreeMap<String, String> = BTreeMap::new();
        for mut s in sessions {
            s.status = self.effective_status(&s.status, &s.lease_expires_at, now);
            status_by_agent.insert(s.agent_id, s.status);
        }
        let mut out = Vec::new();
        for m in self.list_open_questions(None)? {
            if m.from == "system" {
                continue;
            }
            let direct_targets: Vec<String> =
                m.to.iter()
                    .filter(|t| !t.starts_with('#'))
                    .map(|t| t.trim().trim_start_matches('@').to_string())
                    .filter(|t| !t.is_empty())
                    .collect();
            if direct_targets.is_empty() {
                continue;
            }
            let has_live_target = direct_targets.iter().any(|t| {
                status_by_agent.get(t).is_some_and(|st| {
                    matches!(st.as_str(), "active" | "stale" | "away" | "blocked")
                })
            });
            if has_live_target {
                continue;
            }
            let worst_status = direct_targets
                .iter()
                .filter_map(|t| {
                    status_by_agent
                        .get(t)
                        .map(String::as_str)
                        .or(Some("unknown"))
                })
                .find(|st| matches!(*st, "stopped" | "expired" | "unknown"))
                .unwrap_or("unknown");
            let single_line = m.body.replace('\n', " ");
            let preview: String = single_line.chars().take(120).collect();
            let body_preview = if single_line.chars().count() > 120 {
                format!("{preview}...")
            } else {
                preview
            };
            out.push(OrphanRequestSummary {
                seq: m.seq,
                from: m.from,
                to: m.to,
                recipient_status: worst_status.to_string(),
                body_preview,
                thread_id: m.thread_id,
            });
        }
        Ok(out)
    }

    pub fn stale_cursor_detail(
        &self,
        agent_id: &str,
        cursor: i64,
    ) -> Result<Option<String>, AppError> {
        let max_read: Option<i64> = self
            .conn
            .query_row(
                "SELECT MAX(seq) FROM message_reads WHERE agent_id = ?1",
                params![agent_id],
                |row| row.get(0),
            )
            .optional()?
            .flatten();
        if let Some(mr) = max_read.filter(|&s| s > cursor) {
            return Ok(Some(format!(
                "read cursor is at seq {cursor}, behind already-read/replied message #{mr}; run `parley brief --ack` to advance it"
            )));
        }
        let max_write: Option<i64> = self
            .conn
            .query_row(
                "SELECT MAX(seq) FROM events WHERE actor = ?1",
                params![agent_id],
                |row| row.get(0),
            )
            .optional()?
            .flatten();
        if let Some(mw) = max_write.filter(|&s| s > cursor) {
            let unread_before_write: i64 = self.conn.query_row(
                "SELECT COUNT(*) FROM messages WHERE seq > ?1 AND seq <= ?2 AND sender != ?3 AND corrected_by IS NULL AND retracted_by IS NULL",
                params![cursor, mw, agent_id],
                |row| row.get(0),
            )?;
            if unread_before_write >= 3 {
                return Ok(Some(format!(
                    "read cursor has been stuck at seq {cursor} while you posted up to seq {mw} ({unread_before_write} earlier message(s) remain un-acked); pass `--ack` on `parley brief`"
                )));
            }
        }
        Ok(None)
    }

    pub fn list_orphan_pending_handoffs(&self) -> Result<Vec<Handoff>, AppError> {
        let mut stmt = self.conn.prepare(
            "SELECT h.payload_json, h.status, h.durable, h.accepted_by, h.dismissed_by
             FROM handoffs h
             WHERE h.status = 'pending'
               AND h.recipient IS NOT NULL
               AND TRIM(h.recipient) != ''
               AND TRIM(h.recipient) != '#all'
               AND LTRIM(TRIM(h.recipient), '@') NOT IN (SELECT agent_id FROM sessions)
             ORDER BY h.created_at ASC",
        )?;
        let rows = stmt
            .query_map([], Self::read_handoff_tuple)?
            .collect::<Result<Vec<_>, _>>()?;
        rows.into_iter().map(Self::decode_handoff_row).collect()
    }

    fn normalize_recipient_key(to: Option<&str>) -> Option<String> {
        to.map(|t| t.trim().trim_start_matches('@').to_string())
            .filter(|t| !t.is_empty())
    }

    fn str_edit_distance(a: &str, b: &str) -> usize {
        let a_chars: Vec<char> = a.chars().collect();
        let b_chars: Vec<char> = b.chars().collect();
        let mut prev: Vec<usize> = (0..=b_chars.len()).collect();
        let mut curr = vec![0; b_chars.len() + 1];
        for (i, ac) in a_chars.iter().enumerate() {
            curr[0] = i + 1;
            for (j, bc) in b_chars.iter().enumerate() {
                let cost = usize::from(ac != bc);
                curr[j + 1] = (prev[j + 1] + 1).min(curr[j] + 1).min(prev[j] + cost);
            }
            std::mem::swap(&mut prev, &mut curr);
        }
        prev[b_chars.len()]
    }

    fn validate_handoff_task_id(&self, task_id: &str) -> Result<String, AppError> {
        let trimmed = task_id.trim();
        if trimmed.is_empty() {
            return Err(AppError::InvalidInput(
                "`--task` cannot be empty; omit `--task` or pass an existing task id".into(),
            ));
        }
        if self.get_task(trimmed)?.is_some() {
            return Ok(trimmed.to_string());
        }
        let tasks = self.list_tasks(true)?;
        if tasks.is_empty() {
            return Err(AppError::InvalidInput(format!(
                "unknown task `{trimmed}`; no tasks exist yet (create one with `parley task add --id ... --title ...`)"
            )));
        }
        let needle = trimmed.to_ascii_lowercase();
        let needle_tokens: Vec<&str> = needle
            .split(|c: char| !c.is_ascii_alphanumeric())
            .filter(|s| !s.is_empty())
            .collect();
        let best = tasks.iter().min_by_key(|t| {
            let id_low = t.id.to_ascii_lowercase();
            let title_low = t.title.to_ascii_lowercase();
            let exact_ci = id_low == needle;
            let contains =
                id_low.contains(&needle) || title_low.contains(&needle) || needle.contains(&id_low);
            let token_hits = needle_tokens
                .iter()
                .filter(|tok| title_low.contains(*tok) || id_low.contains(*tok))
                .count();
            let dist = Self::str_edit_distance(&needle, &id_low)
                .min(Self::str_edit_distance(&needle, &title_low));
            (!exact_ci, !contains, std::cmp::Reverse(token_hits), dist)
        });
        let suggestion = best
            .map(|t| format!("; closest match: `{}` ({})", t.id, t.title))
            .unwrap_or_default();
        Err(AppError::InvalidInput(format!(
            "unknown task `{trimmed}`{suggestion}. Pass a valid task id from `parley task list`"
        )))
    }

    pub fn create_handoff(
        &self,
        req: HandoffCreateRequest,
        repo_root: Option<&Path>,
    ) -> Result<Handoff, AppError> {
        let summary = guard_text(
            "summary",
            req.summary.trim(),
            &self.config.security,
            req.allow_secret_like,
        )?;
        if summary.is_empty() {
            return Err(AppError::InvalidInput(
                "handoff `summary` cannot be empty".into(),
            ));
        }
        let mut norm_changed = Vec::with_capacity(req.changed_files.len());
        for f in &req.changed_files {
            norm_changed.push(normalize_repo_path(f, repo_root)?);
        }

        let mut remaining = Vec::with_capacity(req.remaining.len());
        for r in &req.remaining {
            remaining.push(guard_text(
                "remaining",
                r,
                &self.config.security,
                req.allow_secret_like,
            )?);
        }
        let mut risks = Vec::with_capacity(req.risks.len());
        for r in &req.risks {
            risks.push(guard_text(
                "risks",
                r,
                &self.config.security,
                req.allow_secret_like,
            )?);
        }

        let verified = guard_verified(req.verified, &self.config.security, req.allow_secret_like)?;

        let is_fresh = req.id.is_none();
        let task_id = match req.task_id {
            Some(tid) if is_fresh => Some(self.validate_handoff_task_id(&tid)?),
            other => other,
        };
        let mut warnings = Vec::new();
        let normalized_to = match req.to {
            Some(raw_to) => {
                if raw_to.trim() == "#all" {
                    Some("#all".to_string())
                } else if is_fresh {
                    let (canonical, warns) = self.validate_recipient_agent(
                        &raw_to,
                        req.allow_unknown_recipient,
                        now_utc(),
                    )?;
                    warnings.extend(warns);
                    Some(canonical)
                } else {
                    Self::sanitize_recipient_id(&raw_to).ok()
                }
            }
            None => None,
        };

        let id = req.id.unwrap_or_else(new_ulid);
        let created_at = req.created_at.unwrap_or_else(|| fmt_ts(now_utc()));

        if is_fresh {
            self.supersede_pending_handoffs(
                &req.from,
                task_id.as_deref(),
                normalized_to.as_deref(),
                req.durable,
                &id,
                req.supersedes.as_deref(),
            )?;
        }

        if is_fresh && normalized_to.is_none() {
            if let Some(ref tid) = task_id {
                warnings.push(format!(
                    "handoff created without `--to` for task `{tid}`; consider `parley task note {tid} \"...\"` for progress notes"
                ));
            } else {
                warnings.push(
                    "handoff created without `--to` (broadcast to all peers); pass `--to @agent` or use `parley brief --summary \"...\"` / `parley msg` for a status note".to_string(),
                );
            }
        }

        let mut handoff = Handoff {
            id: id.clone(),
            from: req.from.clone(),
            to: normalized_to,
            task_id,
            branch: req.branch.clone(),
            summary: summary.clone(),
            changed_files: norm_changed,
            verified,
            remaining,
            risks,
            status: "pending".to_string(),
            durable: req.durable,
            durable_path: None,
            created_at: created_at.clone(),
            accepted_by: None,
            dismissed_by: None,
            warnings: Vec::new(),
        };

        let payload_json =
            serde_json::to_string(&handoff).map_err(|e| AppError::Internal(anyhow::anyhow!(e)))?;

        self.conn.execute(
            r#"
            INSERT INTO handoffs (id, sender, recipient, task_id, branch, summary, payload_json, status, durable, created_at, accepted_by, dismissed_by)
            VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, 'pending', ?8, ?9, NULL, NULL)
            ON CONFLICT(id) DO UPDATE SET
              summary = excluded.summary,
              payload_json = excluded.payload_json,
              durable = MAX(handoffs.durable, excluded.durable)
            "#,
            params![
                id,
                handoff.from,
                handoff.to,
                handoff.task_id,
                handoff.branch,
                handoff.summary,
                payload_json,
                if handoff.durable { 1 } else { 0 },
                created_at
            ],
        )?;

        self.append_event(
            &handoff.from,
            "handoff.created",
            Some(&id),
            &serde_json::json!({ "to": handoff.to, "task_id": handoff.task_id, "durable": handoff.durable }),
        )?;

        handoff.warnings = warnings;
        Ok(handoff)
    }

    pub fn amend_handoff(
        &self,
        req: HandoffAmendRequest,
        repo_root: Option<&Path>,
    ) -> Result<Handoff, AppError> {
        self.sweep_handoffs(now_utc())?;
        let mut h = self.get_handoff(&req.handoff_id)?.ok_or_else(|| {
            AppError::InvalidInput(format!("handoff `{}` not found", req.handoff_id))
        })?;
        if h.status != "pending" {
            return Err(AppError::InvalidInput(format!(
                "handoff `{}` is `{}` and cannot be amended (must be `pending`)",
                req.handoff_id, h.status
            )));
        }
        if h.from != req.agent_id {
            return Err(AppError::InvalidInput(format!(
                "only the sender `{}` may amend handoff `{}` (caller is `{}`)",
                h.from, req.handoff_id, req.agent_id
            )));
        }

        let mut extra_warnings = Vec::new();
        if let Some(new_to) = req.to {
            h.to = match new_to {
                Some(raw_to) => {
                    if raw_to.trim() == "#all" {
                        Some("#all".to_string())
                    } else {
                        let (canonical, warns) = self.validate_recipient_agent(
                            &raw_to,
                            req.allow_unknown_recipient,
                            now_utc(),
                        )?;
                        extra_warnings.extend(warns);
                        Some(canonical)
                    }
                }
                None => None,
            };
        }
        if let Some(new_task) = req.task_id {
            h.task_id = match new_task {
                Some(tid) => Some(self.validate_handoff_task_id(&tid)?),
                None => None,
            };
        }
        if let Some(new_summary) = req.summary {
            let trimmed = guard_text(
                "summary",
                new_summary.trim(),
                &self.config.security,
                req.allow_secret_like,
            )?;
            if trimmed.is_empty() {
                return Err(AppError::InvalidInput(
                    "handoff `summary` cannot be empty".into(),
                ));
            }
            h.summary = trimmed;
        }
        if let Some(files) = req.changed_files {
            let mut norm = Vec::with_capacity(files.len());
            for f in &files {
                norm.push(normalize_repo_path(f, repo_root)?);
            }
            h.changed_files = norm;
        }
        if let Some(verified) = req.verified {
            h.verified = guard_verified(verified, &self.config.security, req.allow_secret_like)?;
        }
        if let Some(rem) = req.remaining {
            let mut guarded = Vec::with_capacity(rem.len());
            for r in &rem {
                guarded.push(guard_text(
                    "remaining",
                    r,
                    &self.config.security,
                    req.allow_secret_like,
                )?);
            }
            h.remaining = guarded;
        }
        if let Some(risks) = req.risks {
            let mut guarded = Vec::with_capacity(risks.len());
            for r in &risks {
                guarded.push(guard_text(
                    "risks",
                    r,
                    &self.config.security,
                    req.allow_secret_like,
                )?);
            }
            h.risks = guarded;
        }
        if let Some(durable) = req.durable {
            h.durable = h.durable || durable;
        }

        let payload_json =
            serde_json::to_string(&h).map_err(|e| AppError::Internal(anyhow::anyhow!(e)))?;
        self.conn.execute(
            "UPDATE handoffs SET recipient = ?2, task_id = ?3, summary = ?4, payload_json = ?5, durable = ?6 WHERE id = ?1",
            params![
                h.id,
                h.to,
                h.task_id,
                h.summary,
                payload_json,
                if h.durable { 1 } else { 0 }
            ],
        )?;
        self.append_event(
            &req.agent_id,
            "handoff.amended",
            Some(&h.id),
            &serde_json::json!({ "to": h.to, "task_id": h.task_id }),
        )?;
        h.warnings = extra_warnings;
        Ok(h)
    }

    /// Whether `agent_id` may act as the recipient of `h`: the agent it is addressed to, a
    /// person, or anyone when it names nobody.
    fn is_recipient(h: &Handoff, agent_id: &str) -> bool {
        agent_id == "human"
            || Self::normalize_recipient_key(h.to.as_deref()).is_none_or(|r| r == agent_id)
    }

    /// Accepts a pending handoff. An agent it is not addressed to has to `force` it with a
    /// `reason`; the sender and the addressee are told.
    pub fn accept_handoff(
        &self,
        handoff_id: &str,
        agent_id: &str,
        force: bool,
        reason: Option<&str>,
    ) -> Result<Handoff, AppError> {
        self.sweep_handoffs(now_utc())?;
        self.in_write_tx(|| self.accept_pending_handoff(handoff_id, agent_id, force, reason))
    }

    fn accept_pending_handoff(
        &self,
        handoff_id: &str,
        agent_id: &str,
        force: bool,
        reason: Option<&str>,
    ) -> Result<Handoff, AppError> {
        let mut h = self
            .get_handoff(handoff_id)?
            .ok_or_else(|| AppError::InvalidInput(format!("handoff `{handoff_id}` not found")))?;
        if h.status != "pending" {
            return Err(AppError::InvalidInput(format!(
                "handoff `{handoff_id}` is `{}` and cannot be accepted (must be `pending`)",
                h.status
            )));
        }
        let taken_over = !Self::is_recipient(&h, agent_id);
        let reason = guard_opt_text(
            "reason",
            reason
                .map(str::trim)
                .filter(|r| !r.is_empty())
                .map(str::to_string),
            &self.config.security,
            false,
        )?;
        if taken_over && !(force && reason.is_some()) {
            return Err(AppError::InvalidInput(format!(
                "handoff `{handoff_id}` is addressed to `{}`, not to `{agent_id}`; to take it \
                 over anyway, accept it with `force` and a `reason` (CLI: `--force --reason \
                 \"<why>\"`). The sender and the addressee are told",
                h.to.as_deref().unwrap_or("-")
            )));
        }
        h.status = "accepted".to_string();
        h.accepted_by = Some(agent_id.to_string());
        let payload_json =
            serde_json::to_string(&h).map_err(|e| AppError::Internal(anyhow::anyhow!(e)))?;
        self.conn.execute(
            "UPDATE handoffs SET status = 'accepted', accepted_by = ?2, payload_json = ?3 WHERE id = ?1",
            params![handoff_id, agent_id, payload_json],
        )?;
        self.append_event(
            agent_id,
            "handoff.accepted",
            Some(handoff_id),
            &if taken_over {
                serde_json::json!({ "accepted_by": agent_id, "to": h.to, "reason": reason })
            } else {
                serde_json::json!({ "accepted_by": agent_id })
            },
        )?;
        if taken_over {
            let mut to: Vec<String> = Self::normalize_recipient_key(h.to.as_deref())
                .into_iter()
                .chain([h.from.clone()])
                .filter(|a| a != agent_id)
                .map(|a| format!("@{a}"))
                .collect();
            to.dedup();
            if !to.is_empty() {
                self.send_message(MessageSendRequest {
                    from: agent_id.to_string(),
                    to,
                    kind: "warning".to_string(),
                    body: format!(
                        "`{agent_id}` took over handoff `{handoff_id}`, which was addressed to \
                         `{}`. Reason: {}",
                        h.to.as_deref().unwrap_or("-"),
                        reason.as_deref().unwrap_or("-")
                    ),
                    refs: vec![handoff_id.to_string()],
                    allow_secret_like: true,
                    allow_unknown_recipient: true,
                    ..Default::default()
                })?;
            }
        }
        Ok(h)
    }

    pub fn dismiss_handoff(&self, handoff_id: &str, agent_id: &str) -> Result<Handoff, AppError> {
        self.sweep_handoffs(now_utc())?;
        self.in_write_tx(|| self.dismiss_pending_handoff(handoff_id, agent_id))
    }

    fn dismiss_pending_handoff(
        &self,
        handoff_id: &str,
        agent_id: &str,
    ) -> Result<Handoff, AppError> {
        let mut h = self
            .get_handoff(handoff_id)?
            .ok_or_else(|| AppError::InvalidInput(format!("handoff `{handoff_id}` not found")))?;
        if h.status != "pending" {
            return Err(AppError::InvalidInput(format!(
                "handoff `{handoff_id}` is `{}` and cannot be dismissed (must be `pending`)",
                h.status
            )));
        }
        if h.from != agent_id && !Self::is_recipient(&h, agent_id) {
            return Err(AppError::InvalidInput(format!(
                "agent `{agent_id}` is not authorized to dismiss handoff `{handoff_id}` (sender: `{}`, recipient: `{}`)",
                h.from,
                h.to.as_deref().unwrap_or("none")
            )));
        }
        h.status = "superseded".to_string();
        h.dismissed_by = Some(agent_id.to_string());
        let payload_json =
            serde_json::to_string(&h).map_err(|e| AppError::Internal(anyhow::anyhow!(e)))?;
        self.conn.execute(
            "UPDATE handoffs SET status = 'superseded', dismissed_by = ?3, payload_json = ?2 WHERE id = ?1",
            params![handoff_id, payload_json, agent_id],
        )?;
        self.append_event(
            agent_id,
            "handoff.dismissed",
            Some(handoff_id),
            &serde_json::json!({ "dismissed_by": agent_id }),
        )?;
        Ok(h)
    }

    fn supersede_pending_handoffs(
        &self,
        sender: &str,
        task_id: Option<&str>,
        recipient: Option<&str>,
        incoming_durable: bool,
        new_handoff_id: &str,
        explicit_supersedes: Option<&str>,
    ) -> Result<(), AppError> {
        if let Some(target_id) = explicit_supersedes.map(str::trim).filter(|s| !s.is_empty()) {
            let mut h = self.get_handoff(target_id)?.ok_or_else(|| {
                AppError::InvalidInput(format!("handoff `{target_id}` not found for --supersedes"))
            })?;
            if h.status != "pending" {
                return Err(AppError::InvalidInput(format!(
                    "handoff `{target_id}` is `{}` and cannot be superseded (must be `pending`)",
                    h.status
                )));
            }
            if h.from != sender {
                return Err(AppError::InvalidInput(format!(
                    "only the sender `{}` may supersede handoff `{target_id}` (caller is `{sender}`)",
                    h.from
                )));
            }
            h.status = "superseded".to_string();
            let payload_json =
                serde_json::to_string(&h).map_err(|e| AppError::Internal(anyhow::anyhow!(e)))?;
            self.conn.execute(
                "UPDATE handoffs SET status = 'superseded', payload_json = ?2 WHERE id = ?1",
                params![h.id, payload_json],
            )?;
            self.append_event(
                sender,
                "handoff.superseded",
                Some(&h.id),
                &serde_json::json!({
                    "from": h.from,
                    "to": h.to,
                    "task_id": h.task_id,
                    "replaced_by": new_handoff_id,
                }),
            )?;
            return Ok(());
        }

        let want_recipient = Self::normalize_recipient_key(recipient);
        let mut stmt = self.conn.prepare(
            "SELECT payload_json, status, durable, accepted_by, dismissed_by FROM handoffs WHERE sender = ?1 AND status = 'pending'",
        )?;
        let rows = stmt
            .query_map(params![sender], Self::read_handoff_tuple)?
            .collect::<Result<Vec<_>, _>>()?;

        for row in rows {
            let mut h = Self::decode_handoff_row(row)?;
            if h.task_id.as_deref() != task_id {
                continue;
            }
            if Self::normalize_recipient_key(h.to.as_deref()) != want_recipient {
                continue;
            }
            if h.durable && !incoming_durable {
                continue;
            }
            h.status = "superseded".to_string();
            let payload_json =
                serde_json::to_string(&h).map_err(|e| AppError::Internal(anyhow::anyhow!(e)))?;
            self.conn.execute(
                "UPDATE handoffs SET status = 'superseded', payload_json = ?2 WHERE id = ?1",
                params![h.id, payload_json],
            )?;
            self.append_event(
                sender,
                "handoff.superseded",
                Some(&h.id),
                &serde_json::json!({
                    "from": h.from,
                    "to": h.to,
                    "task_id": h.task_id,
                    "replaced_by": new_handoff_id,
                }),
            )?;
        }
        Ok(())
    }

    pub fn count_superseded_handoffs_for_agent_since(
        &self,
        agent_id: &str,
        since_seq: i64,
    ) -> Result<usize, AppError> {
        let mut stmt = self
            .conn
            .prepare("SELECT payload FROM events WHERE seq > ?1 AND type = 'handoff.superseded'")?;
        let payloads: Vec<String> = stmt
            .query_map(params![since_seq], |row| row.get(0))?
            .collect::<Result<Vec<_>, _>>()?;
        let count = payloads
            .iter()
            .filter_map(|p| serde_json::from_str::<serde_json::Value>(p).ok())
            .filter(|v| {
                let from = v.get("from").and_then(|x| x.as_str()).unwrap_or("");
                if from == agent_id {
                    return false;
                }
                let to = v.get("to").and_then(|x| x.as_str());
                to.is_none_or(|t| t.trim().trim_start_matches('@') == agent_id)
            })
            .count();
        Ok(count)
    }

    pub fn get_handoff(&self, id: &str) -> Result<Option<Handoff>, AppError> {
        let row = self
            .conn
            .query_row(
                "SELECT payload_json, status, durable, accepted_by, dismissed_by FROM handoffs WHERE id = ?1",
                params![id],
                Self::read_handoff_tuple,
            )
            .optional()?;
        row.map(Self::decode_handoff_row).transpose()
    }

    pub fn list_handoffs(&self, pending_only: bool) -> Result<Vec<Handoff>, AppError> {
        self.sweep_handoffs(now_utc())?;
        let sql = if pending_only {
            "SELECT payload_json, status, durable, accepted_by, dismissed_by FROM handoffs WHERE status = 'pending' ORDER BY created_at DESC"
        } else {
            "SELECT payload_json, status, durable, accepted_by, dismissed_by FROM handoffs ORDER BY created_at DESC"
        };
        let mut stmt = self.conn.prepare(sql)?;
        let rows = stmt
            .query_map([], Self::read_handoff_tuple)?
            .collect::<Result<Vec<_>, _>>()?;

        let mut out = Vec::with_capacity(rows.len());
        for row in rows {
            out.push(Self::decode_handoff_row(row)?);
        }
        Ok(out)
    }

    pub fn get_cursor_opt(&self, agent_id: &str) -> Result<Option<i64>, AppError> {
        let val: Option<i64> = self
            .conn
            .query_row(
                "SELECT last_seq FROM cursors WHERE agent_id = ?1",
                params![agent_id],
                |row| row.get(0),
            )
            .optional()?;
        Ok(val)
    }

    pub fn get_cursor(&self, agent_id: &str) -> Result<i64, AppError> {
        Ok(self.get_cursor_opt(agent_id)?.unwrap_or(0))
    }

    pub fn advance_cursor(&self, agent_id: &str, seq: i64) -> Result<(), AppError> {
        let now_str = fmt_ts(now_utc());
        self.conn.execute(
            r#"
            INSERT INTO cursors (agent_id, last_seq, updated_at)
            VALUES (?1, ?2, ?3)
            ON CONFLICT(agent_id) DO UPDATE SET
              last_seq = MAX(cursors.last_seq, excluded.last_seq),
              updated_at = excluded.updated_at
            "#,
            params![agent_id, seq, now_str],
        )?;
        Ok(())
    }

    pub fn list_read_message_seqs(
        &self,
        agent_id: &str,
        after_seq: i64,
    ) -> Result<BTreeSet<i64>, AppError> {
        let mut stmt = self
            .conn
            .prepare("SELECT seq FROM message_reads WHERE agent_id = ?1 AND seq > ?2")?;
        let rows = stmt
            .query_map(params![agent_id, after_seq], |row| row.get::<_, i64>(0))?
            .collect::<Result<BTreeSet<_>, _>>()?;
        Ok(rows)
    }

    pub fn record_message_reads(&self, agent_id: &str, seqs: &[i64]) -> Result<(), AppError> {
        for &seq in seqs {
            self.conn.execute(
                "INSERT OR IGNORE INTO message_reads (agent_id, seq) VALUES (?1, ?2)",
                params![agent_id, seq],
            )?;
        }
        Ok(())
    }

    pub fn prune_message_reads(&self, agent_id: &str, up_to_seq: i64) -> Result<(), AppError> {
        self.conn.execute(
            "DELETE FROM message_reads WHERE agent_id = ?1 AND seq <= ?2",
            params![agent_id, up_to_seq],
        )?;
        Ok(())
    }

    /// Records individually delivered message seqs as read and advances `cursors.last_seq`
    /// only up to `min(unread relevant seq) - 1` (bounded by `max_candidate_seq`) so omitted
    /// or concurrent unreturned messages are never marked read.
    pub fn ack_delivered_messages(
        &self,
        agent_id: &str,
        delivered_seqs: &[i64],
        max_candidate_seq: i64,
    ) -> Result<i64, AppError> {
        self.record_message_reads(agent_id, delivered_seqs)?;
        let current_cursor = self.get_cursor(agent_id)?;
        let ceiling = max_candidate_seq.max(current_cursor);
        let read_seqs = self.list_read_message_seqs(agent_id, current_cursor)?;
        let min_unread = self
            .list_messages_since(current_cursor)?
            .into_iter()
            .filter(|m| m.seq <= ceiling)
            .filter(|m| is_message_relevant_for(m, agent_id) && !read_seqs.contains(&m.seq))
            .map(|m| m.seq)
            .min();
        let safe_cursor = match min_unread {
            Some(seq) => (seq - 1).max(current_cursor),
            None => ceiling,
        };
        // A position that did not move is still saved the first time: without one the next
        // brief would treat the agent as newly joined and skip messages it has not seen.
        if safe_cursor > current_cursor || self.get_cursor_opt(agent_id)?.is_none() {
            self.advance_cursor(agent_id, safe_cursor)?;
            self.prune_message_reads(agent_id, safe_cursor)?;
        }
        Ok(safe_cursor)
    }

    pub fn latest_seq(&self) -> Result<i64, AppError> {
        let seq: Option<i64> = self
            .conn
            .query_row("SELECT MAX(seq) FROM events", [], |row| row.get(0))?;
        Ok(seq.unwrap_or(0))
    }

    pub fn count_unread_messages_for_agent(&self, agent_id: &str) -> Result<usize, AppError> {
        let cursor = self.get_cursor(agent_id)?;
        let read_seqs = self.list_read_message_seqs(agent_id, cursor)?;
        let messages = self.list_messages_since(cursor)?;
        Ok(messages
            .iter()
            .filter(|m| is_message_relevant_for(m, agent_id) && !read_seqs.contains(&m.seq))
            .count())
    }

    pub fn list_cursors(&self) -> Result<BTreeMap<String, i64>, AppError> {
        let mut stmt = self
            .conn
            .prepare("SELECT agent_id, last_seq FROM cursors ORDER BY agent_id")?;
        let rows = stmt
            .query_map([], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?))
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows.into_iter().collect())
    }

    /// Computes a lightweight notification string when unread `@me` messages, unvoted proposals,
    /// or incoming cross-lane requests have arrived since `agent_id`'s brief cursor.
    pub fn compute_inbox_hint(&self, agent_id: &str) -> Result<Option<String>, AppError> {
        Ok(self
            .compute_inbox_hint_with_identity(agent_id)?
            .map(|(hint, _)| hint))
    }

    /// The inbox hint plus a fingerprint of the items behind it (message seqs, proposal and
    /// request IDs), so a caller can tell "the same items again" from "new items, same counts".
    pub fn compute_inbox_hint_with_identity(
        &self,
        agent_id: &str,
    ) -> Result<Option<(String, String)>, AppError> {
        let cursor = self.get_cursor(agent_id)?;
        let latest = self.latest_seq()?;
        let direct_msgs = if latest > cursor {
            let read_seqs = self.list_read_message_seqs(agent_id, cursor)?;
            self.list_messages_since(cursor)?
                .into_iter()
                .filter(|m| !read_seqs.contains(&m.seq))
                .filter(|m| {
                    m.from != agent_id
                        && m.to
                            .iter()
                            .any(|t| t == &format!("@{agent_id}") || t == agent_id)
                })
                .map(|m| m.seq.to_string())
                .collect::<Vec<_>>()
        } else {
            Vec::new()
        };

        let unvoted_props = self
            .list_proposals(true)?
            .into_iter()
            .filter(|p| !p.votes.iter().any(|v| v.agent_id == agent_id))
            .map(|p| p.id)
            .collect::<Vec<_>>();

        let my_globs: Vec<String> = self
            .list_claims(false)?
            .into_iter()
            .filter(|c| c.agent_id == agent_id)
            .flat_map(|c| c.globs)
            .collect();
        let incoming_reqs = self
            .list_tasks(false)?
            .into_iter()
            .filter(|t| {
                t.kind == "request"
                    && (t.owner.as_deref() == Some(agent_id)
                        || (t.owner.is_none()
                            && t.updated_by != agent_id
                            && t.scope
                                .iter()
                                .any(|s| my_globs.iter().any(|g| globs_overlap(s, g)))))
            })
            .map(|t| t.id)
            .collect::<Vec<_>>();
        let identity = format!(
            "m:{}|p:{}|r:{}",
            direct_msgs.join(","),
            unvoted_props.join(","),
            incoming_reqs.join(",")
        );
        // Name the requests: a bare count sends the agent looking for something a delta
        // brief will not show again.
        let req_names = {
            let mut shown: Vec<String> = incoming_reqs.iter().take(3).cloned().collect();
            if incoming_reqs.len() > shown.len() {
                shown.push(format!("+{} more", incoming_reqs.len() - shown.len()));
            }
            shown.join(", ")
        };
        let prop_names = {
            let mut shown: Vec<String> = unvoted_props.iter().take(2).cloned().collect();
            if unvoted_props.len() > shown.len() {
                shown.push(format!("+{} more", unvoted_props.len() - shown.len()));
            }
            shown.join(", ")
        };
        let (direct_msgs, unvoted_props, incoming_reqs) =
            (direct_msgs.len(), unvoted_props.len(), incoming_reqs.len());

        let mut parts = Vec::new();
        if direct_msgs > 0 {
            parts.push(format!("{direct_msgs} unread @you message(s)"));
        }
        if unvoted_props > 0 {
            parts.push(format!(
                "{unvoted_props} open proposal(s) awaiting your vote: {prop_names}"
            ));
        }
        let only_requests = incoming_reqs > 0 && parts.is_empty();
        let only_votes = unvoted_props > 0 && direct_msgs == 0;
        if incoming_reqs > 0 {
            parts.push(format!(
                "{incoming_reqs} open request(s) for you: {req_names}"
            ));
        }
        if parts.is_empty() {
            Ok(None)
        } else {
            let next = if only_requests {
                "do them or close them with parley_task(id, status)"
            } else if only_votes {
                "vote with parley_propose(action='vote', proposal_id, stance); parley_brief(mode='full') shows the text"
            } else {
                "call parley_brief(mode='delta')"
            };
            Ok(Some((
                format!("{} (cursor {cursor}/{latest}) — {next}", parts.join(", ")),
                identity,
            )))
        }
    }

    /// Silent-when-empty check for shell/MCP PreToolUse hooks: surfaces unread direct messages,
    /// `intent`/`request`/`blocker` messages, and newly acquired exclusive claims from other peers
    /// without advancing the caller's read cursor.
    pub fn compute_pre_tool_alert(&self, agent_id: &str) -> Result<Option<String>, AppError> {
        self.compute_pre_tool_alert_after(agent_id, 0)
    }

    /// Same as [`Self::compute_pre_tool_alert`], ignoring anything at or below `shown_seq`
    /// (what an earlier hook call already surfaced). The read cursor is still the lower bound.
    pub fn compute_pre_tool_alert_after(
        &self,
        agent_id: &str,
        shown_seq: i64,
    ) -> Result<Option<String>, AppError> {
        let read_cursor = self.get_cursor(agent_id)?;
        let cursor = read_cursor.max(shown_seq);
        let latest = self.latest_seq()?;
        if latest <= cursor {
            return Ok(None);
        }
        let read_seqs = self.list_read_message_seqs(agent_id, cursor)?;
        let msgs: Vec<Message> = self
            .list_messages_since(cursor)?
            .into_iter()
            .filter(|m| !read_seqs.contains(&m.seq) && m.from != agent_id)
            .filter(|m| {
                let directed =
                    m.to.iter()
                        .any(|t| t == &format!("@{agent_id}") || t == agent_id);
                directed || matches!(m.kind.as_str(), "intent" | "request" | "blocker")
            })
            .collect();
        let msgs = fold_superseded(msgs);

        let mut stmt = self.conn.prepare(
            "SELECT DISTINCT entity_id FROM events WHERE seq > ?1 AND type = 'claim.acquired' AND actor != ?2 AND entity_id IS NOT NULL",
        )?;
        let new_claim_ids: std::collections::HashSet<String> = stmt
            .query_map(params![cursor, agent_id], |row| row.get::<_, String>(0))?
            .collect::<Result<Vec<_>, _>>()?
            .into_iter()
            .collect();
        let new_claims: Vec<Claim> = if new_claim_ids.is_empty() {
            Vec::new()
        } else {
            self.list_claims(false)?
                .into_iter()
                .filter(|c| {
                    c.agent_id != agent_id && c.mode == "exclusive" && new_claim_ids.contains(&c.id)
                })
                .collect()
        };

        if msgs.is_empty() && new_claims.is_empty() {
            return Ok(None);
        }

        let mut parts = Vec::new();
        if !msgs.is_empty() {
            let formatted: Vec<String> = msgs
                .iter()
                .take(4)
                .map(|m| {
                    let trimmed = m.body.trim();
                    let snip: String = trimmed.chars().take(80).collect();
                    let dots = if trimmed.chars().count() > 80 {
                        "..."
                    } else {
                        ""
                    };
                    format!(
                        "#{} {} [{}]: {}{}{}",
                        m.seq,
                        m.from,
                        m.kind,
                        snip,
                        dots,
                        correction_tags(m)
                    )
                })
                .collect();
            let extra = if msgs.len() > 4 {
                format!(" (+{} more)", msgs.len() - 4)
            } else {
                String::new()
            };
            parts.push(format!("unread: {}{extra}", formatted.join("; ")));
        }
        if !new_claims.is_empty() {
            let formatted: Vec<String> = new_claims
                .iter()
                .take(4)
                .map(|c| format!("{} claimed `{}`", c.agent_id, c.globs.join(", ")))
                .collect();
            let extra = if new_claims.len() > 4 {
                format!(" (+{} more)", new_claims.len() - 4)
            } else {
                String::new()
            };
            parts.push(format!("new claims: {}{extra}", formatted.join("; ")));
        }
        Ok(Some(parts.join(" | ")))
    }

    /// What a Stop hook should hand back to an agent that is about to go idle: unread messages
    /// addressed to it, unread blockers, and request tasks that landed on it, all newer than
    /// both its read cursor and `shown_seq`. Returns `None` when nothing qualifies.
    pub fn compute_stop_alert(
        &self,
        agent_id: &str,
        shown_seq: i64,
    ) -> Result<Option<String>, AppError> {
        const MAX_ITEMS: usize = 5;
        const MAX_BODY_CHARS: usize = 300;

        let floor = self.get_cursor(agent_id)?.max(shown_seq);
        if self.latest_seq()? <= floor {
            return Ok(None);
        }
        let read_seqs = self.list_read_message_seqs(agent_id, floor)?;
        let msgs: Vec<Message> = self
            .list_messages_since(floor)?
            .into_iter()
            .filter(|m| !read_seqs.contains(&m.seq) && m.from != agent_id)
            .filter(|m| {
                let directed =
                    m.to.iter()
                        .any(|t| t == &format!("@{agent_id}") || t == agent_id);
                directed || m.kind == "blocker"
            })
            .collect();
        let msgs = fold_superseded(msgs);

        let mut stmt = self.conn.prepare(
            "SELECT DISTINCT entity_id FROM events WHERE seq > ?1 AND type = 'task.upserted' AND actor != ?2 AND entity_id IS NOT NULL",
        )?;
        let touched: std::collections::HashSet<String> = stmt
            .query_map(params![floor, agent_id], |row| row.get::<_, String>(0))?
            .collect::<Result<Vec<_>, _>>()?
            .into_iter()
            .collect();
        let requests: Vec<Task> = if touched.is_empty() {
            Vec::new()
        } else {
            let my_globs: Vec<String> = self
                .list_claims(false)?
                .into_iter()
                .filter(|c| c.agent_id == agent_id)
                .flat_map(|c| c.globs)
                .collect();
            self.list_tasks(false)?
                .into_iter()
                .filter(|t| t.kind == "request" && touched.contains(&t.id))
                .filter(|t| {
                    t.owner.as_deref() == Some(agent_id)
                        || (t.owner.is_none()
                            && t.updated_by != agent_id
                            && t.scope
                                .iter()
                                .any(|s| my_globs.iter().any(|g| globs_overlap(s, g))))
                })
                .collect()
        };

        if msgs.is_empty() && requests.is_empty() {
            return Ok(None);
        }

        let mut lines = Vec::new();
        for m in msgs.iter().take(MAX_ITEMS) {
            let body = m.body.trim();
            let snip: String = body.chars().take(MAX_BODY_CHARS).collect();
            let dots = if body.chars().count() > MAX_BODY_CHARS {
                "..."
            } else {
                ""
            };
            let thread = m
                .thread_id
                .as_deref()
                .map(|t| format!(" thread={t}"))
                .unwrap_or_default();
            lines.push(format!(
                "- message #{} from {} [{}{thread}]: {snip}{dots}{}",
                m.seq,
                m.from,
                m.kind,
                correction_tags(m)
            ));
        }
        if msgs.len() > MAX_ITEMS {
            lines.push(format!("- (+{} more message(s))", msgs.len() - MAX_ITEMS));
        }
        for t in requests.iter().take(MAX_ITEMS) {
            lines.push(format!(
                "- request {} from {} [{}]: {}",
                t.id, t.updated_by, t.status, t.title
            ));
        }
        if requests.len() > MAX_ITEMS {
            lines.push(format!(
                "- (+{} more request(s))",
                requests.len() - MAX_ITEMS
            ));
        }
        Ok(Some(lines.join("\n")))
    }

    /// `(shown_seq, fingerprint, updated_at)` last recorded for a hook surface, if any.
    pub fn hook_mark(
        &self,
        agent_id: &str,
        surface: &str,
    ) -> Result<Option<(i64, Option<String>, String)>, AppError> {
        self.conn
            .query_row(
                "SELECT shown_seq, fingerprint, updated_at FROM hook_marks WHERE agent_id = ?1 AND surface = ?2",
                params![agent_id, surface],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .optional()
            .map_err(AppError::from)
    }

    /// Records what a hook surface has shown an agent. Never touches the read cursor.
    pub fn set_hook_mark(
        &self,
        agent_id: &str,
        surface: &str,
        shown_seq: i64,
        fingerprint: Option<&str>,
    ) -> Result<(), AppError> {
        self.conn.execute(
            r#"
            INSERT INTO hook_marks (agent_id, surface, shown_seq, fingerprint, updated_at)
            VALUES (?1, ?2, ?3, ?4, ?5)
            ON CONFLICT(agent_id, surface) DO UPDATE SET
              shown_seq = MAX(hook_marks.shown_seq, excluded.shown_seq),
              fingerprint = excluded.fingerprint,
              updated_at = excluded.updated_at
            "#,
            params![agent_id, surface, shown_seq, fingerprint, fmt_ts(now_utc())],
        )?;
        Ok(())
    }

    /// Records `fingerprint` for a hook surface, and says whether it is new: not the last one
    /// recorded there, or recorded more than `repeat_after_secs` ago. One step, so two hooks
    /// that run at the same moment don't both get `true`.
    pub fn mark_first_sighting(
        &self,
        agent_id: &str,
        surface: &str,
        fingerprint: &str,
        repeat_after_secs: Option<i64>,
    ) -> Result<bool, AppError> {
        let is_new = || -> Result<bool, AppError> {
            let seen = self
                .hook_mark(agent_id, surface)?
                .is_some_and(|(_, prev, at)| {
                    prev.as_deref() == Some(fingerprint)
                        && repeat_after_secs.is_none_or(|secs| {
                            parse_ts(&at).is_ok_and(|t| (now_utc() - t).num_seconds() < secs)
                        })
                });
            Ok(!seen)
        };
        // Usually it has been seen, and then nothing has to wait for the lock.
        if !is_new()? {
            return Ok(false);
        }
        self.in_write_tx(|| {
            let new = is_new()?;
            if new {
                self.set_hook_mark(agent_id, surface, 0, Some(fingerprint))?;
            }
            Ok(new)
        })
    }

    /// Moves the mark of a hook surface from `from_seq` to `to_seq`. `false` when another hook
    /// that ran at the same moment has moved it already.
    pub fn advance_hook_mark(
        &self,
        agent_id: &str,
        surface: &str,
        from_seq: i64,
        to_seq: i64,
    ) -> Result<bool, AppError> {
        self.in_write_tx(|| {
            let current = self
                .hook_mark(agent_id, surface)?
                .map_or(0, |(seq, ..)| seq);
            if current != from_seq {
                return Ok(false);
            }
            self.set_hook_mark(agent_id, surface, to_seq, None)?;
            Ok(true)
        })
    }

    pub fn ack_messages(&self, agent_id: &str, seqs: &[i64]) -> Result<Vec<i64>, AppError> {
        if seqs.is_empty() {
            return Err(AppError::InvalidInput(
                "at least one message seq is required".into(),
            ));
        }
        let mut deduped = Vec::new();
        for &seq in seqs {
            if !deduped.contains(&seq) {
                deduped.push(seq);
            }
        }
        for &seq in &deduped {
            let exists: Option<i64> = self
                .conn
                .query_row(
                    "SELECT seq FROM messages WHERE seq = ?1 LIMIT 1",
                    params![seq],
                    |row| row.get(0),
                )
                .optional()?;
            if exists.is_none() {
                return Err(AppError::InvalidInput(format!(
                    "message seq `{seq}` does not exist"
                )));
            }
        }
        let now_str = fmt_ts(now_utc());
        for &seq in &deduped {
            self.conn.execute(
                "INSERT OR REPLACE INTO message_acks (seq, agent_id, acked_at) VALUES (?1, ?2, ?3)",
                params![seq, agent_id, now_str],
            )?;
            self.conn.execute(
                "INSERT OR IGNORE INTO message_reads (agent_id, seq) VALUES (?1, ?2)",
                params![agent_id, seq],
            )?;
        }
        self.append_event(
            agent_id,
            "message.acked",
            None,
            &serde_json::json!({ "seqs": deduped }),
        )?;
        Ok(deduped)
    }

    /// Returns unanswered `question` and `request` messages that have not yet been replied to
    /// or structured-acked. When `reader_agent_id` is `Some`, filters to relevant messages for
    /// that agent (from peers, addressed to `@reader` or `#all`, and not acked by `reader`).
    pub fn list_open_questions(
        &self,
        reader_agent_id: Option<&str>,
    ) -> Result<Vec<Message>, AppError> {
        let mut stmt = self.conn.prepare(
            "SELECT seq, id, sender, to_json, kind, body, refs_json, thread_id, reply_to, created_at, corrects_json, retracts_json, corrected_by, retracted_by \
             FROM messages WHERE kind IN ('question', 'request') AND corrected_by IS NULL AND retracted_by IS NULL ORDER BY seq ASC",
        )?;
        let candidates = stmt
            .query_map([], row_to_message)?
            .collect::<Result<Vec<_>, _>>()?;
        if candidates.is_empty() {
            return Ok(Vec::new());
        }

        let mut reply_stmt = self
            .conn
            .prepare("SELECT reply_to FROM messages WHERE reply_to IS NOT NULL")?;
        let reply_targets: std::collections::HashSet<String> = reply_stmt
            .query_map([], |row| row.get::<_, String>(0))?
            .collect::<Result<Vec<_>, _>>()?
            .into_iter()
            .flat_map(|r| {
                let t = r.trim().to_string();
                let stripped = t.trim_start_matches('#').to_string();
                [t, stripped]
            })
            .collect();

        let mut ack_stmt = self
            .conn
            .prepare("SELECT seq, agent_id FROM message_acks")?;
        let mut acks_by_seq: std::collections::HashMap<i64, Vec<String>> =
            std::collections::HashMap::new();
        let ack_rows = ack_stmt
            .query_map([], |row| {
                Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?))
            })?
            .collect::<Result<Vec<_>, _>>()?;
        for (seq, who) in ack_rows {
            acks_by_seq.entry(seq).or_default().push(who);
        }

        let out = candidates
            .into_iter()
            .filter(|m| {
                if reply_targets.contains(&m.id) || reply_targets.contains(&m.seq.to_string()) {
                    return false;
                }
                match reader_agent_id {
                    Some(reader) => {
                        if m.from == reader {
                            return false;
                        }
                        let relevant = m.to.iter().any(|t| {
                            let tr = t.trim();
                            tr == "#all" || tr.trim_start_matches('@') == reader
                        });
                        if !relevant {
                            return false;
                        }
                        !acks_by_seq
                            .get(&m.seq)
                            .is_some_and(|ackers| ackers.iter().any(|who| who == reader))
                    }
                    None => !acks_by_seq
                        .get(&m.seq)
                        .is_some_and(|ackers| ackers.iter().any(|who| who != &m.from)),
                }
            })
            .collect();
        Ok(out)
    }

    pub fn list_recent_events(&self, limit: usize) -> Result<Vec<Event>, AppError> {
        let cap = i64::try_from(limit.max(1)).unwrap_or(i64::MAX);
        let mut stmt = self.conn.prepare(
            "SELECT seq, id, ts, actor, type, entity_id, payload FROM events ORDER BY seq DESC LIMIT ?1",
        )?;
        let rows = stmt
            .query_map(params![cap], |row| {
                let payload_str: String = row.get(6)?;
                let payload: serde_json::Value =
                    serde_json::from_str(&payload_str).unwrap_or(serde_json::Value::Null);
                Ok(Event {
                    seq: row.get(0)?,
                    id: row.get(1)?,
                    ts: row.get(2)?,
                    actor: row.get(3)?,
                    event_type: row.get(4)?,
                    entity_id: row.get(5)?,
                    payload,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    pub fn read_events_since_read_only(
        store_dir: &Path,
        since_seq: i64,
        limit: usize,
        event_type: Option<&str>,
    ) -> Result<Vec<Event>, AppError> {
        let db_path = store_dir.join("state.db");
        if !db_path.is_file() {
            return Ok(Vec::new());
        }
        let flags =
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX;
        let conn = Connection::open_with_flags(&db_path, flags)?;
        conn.busy_timeout(std::time::Duration::from_millis(5000))?;
        let cap = if limit == 0 {
            i64::MAX
        } else {
            i64::try_from(limit).unwrap_or(i64::MAX)
        };
        let row_mapper = |row: &rusqlite::Row<'_>| -> rusqlite::Result<Event> {
            let payload_str: String = row.get(6)?;
            let payload: serde_json::Value =
                serde_json::from_str(&payload_str).unwrap_or(serde_json::Value::Null);
            Ok(Event {
                seq: row.get(0)?,
                id: row.get(1)?,
                ts: row.get(2)?,
                actor: row.get(3)?,
                event_type: row.get(4)?,
                entity_id: row.get(5)?,
                payload,
            })
        };
        let type_filter = event_type.map(str::trim).filter(|s| !s.is_empty());
        let rows = match type_filter {
            None => {
                let mut stmt = conn.prepare(
                    "SELECT seq, id, ts, actor, type, entity_id, payload FROM events WHERE seq > ?1 ORDER BY seq ASC LIMIT ?2",
                )?;
                let collected = stmt
                    .query_map(params![since_seq, cap], row_mapper)?
                    .collect::<Result<Vec<_>, _>>()?;
                collected
            }
            Some(pat) if pat.ends_with('*') => {
                let prefix = pat.trim_end_matches('*');
                let escaped = prefix
                    .replace('!', "!!")
                    .replace('%', "!%")
                    .replace('_', "!_");
                let like = format!("{escaped}%");
                let mut stmt = conn.prepare(
                    "SELECT seq, id, ts, actor, type, entity_id, payload FROM events WHERE seq > ?1 AND type LIKE ?2 ESCAPE '!' ORDER BY seq ASC LIMIT ?3",
                )?;
                let collected = stmt
                    .query_map(params![since_seq, like, cap], row_mapper)?
                    .collect::<Result<Vec<_>, _>>()?;
                collected
            }
            Some(exact) => {
                let mut stmt = conn.prepare(
                    "SELECT seq, id, ts, actor, type, entity_id, payload FROM events WHERE seq > ?1 AND type = ?2 ORDER BY seq ASC LIMIT ?3",
                )?;
                let collected = stmt
                    .query_map(params![since_seq, exact, cap], row_mapper)?
                    .collect::<Result<Vec<_>, _>>()?;
                collected
            }
        };
        Ok(rows)
    }

    pub fn mark_durable(&self, table: &str, id: &str) -> Result<(), AppError> {
        let sql = match table {
            "facts" => "UPDATE facts SET durable = 1 WHERE id = ?1",
            "tasks" => "UPDATE tasks SET durable = 1 WHERE id = ?1",
            "handoffs" => "UPDATE handoffs SET durable = 1 WHERE id = ?1",
            "proposals" => "UPDATE proposals SET durable = 1 WHERE id = ?1",
            _ => {
                return Err(AppError::InvalidInput(format!(
                    "unsupported table `{table}`"
                )))
            }
        };
        self.conn.execute(sql, params![id])?;
        if table == "handoffs" {
            if let Some(mut h) = self.get_handoff(id)? {
                h.durable = true;
                let payload_json = serde_json::to_string(&h)
                    .map_err(|e| AppError::Internal(anyhow::anyhow!(e)))?;
                self.conn.execute(
                    "UPDATE handoffs SET payload_json = ?2 WHERE id = ?1",
                    params![id, payload_json],
                )?;
            }
        }
        Ok(())
    }

    pub fn get_durable_ingest_hash(&self, rel_path: &str) -> Result<Option<String>, AppError> {
        self.conn
            .query_row(
                "SELECT sha256 FROM durable_ingest WHERE rel_path = ?1",
                params![rel_path],
                |row| row.get(0),
            )
            .optional()
            .map_err(AppError::from)
    }

    pub fn set_durable_ingest_hash(&self, rel_path: &str, sha256: &str) -> Result<(), AppError> {
        let now_str = fmt_ts(now_utc());
        self.conn.execute(
            r#"
            INSERT INTO durable_ingest (rel_path, sha256, ingested_at)
            VALUES (?1, ?2, ?3)
            ON CONFLICT(rel_path) DO UPDATE SET
              sha256 = excluded.sha256,
              ingested_at = excluded.ingested_at
            "#,
            params![rel_path, sha256, now_str],
        )?;
        Ok(())
    }

    pub fn get_ingested_file_hash(&self, path: &str) -> Result<Option<String>, AppError> {
        self.conn
            .query_row(
                "SELECT sha256 FROM ingested_files WHERE path = ?1",
                params![path],
                |row| row.get(0),
            )
            .optional()
            .map_err(AppError::from)
    }

    pub fn record_ingested_file(
        &self,
        path: &str,
        sha256: &str,
        message_seq: i64,
    ) -> Result<(), AppError> {
        let now_str = fmt_ts(now_utc());
        self.conn.execute(
            r#"
            INSERT INTO ingested_files (path, sha256, message_seq, ingested_at)
            VALUES (?1, ?2, ?3, ?4)
            ON CONFLICT(path) DO UPDATE SET
              sha256 = excluded.sha256,
              message_seq = excluded.message_seq,
              ingested_at = excluded.ingested_at
            "#,
            params![path, sha256, message_seq, now_str],
        )?;
        Ok(())
    }

    pub fn touch_mcp_server(
        &self,
        pid: u32,
        transport: &str,
        last_agent_id: Option<&str>,
    ) -> Result<(), AppError> {
        let now_str = fmt_ts(now_utc());
        let build_id = crate::build_version();
        let pid_i = i64::from(pid);
        let sweep_ver = i64::from(crate::SWEEP_RULES_VERSION);
        let proc_start = crate::util::process_start_token(pid);
        self.conn.execute(
            r#"
            INSERT INTO mcp_servers (pid, transport, build_id, sweep_version, proc_started_at, started_at, last_seen_at, last_agent_id)
            VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?6, ?7)
            ON CONFLICT(pid) DO UPDATE SET
              transport = excluded.transport,
              build_id = excluded.build_id,
              sweep_version = excluded.sweep_version,
              started_at = CASE
                WHEN mcp_servers.proc_started_at IS NOT NULL
                 AND excluded.proc_started_at IS NOT NULL
                 AND mcp_servers.proc_started_at != excluded.proc_started_at
                THEN excluded.started_at
                ELSE mcp_servers.started_at
              END,
              proc_started_at = CASE
                WHEN mcp_servers.proc_started_at IS NOT NULL
                 AND excluded.proc_started_at IS NOT NULL
                 AND mcp_servers.proc_started_at != excluded.proc_started_at
                THEN excluded.proc_started_at
                ELSE COALESCE(mcp_servers.proc_started_at, excluded.proc_started_at)
              END,
              last_seen_at = excluded.last_seen_at,
              last_agent_id = CASE
                WHEN mcp_servers.proc_started_at IS NOT NULL
                 AND excluded.proc_started_at IS NOT NULL
                 AND mcp_servers.proc_started_at != excluded.proc_started_at
                THEN excluded.last_agent_id
                ELSE COALESCE(excluded.last_agent_id, mcp_servers.last_agent_id)
              END
            "#,
            params![
                pid_i,
                transport,
                build_id,
                sweep_ver,
                proc_start,
                now_str,
                last_agent_id
            ],
        )?;
        Ok(())
    }

    pub fn remove_mcp_server(&self, pid: u32) -> Result<(), AppError> {
        self.conn.execute(
            "DELETE FROM mcp_servers WHERE pid = ?1",
            params![i64::from(pid)],
        )?;
        Ok(())
    }

    /// Prunes `mcp_servers` rows whose OS process has exited or whose PID was reused.
    pub fn prune_dead_mcp_servers(&self) -> Result<usize, AppError> {
        let mut stmt = self
            .conn
            .prepare("SELECT pid, proc_started_at FROM mcp_servers")?;
        let rows: Vec<(i64, Option<String>)> = stmt
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
            .collect::<Result<Vec<_>, _>>()?;
        let mut removed = 0usize;
        for (pid_i, proc_start) in rows {
            let alive = u32::try_from(pid_i).is_ok_and(|pid| {
                crate::util::is_process_alive_with_start(pid, proc_start.as_deref())
            });
            if !alive {
                removed += self
                    .conn
                    .execute("DELETE FROM mcp_servers WHERE pid = ?1", params![pid_i])?;
            }
        }
        Ok(removed)
    }

    pub fn list_mcp_servers(
        &self,
        since_iso: Option<&str>,
    ) -> Result<Vec<crate::model::McpServerRecord>, AppError> {
        let _ = self.prune_dead_mcp_servers();
        let current_build = crate::build_version();
        let store_sweep = self
            .stored_sweep_rules_version()
            .unwrap_or(crate::SWEEP_RULES_VERSION);
        let map_row = |row: &rusqlite::Row<'_>| -> rusqlite::Result<crate::model::McpServerRecord> {
            let pid_i: i64 = row.get(0)?;
            let build_id: String = row.get(2)?;
            let sweep_version = row
                .get::<_, Option<i64>>(3)?
                .and_then(|v| u32::try_from(v).ok());
            let up_to_date = build_id == current_build && sweep_version.unwrap_or(0) >= store_sweep;
            Ok(crate::model::McpServerRecord {
                pid: u32::try_from(pid_i).unwrap_or(0),
                transport: row.get(1)?,
                build_id,
                sweep_version,
                started_at: row.get(4)?,
                last_seen_at: row.get(5)?,
                last_agent_id: row.get(6)?,
                up_to_date,
            })
        };
        if let Some(since) = since_iso {
            let mut stmt = self.conn.prepare(
                "SELECT pid, transport, build_id, sweep_version, started_at, last_seen_at, last_agent_id \
                 FROM mcp_servers WHERE last_seen_at >= ?1 ORDER BY last_seen_at DESC",
            )?;
            let rows = stmt
                .query_map(params![since], map_row)?
                .collect::<Result<Vec<_>, _>>()?;
            Ok(rows)
        } else {
            let mut stmt = self.conn.prepare(
                "SELECT pid, transport, build_id, sweep_version, started_at, last_seen_at, last_agent_id \
                 FROM mcp_servers ORDER BY last_seen_at DESC",
            )?;
            let rows = stmt
                .query_map([], map_row)?
                .collect::<Result<Vec<_>, _>>()?;
            Ok(rows)
        }
    }

    #[cfg(test)]
    pub fn clear_session_build_id_for_test(&self, agent_id: &str) {
        let _ = self.conn.execute(
            "UPDATE sessions SET build_id = NULL, status = 'expired' WHERE agent_id = ?1",
            params![agent_id],
        );
    }

    #[cfg(test)]
    pub fn set_session_status_for_test(&self, agent_id: &str, status: &str) {
        let _ = self.conn.execute(
            "UPDATE sessions SET status = ?2 WHERE agent_id = ?1",
            params![agent_id, status],
        );
    }

    pub fn get_cached_git_status(&self, worktree: &str, ttl_seconds: i64) -> Option<Vec<String>> {
        if ttl_seconds <= 0 {
            return None;
        }
        let key = format!("git_status:{worktree}");
        let raw: String = self
            .conn
            .query_row(
                "SELECT value FROM meta WHERE key = ?1",
                params![key],
                |row| row.get::<_, String>(0),
            )
            .optional()
            .ok()??;
        let cached: CachedGitStatus = serde_json::from_str(&raw).ok()?;
        let ts = parse_ts(&cached.ts).ok()?;
        if now_utc() - ts <= Duration::seconds(ttl_seconds) {
            Some(cached.paths)
        } else {
            None
        }
    }

    pub fn set_cached_git_status(&self, worktree: &str, paths: &[String]) {
        let key = format!("git_status:{worktree}");
        let cached = CachedGitStatus {
            ts: fmt_ts(now_utc()),
            paths: paths.to_vec(),
        };
        if let Ok(json) = serde_json::to_string(&cached) {
            let _ = self.conn.execute(
                "INSERT INTO meta (key, value) VALUES (?1, ?2) ON CONFLICT(key) DO UPDATE SET value = excluded.value",
                params![key, json],
            );
        }
    }
}
