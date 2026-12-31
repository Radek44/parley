use super::*;

impl Store {
    /// Renews active/stale claims for `agent_id` using each claim's stored `ttl_seconds`
    /// (falling back to config default), without ever shortening an existing longer lease.
    fn renew_agent_claims(&self, agent_id: &str, now: DateTime<Utc>) -> Result<(), AppError> {
        let mut stmt = self.conn.prepare(
            "SELECT id, lease_expires_at, ttl_seconds FROM claims WHERE agent_id = ?1 AND status IN ('active', 'stale')",
        )?;
        let rows: Vec<(String, String, Option<i64>)> = stmt
            .query_map(params![agent_id], |row| {
                Ok((row.get(0)?, row.get(1)?, row.get(2)?))
            })?
            .collect::<Result<Vec<_>, _>>()?;

        let default_ttl = self.config.leases.claim_ttl_seconds.max(1);
        for (id, cur_exp_str, claim_ttl) in rows {
            let ttl = claim_ttl.unwrap_or(default_ttl).max(1);
            let candidate = now + Duration::seconds(ttl);
            let current = parse_ts(&cur_exp_str).unwrap_or(now);
            let new_exp = current.max(candidate);
            self.conn.execute(
                "UPDATE claims SET lease_expires_at = ?1, status = 'active' WHERE id = ?2 AND status IN ('active', 'stale')",
                params![fmt_ts(new_exp), id],
            )?;
        }
        Ok(())
    }

    pub(super) fn effective_status(
        &self,
        stored_status: &str,
        lease_expires_at: &str,
        now: DateTime<Utc>,
    ) -> String {
        if stored_status != "active" {
            return stored_status.to_string();
        }
        let Ok(exp) = parse_ts(lease_expires_at) else {
            return stored_status.to_string();
        };
        if now <= exp {
            return "active".to_string();
        }
        let grace = Duration::seconds(self.config.leases.stale_grace_seconds);
        if now <= exp + grace {
            "stale".to_string()
        } else {
            "expired".to_string()
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn upsert_session(
        &self,
        agent_id: &str,
        harness: &str,
        model: Option<&str>,
        worktree: &str,
        branch: Option<&str>,
        task_id: Option<&str>,
        summary: Option<&str>,
        parent_agent_id: Option<&str>,
        ttl_seconds: Option<i64>,
        renew_claims: bool,
        observer: Option<bool>,
    ) -> Result<Session, AppError> {
        self.in_write_tx(|| {
        let now = now_utc();
        self.sweep_leases(now)?;

        let ttl = ttl_seconds.unwrap_or(self.config.leases.session_ttl_seconds);
        let now_str = fmt_ts(now);
        let exp_str = fmt_ts(now + Duration::seconds(ttl.max(1)));

        struct ExistingSessionRow {
            harness: String,
            status: String,
            joined_at: String,
            model: Option<String>,
            task_id: Option<String>,
            summary: Option<String>,
            parent_agent_id: Option<String>,
            observer: bool,
            worktree: String,
            branch: Option<String>,
            replaces_agent_id: Option<String>,
        }
        let existing: Option<ExistingSessionRow> = self
            .conn
            .query_row(
                "SELECT harness, status, joined_at, model, task_id, summary, parent_agent_id, observer, worktree, branch, replaces_agent_id FROM sessions WHERE agent_id = ?1",
                params![agent_id],
                |row| {
                    Ok(ExistingSessionRow {
                        harness: row.get(0)?,
                        status: row.get(1)?,
                        joined_at: row.get(2)?,
                        model: row.get(3)?,
                        task_id: row.get(4)?,
                        summary: row.get(5)?,
                        parent_agent_id: row.get(6)?,
                        observer: row.get::<_, i64>(7)? != 0,
                        worktree: row.get(8)?,
                        branch: row.get(9)?,
                        replaces_agent_id: row.get(10)?,
                    })
                },
            )
            .optional()?;

        // A live session whose worktree stayed the same but whose branch moved means
        // someone (possibly a peer sharing the checkout) switched the branch under it.
        let branch_change: Option<BranchChange> = existing.as_ref().and_then(|prev| {
            let live = prev.status == "active" || prev.status == "stale";
            (live && prev.worktree == worktree && prev.branch.as_deref() != branch)
                .then(|| (prev.branch.clone(), branch.map(str::to_string)))
        });

        let (
            final_harness,
            joined_at,
            is_new_join,
            final_model,
            final_task,
            final_summary,
            final_parent,
            final_observer,
            final_replaces,
        ) = match existing {
            Some(prev) => {
                let rejoined =
                    prev.status == "left" || prev.status == "expired" || prev.status == "stopped";
                let kept_harness = if harness == "other" && prev.harness != "other" {
                    prev.harness
                } else {
                    harness.to_string()
                };
                // Preserve `task_id` and `parent_agent_id` across leaves/expirations so subagents
                // keep their hierarchy and proposal quorum role; clear exit summary on explicit leave/stop.
                let next_summary = if prev.status == "left" || prev.status == "stopped" {
                    summary.map(str::to_string)
                } else {
                    summary.map(str::to_string).or(prev.summary)
                };
                let next_observer = match observer {
                    Some(v) => v,
                    None if rejoined => false,
                    None => prev.observer,
                };
                (
                    kept_harness,
                    if rejoined {
                        now_str.clone()
                    } else {
                        prev.joined_at
                    },
                    rejoined,
                    model.map(str::to_string).or(prev.model),
                    task_id.map(str::to_string).or(prev.task_id),
                    next_summary,
                    parent_agent_id.map(str::to_string).or(prev.parent_agent_id),
                    next_observer,
                    prev.replaces_agent_id,
                )
            }
            None => (
                harness.to_string(),
                now_str.clone(),
                true,
                model.map(str::to_string),
                task_id.map(str::to_string),
                summary.map(str::to_string),
                parent_agent_id.map(str::to_string),
                observer.unwrap_or(false),
                None,
            ),
        };

        let build_id = crate::build_version();
        let observer_int: i64 = i64::from(final_observer);
        self.conn.execute(
            r#"
            INSERT INTO sessions (agent_id, harness, model, worktree, branch, task_id, parent_agent_id, build_id, observer, status, is_returning, stop_reason, stopped_at, blocked_reason, blocked_since, summary, joined_at, last_seen_at, lease_expires_at)
            VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?12, ?13, 'active', 1, NULL, NULL, NULL, NULL, ?8, ?9, ?10, ?11)
            ON CONFLICT(agent_id) DO UPDATE SET
              harness = excluded.harness,
              model = excluded.model,
              worktree = excluded.worktree,
              branch = excluded.branch,
              task_id = excluded.task_id,
              parent_agent_id = excluded.parent_agent_id,
              build_id = excluded.build_id,
              observer = excluded.observer,
              status = 'active',
              is_returning = 1,
              stop_reason = NULL,
              stopped_at = NULL,
              blocked_reason = NULL,
              blocked_since = NULL,
              summary = excluded.summary,
              joined_at = excluded.joined_at,
              last_seen_at = excluded.last_seen_at,
              lease_expires_at = excluded.lease_expires_at
            "#,
            params![
                agent_id,
                final_harness,
                final_model,
                worktree,
                branch,
                final_task,
                final_parent,
                final_summary,
                joined_at,
                now_str,
                exp_str,
                build_id,
                observer_int
            ],
        )?;

        if renew_claims {
            self.renew_agent_claims(agent_id, now)?;
        }

        if let Some((from, to)) = &branch_change {
            self.append_event(
                agent_id,
                "session.branch_changed",
                Some(agent_id),
                &serde_json::json!({ "worktree": worktree, "from": from, "to": to }),
            )?;
        }

        let ev_type = if is_new_join {
            "session.joined"
        } else {
            "session.renewed"
        };
        self.append_event(
            agent_id,
            ev_type,
            Some(agent_id),
            &serde_json::json!({
                "harness": final_harness,
                "branch": branch,
                "task_id": final_task,
                "parent_agent_id": final_parent,
                "observer": final_observer
            }),
        )?;

        Ok(Session {
            agent_id: agent_id.to_string(),
            harness: final_harness,
            model: final_model,
            worktree: worktree.to_string(),
            branch: branch.map(str::to_string),
            task_id: final_task,
            parent_agent_id: final_parent,
            build_id: Some(build_id),
            observer: final_observer,
            status: "active".to_string(),
            returning: true,
            stop_reason: None,
            stopped_at: None,
            replaces_agent_id: final_replaces,
            blocked_reason: None,
            blocked_since: None,
            summary: final_summary,
            joined_at,
            last_seen_at: now_str,
            lease_expires_at: exp_str,
        })
        })
    }

    pub fn leave_session(&self, agent_id: &str, summary: Option<&str>) -> Result<usize, AppError> {
        self.leave_session_detailed(agent_id, summary, false, false, None)
    }

    pub fn leave_session_with_options(
        &self,
        agent_id: &str,
        summary: Option<&str>,
        keep_claims: bool,
    ) -> Result<usize, AppError> {
        self.leave_session_detailed(agent_id, summary, keep_claims, false, None)
    }

    pub fn leave_session_detailed(
        &self,
        agent_id: &str,
        summary: Option<&str>,
        keep_claims: bool,
        final_stop: bool,
        reason: Option<&str>,
    ) -> Result<usize, AppError> {
        let now_str = fmt_ts(now_utc());
        let stop_reason = if final_stop {
            reason
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .or_else(|| summary.map(str::trim).filter(|s| !s.is_empty()))
                .map(str::to_string)
        } else {
            None
        };
        let next_status = if final_stop { "stopped" } else { "left" };
        let returning_int: i64 = i64::from(!final_stop);
        let stopped_at = final_stop.then(|| now_str.clone());
        self.in_write_tx(|| {
            let released = if keep_claims {
                0
            } else {
                let mut stmt = self.conn.prepare(
                    "SELECT id, globs_json FROM claims WHERE agent_id = ?1 AND status IN ('active', 'stale') AND held_by IS NULL",
                )?;
                let targets: Vec<(String, String)> = stmt
                    .query_map(params![agent_id], |row| Ok((row.get(0)?, row.get(1)?)))?
                    .collect::<Result<Vec<_>, _>>()?;
                let mut count = 0usize;
                for (id, globs_json) in targets {
                    let n = self.conn.execute(
                        "UPDATE claims SET status = 'released', ended_at = ?2, ended_by = ?3 WHERE id = ?1 AND status IN ('active', 'stale')",
                        params![id, now_str, agent_id],
                    )?;
                    if n > 0 {
                        count += n;
                        let globs: Vec<String> =
                            serde_json::from_str(&globs_json).unwrap_or_default();
                        self.append_event(
                            agent_id,
                            "claim.released",
                            Some(&id),
                            &serde_json::json!({ "globs": globs, "reason": "leave" }),
                        )?;
                    }
                }
                count
            };
            self.conn.execute(
                "UPDATE resource_queues SET status = 'cancelled' WHERE agent_id = ?1 AND status = 'waiting'",
                params![agent_id],
            )?;
            self.conn.execute(
                "UPDATE sessions
                 SET status = ?4, is_returning = ?5, stop_reason = ?6, stopped_at = ?7,
                     blocked_reason = NULL, blocked_since = NULL, last_seen_at = ?2,
                     summary = COALESCE(?3, summary)
                 WHERE agent_id = ?1",
                params![
                    agent_id,
                    now_str,
                    summary,
                    next_status,
                    returning_int,
                    stop_reason,
                    stopped_at,
                ],
            )?;
            self.append_event(
                agent_id,
                "session.left",
                Some(agent_id),
                &serde_json::json!({
                    "released_claims": released,
                    "keep_claims": keep_claims,
                    "summary": summary,
                    "final": final_stop,
                    "returning": !final_stop,
                    "stop_reason": stop_reason,
                }),
            )?;
            self.settle_resource_queues(now_utc())?;
            Ok(released)
        })
    }

    pub fn get_session(&self, agent_id: &str) -> Result<Option<Session>, AppError> {
        let now = now_utc();
        let mut s: Option<Session> = self
            .conn
            .query_row(
                "SELECT agent_id, harness, model, worktree, branch, task_id, status, summary, joined_at, last_seen_at, lease_expires_at, parent_agent_id, build_id, observer, blocked_reason, blocked_since, is_returning, stop_reason, stopped_at, replaces_agent_id FROM sessions WHERE agent_id = ?1",
                params![agent_id],
                |row| {
                    Ok(Session {
                        agent_id: row.get(0)?,
                        harness: row.get(1)?,
                        model: row.get(2)?,
                        worktree: row.get(3)?,
                        branch: row.get(4)?,
                        task_id: row.get(5)?,
                        status: row.get(6)?,
                        returning: row.get::<_, i64>(16)? != 0,
                        stop_reason: row.get(17)?,
                        stopped_at: row.get(18)?,
                        replaces_agent_id: row.get(19)?,
                        blocked_reason: row.get(14)?,
                        blocked_since: row.get(15)?,
                        summary: row.get(7)?,
                        joined_at: row.get(8)?,
                        last_seen_at: row.get(9)?,
                        lease_expires_at: row.get(10)?,
                        parent_agent_id: row.get(11)?,
                        build_id: row.get(12)?,
                        observer: row.get::<_, i64>(13)? != 0,
                    })
                },
            )
            .optional()?;
        if let Some(ref mut sess) = s {
            sess.status = self.effective_status(&sess.status, &sess.lease_expires_at, now);
        }
        Ok(s)
    }

    fn set_session_hold_status(
        &self,
        agent_id: &str,
        harness: &str,
        worktree: &str,
        branch: Option<&str>,
        target_status: &str,
        reason: &str,
    ) -> Result<Session, AppError> {
        // The reason often comes from a hook, so nothing is refused here.
        let reason = &crate::security::redact_text(reason, &self.config.security);
        let now = now_utc();
        let now_str = fmt_ts(now);
        if self.get_session(agent_id)?.is_none() {
            self.upsert_session(
                agent_id, harness, None, worktree, branch, None, None, None, None, false, None,
            )?;
        }
        self.conn.execute(
            "UPDATE sessions SET status = ?2, blocked_reason = ?3, blocked_since = COALESCE(blocked_since, ?4), last_seen_at = ?4 WHERE agent_id = ?1",
            params![agent_id, target_status, reason, now_str],
        )?;
        self.renew_agent_claims(agent_id, now)?;
        let event_type = format!("session.{target_status}");
        self.append_event(
            agent_id,
            &event_type,
            Some(agent_id),
            &serde_json::json!({ "reason": reason }),
        )?;
        self.get_session(agent_id)?.ok_or_else(|| {
            AppError::Internal(anyhow::anyhow!(
                "session `{agent_id}` missing after {target_status} update"
            ))
        })
    }

    pub fn set_session_blocked(
        &self,
        agent_id: &str,
        harness: &str,
        worktree: &str,
        branch: Option<&str>,
        reason: &str,
    ) -> Result<Session, AppError> {
        let reason_trimmed = reason.trim();
        let final_reason = if reason_trimmed.is_empty() {
            "waiting on human input"
        } else {
            reason_trimmed
        };
        self.set_session_hold_status(agent_id, harness, worktree, branch, "blocked", final_reason)
    }

    pub fn set_session_away(
        &self,
        agent_id: &str,
        harness: &str,
        worktree: &str,
        branch: Option<&str>,
        reason: Option<&str>,
    ) -> Result<Session, AppError> {
        let final_reason = reason
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("away between turns");
        self.set_session_hold_status(agent_id, harness, worktree, branch, "away", final_reason)
    }

    pub fn clear_session_blocked(&self, agent_id: &str) -> Result<bool, AppError> {
        let now = now_utc();
        let now_str = fmt_ts(now);
        let exp = fmt_ts(now + Duration::seconds(self.config.leases.session_ttl_seconds.max(1)));
        let n = self.conn.execute(
            "UPDATE sessions SET status = 'active', blocked_reason = NULL, blocked_since = NULL, last_seen_at = ?2, lease_expires_at = ?3 WHERE agent_id = ?1 AND status = 'blocked'",
            params![agent_id, now_str, exp],
        )?;
        if n > 0 {
            self.renew_agent_claims(agent_id, now)?;
            self.append_event(
                agent_id,
                "session.unblocked",
                Some(agent_id),
                &serde_json::json!({}),
            )?;
        }
        Ok(n > 0)
    }

    /// Keeps an active session and its claims alive while the agent waits, about once a minute.
    pub fn renew_waiting_session(
        &self,
        agent_id: &str,
        renewed_at: &mut Option<std::time::Instant>,
    ) -> Result<(), AppError> {
        if renewed_at.is_some_and(|t| t.elapsed().as_secs() < 60) {
            return Ok(());
        }
        *renewed_at = Some(std::time::Instant::now());
        let now = now_utc();
        let exp = fmt_ts(now + Duration::seconds(self.config.leases.session_ttl_seconds.max(1)));
        let n = self.conn.execute(
            "UPDATE sessions SET last_seen_at = ?2, lease_expires_at = ?3 \
             WHERE agent_id = ?1 AND status = 'active'",
            params![agent_id, fmt_ts(now), exp],
        )?;
        if n > 0 {
            self.renew_agent_claims(agent_id, now)?;
        }
        Ok(())
    }

    /// Extends the lease of an already-active session without emitting an event.
    /// Returns `false` (and does nothing) when the session is missing, not active, or
    /// its worktree/branch changed — callers then fall back to [`Store::upsert_session`].
    pub fn renew_session_quiet(
        &self,
        agent_id: &str,
        worktree: &str,
        branch: Option<&str>,
    ) -> Result<bool, AppError> {
        let now = now_utc();
        let exp = fmt_ts(now + Duration::seconds(self.config.leases.session_ttl_seconds.max(1)));
        let build_id = crate::build_version();
        let n = self.conn.execute(
            "UPDATE sessions SET status = 'active', blocked_reason = NULL, blocked_since = NULL, last_seen_at = ?1, lease_expires_at = ?2, build_id = ?3 \
             WHERE agent_id = ?4 AND status IN ('active', 'blocked', 'away') AND worktree = ?5 AND branch IS ?6",
            params![fmt_ts(now), exp, build_id, agent_id, worktree, branch],
        )?;
        if n > 0 {
            self.renew_agent_claims(agent_id, now)?;
        }
        Ok(n > 0)
    }

    pub fn list_sessions(&self, include_inactive: bool) -> Result<Vec<Session>, AppError> {
        let now = now_utc();
        self.sweep_leases(now)?;

        let sql = if include_inactive {
            "SELECT agent_id, harness, model, worktree, branch, task_id, status, summary, joined_at, last_seen_at, lease_expires_at, parent_agent_id, build_id, observer, blocked_reason, blocked_since, is_returning, stop_reason, stopped_at, replaces_agent_id FROM sessions ORDER BY last_seen_at DESC"
        } else {
            "SELECT agent_id, harness, model, worktree, branch, task_id, status, summary, joined_at, last_seen_at, lease_expires_at, parent_agent_id, build_id, observer, blocked_reason, blocked_since, is_returning, stop_reason, stopped_at, replaces_agent_id FROM sessions WHERE status IN ('active', 'stale', 'blocked', 'away') ORDER BY last_seen_at DESC"
        };
        let mut stmt = self.conn.prepare(sql)?;
        let rows = stmt
            .query_map([], |row| {
                Ok(Session {
                    agent_id: row.get(0)?,
                    harness: row.get(1)?,
                    model: row.get(2)?,
                    worktree: row.get(3)?,
                    branch: row.get(4)?,
                    task_id: row.get(5)?,
                    status: row.get(6)?,
                    returning: row.get::<_, i64>(16)? != 0,
                    stop_reason: row.get(17)?,
                    stopped_at: row.get(18)?,
                    replaces_agent_id: row.get(19)?,
                    blocked_reason: row.get(14)?,
                    blocked_since: row.get(15)?,
                    summary: row.get(7)?,
                    joined_at: row.get(8)?,
                    last_seen_at: row.get(9)?,
                    lease_expires_at: row.get(10)?,
                    parent_agent_id: row.get(11)?,
                    build_id: row.get(12)?,
                    observer: row.get::<_, i64>(13)? != 0,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;

        let mut out = Vec::new();
        for mut s in rows {
            s.status = self.effective_status(&s.status, &s.lease_expires_at, now);
            if include_inactive
                || s.status == "active"
                || s.status == "stale"
                || s.status == "blocked"
                || s.status == "away"
            {
                out.push(s);
            }
        }
        Ok(out)
    }
}
