use super::*;

impl Store {
    pub fn upsert_task(
        &self,
        req: TaskUpsertRequest,
        repo_root: Option<&Path>,
    ) -> Result<Task, AppError> {
        let id = req
            .id
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(new_ulid);

        let existing = self.get_task(&id)?;
        if let Some(ref prev) = existing {
            if prev.owner_only {
                if let Some(ref prev_owner) = prev.owner {
                    let norm_owner = prev_owner.trim_start_matches('@');
                    let norm_actor = req.updated_by.trim_start_matches('@');
                    if norm_actor != norm_owner && norm_actor != "system" {
                        return Err(AppError::InvalidInput(format!(
                            "task `{id}` is owner-only (owned by `{prev_owner}`); message `@{norm_owner}` or open a proposal instead"
                        )));
                    }
                }
            }
        }

        let kind = req
            .kind
            .or_else(|| existing.as_ref().map(|t| t.kind.clone()))
            .unwrap_or_else(|| "task".to_string())
            .to_ascii_lowercase();
        if kind != "task" && kind != "request" {
            return Err(AppError::InvalidInput(format!(
                "invalid task kind `{kind}`; expected `task` or `request`"
            )));
        }

        let title = match req.title {
            Some(t) => guard_text("title", &t, &self.config.security, req.allow_secret_like)?,
            None => existing.as_ref().map(|t| t.title.clone()).ok_or_else(|| {
                AppError::InvalidInput("task `--title` is required when creating a task".into())
            })?,
        };
        let status = req
            .status
            .or_else(|| existing.as_ref().map(|t| t.status.clone()))
            .unwrap_or_else(|| "open".to_string());
        validate_task_status(&status)?;

        let owner = req
            .owner
            .or_else(|| existing.as_ref().and_then(|t| t.owner.clone()));

        let scope = match req.scope {
            Some(list) => {
                let mut norm = Vec::with_capacity(list.len());
                for s in list {
                    norm.push(normalize_scope_target(&s, repo_root)?);
                }
                norm
            }
            None => existing
                .as_ref()
                .map(|t| t.scope.clone())
                .unwrap_or_default(),
        };

        let repro_cmd = guard_opt_text(
            "repro_cmd",
            req.repro_cmd
                .or_else(|| existing.as_ref().and_then(|t| t.repro_cmd.clone())),
            &self.config.security,
            req.allow_secret_like,
        )?;

        let depends_on = req.depends_on.unwrap_or_else(|| {
            existing
                .as_ref()
                .map(|t| t.depends_on.clone())
                .unwrap_or_default()
        });
        let acceptance = guard_opt_text(
            "acceptance",
            req.acceptance
                .or_else(|| existing.as_ref().and_then(|t| t.acceptance.clone())),
            &self.config.security,
            req.allow_secret_like,
        )?;
        let doc_refs = match req.doc_refs {
            Some(list) => {
                let list = guard_list(
                    "doc_refs",
                    &list,
                    &self.config.security,
                    req.allow_secret_like,
                )?;
                normalize_doc_refs(&list, repo_root)?
            }
            None => existing
                .as_ref()
                .map(|t| t.doc_refs.clone())
                .unwrap_or_default(),
        };

        let durable = req
            .durable
            .unwrap_or_else(|| existing.as_ref().map(|t| t.durable).unwrap_or(false));
        let url = guard_opt_text("url", req.url, &self.config.security, req.allow_secret_like)?
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .or_else(|| existing.as_ref().and_then(|t| t.url.clone()));
        let head = guard_opt_text(
            "head",
            req.head
                .or_else(|| existing.as_ref().and_then(|t| t.head.clone())),
            &self.config.security,
            req.allow_secret_like,
        )?;
        let base = guard_opt_text(
            "base",
            req.base
                .or_else(|| existing.as_ref().and_then(|t| t.base.clone())),
            &self.config.security,
            req.allow_secret_like,
        )?;
        let ci = guard_opt_text(
            "ci",
            req.ci
                .or_else(|| existing.as_ref().and_then(|t| t.ci.clone())),
            &self.config.security,
            req.allow_secret_like,
        )?;
        let review = guard_opt_text(
            "review",
            req.review
                .or_else(|| existing.as_ref().and_then(|t| t.review.clone())),
            &self.config.security,
            req.allow_secret_like,
        )?;
        let reviewers = req.reviewers.unwrap_or_else(|| {
            existing
                .as_ref()
                .map(|t| t.reviewers.clone())
                .unwrap_or_default()
        });
        let writer = guard_opt_text(
            "writer",
            req.writer
                .or_else(|| existing.as_ref().and_then(|t| t.writer.clone())),
            &self.config.security,
            req.allow_secret_like,
        )?;
        let observed_at = match req.observed_at {
            Some(ts) => {
                let parsed = parse_ts(ts.trim())?;
                Some(fmt_ts(parsed))
            }
            None => existing.as_ref().and_then(|t| t.observed_at.clone()),
        };
        let owner_only = req
            .owner_only
            .unwrap_or_else(|| existing.as_ref().map(|t| t.owner_only).unwrap_or(false));

        let updated_at = fmt_ts(now_utc());
        let scope_json =
            serde_json::to_string(&scope).map_err(|e| AppError::Internal(anyhow::anyhow!(e)))?;
        let depends_json = serde_json::to_string(&depends_on)
            .map_err(|e| AppError::Internal(anyhow::anyhow!(e)))?;
        let doc_refs_json =
            serde_json::to_string(&doc_refs).map_err(|e| AppError::Internal(anyhow::anyhow!(e)))?;
        let reviewers_json = serde_json::to_string(&reviewers)
            .map_err(|e| AppError::Internal(anyhow::anyhow!(e)))?;

        self.conn.execute(
            r#"
            INSERT INTO tasks (id, kind, title, status, owner, scope_json, repro_cmd, depends_on_json, acceptance, doc_refs_json, durable, url, head, base, ci, review, reviewers_json, writer, observed_at, owner_only, updated_at, updated_by)
            VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?19, ?20, ?21, ?22)
            ON CONFLICT(id) DO UPDATE SET
              kind = excluded.kind,
              title = excluded.title,
              status = excluded.status,
              owner = excluded.owner,
              scope_json = excluded.scope_json,
              repro_cmd = excluded.repro_cmd,
              depends_on_json = excluded.depends_on_json,
              acceptance = excluded.acceptance,
              doc_refs_json = excluded.doc_refs_json,
              durable = MAX(tasks.durable, excluded.durable),
              url = excluded.url,
              head = excluded.head,
              base = excluded.base,
              ci = excluded.ci,
              review = excluded.review,
              reviewers_json = excluded.reviewers_json,
              writer = excluded.writer,
              observed_at = excluded.observed_at,
              owner_only = excluded.owner_only,
              updated_at = excluded.updated_at,
              updated_by = excluded.updated_by
            "#,
            params![
                id,
                kind,
                title,
                status,
                owner,
                scope_json,
                repro_cmd,
                depends_json,
                acceptance,
                doc_refs_json,
                if durable { 1 } else { 0 },
                url,
                head,
                base,
                ci,
                review,
                reviewers_json,
                writer,
                observed_at,
                if owner_only { 1 } else { 0 },
                updated_at,
                req.updated_by
            ],
        )?;

        self.append_event(
            &req.updated_by,
            "task.upserted",
            Some(&id),
            &serde_json::json!({ "kind": kind, "status": status, "owner": owner }),
        )?;

        let auto_note = req.note.as_deref().map(str::trim).filter(|s| !s.is_empty());
        if let Some(note_body) = auto_note {
            let _ = self.add_task_note(&id, &req.updated_by, note_body, req.allow_secret_like)?;
            if status == "blocked" {
                let _ = self.set_hold(
                    &req.updated_by,
                    &id,
                    note_body,
                    None,
                    req.allow_secret_like,
                    repo_root,
                )?;
            }
        }

        let mut warnings = Vec::new();
        if matches!(status.as_str(), "review" | "done") {
            let mut hold_targets = vec![id.clone()];
            if let Some(ref u) = url {
                hold_targets.push(u.clone());
            }
            hold_targets.extend(scope.iter().cloned());
            let active_holds =
                self.holds_matching_targets(&hold_targets, Some(&req.updated_by), repo_root)?;
            let mut notified_holders = BTreeSet::new();
            for h in &active_holds {
                warnings.push(format!(
                    "task `{id}` moved to `{status}` while held (`{}` on `{}` by @{}: {})",
                    h.id, h.target, h.holder, h.reason
                ));
                if notified_holders.insert(h.holder.clone()) {
                    let _ = self.send_message(MessageSendRequest {
                        from: req.updated_by.clone(),
                        to: vec![format!("@{}", h.holder)],
                        kind: "warning".to_string(),
                        body: format!(
                            "@{} `{}` moved held task `{id}` to `{status}` (your hold `{}` on `{}`: {})",
                            h.holder, req.updated_by, h.id, h.target, h.reason
                        ),
                        refs: vec![id.clone()],
                        thread_id: None,
                        reply_to: None,
                        allow_secret_like: true,
                        allow_unknown_recipient: true,
                        ..Default::default()
                    });
                }
            }
        }

        let active_holds =
            self.active_holds_for_task_parts(&id, url.as_deref(), &scope, repo_root)?;

        Ok(Task {
            id,
            kind,
            title,
            status,
            owner,
            scope,
            repro_cmd,
            depends_on,
            acceptance,
            doc_refs,
            durable,
            durable_path: None,
            url,
            head,
            base,
            ci,
            review,
            reviewers,
            writer,
            observed_at,
            owner_only,
            updated_at,
            updated_by: req.updated_by,
            active_holds,
            warnings,
        })
    }

    pub fn batch_upsert_tasks(
        &self,
        items: Vec<Result<TaskUpsertRequest, AppError>>,
        repo_root: Option<&Path>,
        write_file: impl Fn(&Task) -> Result<(), AppError>,
    ) -> Result<(Vec<Task>, crate::model::BatchWriteReport), AppError> {
        self.conn.execute_batch("BEGIN IMMEDIATE;")?;
        let mut written = Vec::new();
        let mut results = Vec::with_capacity(items.len());
        let mut succeeded = 0usize;
        let mut failed = 0usize;

        for (index, item) in items.into_iter().enumerate() {
            let sp = format!("sp_{index}");
            if let Err(e) = self.conn.execute_batch(&format!("SAVEPOINT {sp};")) {
                let _ = self.conn.execute_batch("ROLLBACK;");
                return Err(e.into());
            }
            // An item whose file is refused fails like one with an invalid value.
            let saved = item.and_then(|req| self.upsert_task(req, repo_root));
            match saved.and_then(|done| write_file(&done).map(|()| done)) {
                Ok(task) => {
                    if let Err(e) = self.conn.execute_batch(&format!("RELEASE SAVEPOINT {sp};")) {
                        let _ = self.conn.execute_batch("ROLLBACK;");
                        return Err(e.into());
                    }
                    results.push(crate::model::BatchItemResult {
                        index,
                        ok: true,
                        id: Some(task.id.clone()),
                        key: None,
                        error: None,
                    });
                    written.push(task);
                    succeeded += 1;
                }
                Err(err) => {
                    let _ = self.conn.execute_batch(&format!(
                        "ROLLBACK TO SAVEPOINT {sp}; RELEASE SAVEPOINT {sp};"
                    ));
                    results.push(crate::model::BatchItemResult {
                        index,
                        ok: false,
                        id: None,
                        key: None,
                        error: Some(err.to_string()),
                    });
                    failed += 1;
                }
            }
        }

        if let Err(e) = self.conn.execute_batch("COMMIT;") {
            let _ = self.conn.execute_batch("ROLLBACK;");
            return Err(e.into());
        }

        Ok((
            written,
            crate::model::BatchWriteReport {
                results,
                succeeded,
                failed,
            },
        ))
    }

    pub fn get_task(&self, id: &str) -> Result<Option<Task>, AppError> {
        self.conn
            .query_row(
                "SELECT id, kind, title, status, owner, scope_json, repro_cmd, depends_on_json, acceptance, doc_refs_json, durable, updated_at, updated_by, url, head, base, ci, review, reviewers_json, writer, observed_at, owner_only FROM tasks WHERE id = ?1",
                params![id],
                row_to_task,
            )
            .optional()
            .map_err(AppError::from)
    }

    pub fn list_tasks(&self, include_done: bool) -> Result<Vec<Task>, AppError> {
        let sql = if include_done {
            "SELECT id, kind, title, status, owner, scope_json, repro_cmd, depends_on_json, acceptance, doc_refs_json, durable, updated_at, updated_by, url, head, base, ci, review, reviewers_json, writer, observed_at, owner_only FROM tasks ORDER BY updated_at DESC"
        } else {
            "SELECT id, kind, title, status, owner, scope_json, repro_cmd, depends_on_json, acceptance, doc_refs_json, durable, updated_at, updated_by, url, head, base, ci, review, reviewers_json, writer, observed_at, owner_only FROM tasks WHERE status NOT IN ('done', 'cancelled') ORDER BY updated_at DESC"
        };
        let mut stmt = self.conn.prepare(sql)?;
        let rows = stmt
            .query_map([], row_to_task)?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    pub fn add_task_note(
        &self,
        task_id: &str,
        author: &str,
        body: &str,
        allow_secret_like: bool,
    ) -> Result<TaskNote, AppError> {
        let trimmed_id = task_id.trim();
        let task = self.get_task(trimmed_id)?.ok_or_else(|| {
            AppError::InvalidInput(format!(
                "unknown task `{trimmed_id}`; list tasks with `parley task list` or `parley board`"
            ))
        })?;
        if task.owner_only {
            if let Some(ref owner) = task.owner {
                if owner != author {
                    return Err(AppError::InvalidInput(format!(
                        "task `{}` is `owner_only` (owned by `{owner}`) and cannot be noted by `{author}`",
                        task.id
                    )));
                }
            }
        }
        let clean_body = guard_text(
            "note",
            body.trim(),
            &self.config.security,
            allow_secret_like,
        )?;
        if clean_body.is_empty() {
            return Err(AppError::InvalidInput("task note cannot be empty".into()));
        }
        let id = new_ulid();
        let created_at = fmt_ts(now_utc());
        let seq = self.append_event(
            author,
            "task.noted",
            Some(&task.id),
            &serde_json::json!({ "note_id": id, "body": clean_body }),
        )?;
        self.conn.execute(
            "INSERT INTO task_notes (id, task_id, author, body, seq, created_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![id, task.id, author, clean_body, seq, created_at],
        )?;
        self.conn.execute(
            "UPDATE tasks SET updated_at = ?2, updated_by = ?3 WHERE id = ?1",
            params![task.id, created_at, author],
        )?;
        Ok(TaskNote {
            id,
            task_id: task.id,
            author: author.to_string(),
            body: clean_body,
            seq,
            created_at,
        })
    }

    pub fn list_task_notes(&self, task_id: &str, limit: usize) -> Result<Vec<TaskNote>, AppError> {
        let mut stmt = self.conn.prepare(
            "SELECT id, task_id, author, body, seq, created_at FROM task_notes WHERE task_id = ?1 ORDER BY seq DESC LIMIT ?2",
        )?;
        let rows = stmt
            .query_map(params![task_id, limit as i64], |row| {
                Ok(TaskNote {
                    id: row.get(0)?,
                    task_id: row.get(1)?,
                    author: row.get(2)?,
                    body: row.get(3)?,
                    seq: row.get(4)?,
                    created_at: row.get(5)?,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    pub fn all_task_notes_map(
        &self,
        limit_per_task: usize,
    ) -> Result<BTreeMap<String, Vec<TaskNote>>, AppError> {
        let mut stmt = self.conn.prepare(
            "SELECT id, task_id, author, body, seq, created_at FROM task_notes ORDER BY seq DESC",
        )?;
        let rows = stmt
            .query_map([], |row| {
                Ok(TaskNote {
                    id: row.get(0)?,
                    task_id: row.get(1)?,
                    author: row.get(2)?,
                    body: row.get(3)?,
                    seq: row.get(4)?,
                    created_at: row.get(5)?,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
        let mut map: BTreeMap<String, Vec<TaskNote>> = BTreeMap::new();
        for note in rows {
            let entry = map.entry(note.task_id.clone()).or_default();
            if entry.len() < limit_per_task {
                entry.push(note);
            }
        }
        Ok(map)
    }

    pub fn latest_task_notes_map(&self) -> Result<BTreeMap<String, TaskNote>, AppError> {
        let mut stmt = self.conn.prepare(
            "SELECT id, task_id, author, body, seq, created_at FROM task_notes ORDER BY seq DESC",
        )?;
        let rows = stmt
            .query_map([], |row| {
                Ok(TaskNote {
                    id: row.get(0)?,
                    task_id: row.get(1)?,
                    author: row.get(2)?,
                    body: row.get(3)?,
                    seq: row.get(4)?,
                    created_at: row.get(5)?,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
        let mut map = BTreeMap::new();
        for note in rows {
            map.entry(note.task_id.clone()).or_insert(note);
        }
        Ok(map)
    }

    pub fn list_task_ids_changed_since(
        &self,
        since_seq: i64,
    ) -> Result<BTreeSet<String>, AppError> {
        let mut stmt = self.conn.prepare(
            "SELECT entity_id FROM events WHERE seq > ?1 AND type IN ('task.upserted', 'task.noted') AND entity_id IS NOT NULL",
        )?;
        let ids = stmt
            .query_map(params![since_seq], |row| row.get::<_, String>(0))?
            .collect::<Result<BTreeSet<_>, _>>()?;
        Ok(ids)
    }

    pub fn build_board(
        &self,
        project_id: &str,
        owner: Option<&str>,
        include_done: bool,
        since_seq: Option<i64>,
    ) -> Result<BoardReport, AppError> {
        self.build_board_with_query(BoardQuery {
            project_id,
            owner,
            include_done,
            since_seq,
            include_unattended_changes: false,
            limit: None,
        })
    }

    pub fn build_board_with_query(&self, q: BoardQuery<'_>) -> Result<BoardReport, AppError> {
        let now = now_utc();
        let tasks = self.list_tasks(q.include_done)?;
        let sessions = self.list_sessions(true)?;
        let session_status: BTreeMap<String, String> = sessions
            .into_iter()
            .map(|s| (s.agent_id, s.status))
            .collect();
        let latest_notes = self.latest_task_notes_map()?;

        let task_change_seqs: Option<BTreeMap<String, i64>> = match q.since_seq {
            Some(since) => {
                let mut stmt = self.conn.prepare(
                    "SELECT entity_id, MAX(seq)
                     FROM events
                     WHERE seq > ?1
                       AND type IN ('task.upserted', 'task.noted')
                       AND entity_id IS NOT NULL
                     GROUP BY entity_id",
                )?;
                let map = stmt
                    .query_map(params![since], |row| {
                        Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?))
                    })?
                    .collect::<Result<BTreeMap<_, _>, _>>()?;
                Some(map)
            }
            None => None,
        };

        let owner_transition_seqs: Option<BTreeMap<String, i64>> =
            match (q.since_seq, q.include_unattended_changes) {
                (Some(since), true) => {
                    let mut stmt = self.conn.prepare(
                        "SELECT entity_id, MAX(seq)
                         FROM events
                         WHERE seq > ?1
                           AND type IN ('session.left', 'session.expired', 'session.joined')
                           AND entity_id IS NOT NULL
                         GROUP BY entity_id",
                    )?;
                    let map = stmt
                        .query_map(params![since], |row| {
                            Ok((
                                row.get::<_, String>(0)?
                                    .trim()
                                    .trim_start_matches('@')
                                    .to_string(),
                                row.get::<_, i64>(1)?,
                            ))
                        })?
                        .collect::<Result<BTreeMap<_, _>, _>>()?;
                    Some(map)
                }
                _ => None,
            };

        let owner_filter = q
            .owner
            .map(|o| o.trim().trim_start_matches('@').to_string())
            .filter(|o| !o.is_empty());

        let column_order: Vec<&str> = if q.include_done {
            vec![
                "in_progress",
                "review",
                "blocked",
                "open",
                "done",
                "cancelled",
            ]
        } else {
            vec!["in_progress", "review", "blocked", "open"]
        };

        let mut matched: Vec<(BoardEntry, i64)> = Vec::new();
        for t in tasks {
            let norm_owner = t
                .owner
                .as_deref()
                .map(|o| o.trim().trim_start_matches('@'))
                .filter(|o| !o.is_empty());
            if let Some(ref of) = owner_filter {
                if norm_owner != Some(of.as_str()) {
                    continue;
                }
            }
            let is_open = t.status != "done" && t.status != "cancelled";
            let change_seq = if let Some(ref tseqs) = task_change_seqs {
                let t_seq = tseqs.get(&t.id).copied();
                let o_seq = if is_open {
                    norm_owner.and_then(|o| {
                        owner_transition_seqs
                            .as_ref()
                            .and_then(|m| m.get(o).copied())
                    })
                } else {
                    None
                };
                match (t_seq, o_seq) {
                    (Some(a), Some(b)) => a.max(b),
                    (Some(a), None) => a,
                    (None, Some(b)) => b,
                    (None, None) => continue,
                }
            } else {
                0
            };

            let owner_status = norm_owner.and_then(|o| session_status.get(o)).cloned();
            let unattended = is_open
                && norm_owner.is_some()
                && !matches!(
                    owner_status.as_deref(),
                    Some("active" | "stale" | "blocked" | "away")
                );
            let age_seconds = parse_ts(&t.updated_at)
                .map(|ts| (now - ts).num_seconds().max(0))
                .unwrap_or(0);
            let latest_note = latest_notes.get(&t.id).cloned();
            let active_holds =
                self.active_holds_for_task_parts(&t.id, t.url.as_deref(), &t.scope, None)?;
            matched.push((
                BoardEntry {
                    task: t,
                    unattended,
                    owner_status,
                    latest_note,
                    age_seconds,
                    active_holds,
                },
                change_seq,
            ));
        }

        let use_pagination_meta = q.since_seq.is_some() || q.limit.is_some();
        let (kept_entries, next_cursor, has_more, total_matched) = if use_pagination_meta {
            matched.sort_by(|(a, sa), (b, sb)| sa.cmp(sb).then_with(|| a.task.id.cmp(&b.task.id)));
            let total = matched.len();
            if let Some(lim) = q.limit.filter(|&n| n > 0) {
                if total > lim {
                    let cutoff_seq = matched[lim].1;
                    if q.since_seq.is_some() {
                        let any_strictly_before =
                            matched[..lim].iter().any(|(_, s)| *s < cutoff_seq);
                        let split_idx = if any_strictly_before {
                            matched.iter().take_while(|(_, s)| *s < cutoff_seq).count()
                        } else {
                            matched.iter().take_while(|(_, s)| *s <= cutoff_seq).count()
                        };
                        let has_more = split_idx < total;
                        matched.truncate(split_idx);
                        let next_c = matched.last().map(|(_, s)| *s).or(q.since_seq);
                        let entries: Vec<BoardEntry> =
                            matched.into_iter().map(|(e, _)| e).collect();
                        (entries, next_c, has_more, Some(total))
                    } else {
                        matched.truncate(lim);
                        let entries: Vec<BoardEntry> =
                            matched.into_iter().map(|(e, _)| e).collect();
                        (entries, Some(self.latest_seq()?), true, Some(total))
                    }
                } else {
                    let next_c = matched.last().map(|(_, s)| *s).or(q.since_seq);
                    let entries: Vec<BoardEntry> = matched.into_iter().map(|(e, _)| e).collect();
                    (entries, next_c, false, Some(total))
                }
            } else {
                let next_c = matched.last().map(|(_, s)| *s).or(q.since_seq);
                let entries: Vec<BoardEntry> = matched.into_iter().map(|(e, _)| e).collect();
                (entries, next_c, false, Some(total))
            }
        } else {
            let entries: Vec<BoardEntry> = matched.into_iter().map(|(e, _)| e).collect();
            (entries, None, false, None)
        };

        let mut by_col: BTreeMap<String, Vec<BoardEntry>> = BTreeMap::new();
        for col in &column_order {
            by_col.insert((*col).to_string(), Vec::new());
        }
        let mut counts: BTreeMap<String, usize> = BTreeMap::new();
        let mut total_open = 0usize;
        let mut unattended_count = 0usize;
        for entry in kept_entries {
            let is_open = entry.task.status != "done" && entry.task.status != "cancelled";
            if is_open {
                total_open += 1;
                if entry.unattended {
                    unattended_count += 1;
                }
            }
            *counts.entry(entry.task.status.clone()).or_insert(0) += 1;
            by_col
                .entry(entry.task.status.clone())
                .or_default()
                .push(entry);
        }

        let mut columns = Vec::new();
        for status in column_order {
            if let Some(entries) = by_col.remove(status) {
                if !entries.is_empty() {
                    columns.push(BoardColumn {
                        status: status.to_string(),
                        entries,
                    });
                }
            }
        }
        for (status, entries) in by_col {
            if !entries.is_empty() {
                columns.push(BoardColumn { status, entries });
            }
        }

        Ok(BoardReport {
            project_id: q.project_id.to_string(),
            total_open,
            unattended_count,
            counts,
            columns,
            next_cursor,
            has_more,
            total_matched,
        })
    }

    pub fn list_tasks_filtered(&self, filter: &TaskListFilter) -> Result<TaskListResult, AppError> {
        let since_ts = crate::telemetry::parse_since_window(filter.updated_since.as_deref())?;
        let owner_filter = filter
            .owner
            .as_deref()
            .map(|o| o.trim().trim_start_matches('@').to_string())
            .filter(|o| !o.is_empty());
        let status_filter = filter
            .status
            .as_deref()
            .map(|s| s.trim().to_ascii_lowercase())
            .filter(|s| !s.is_empty());
        let include_done =
            filter.include_done || matches!(status_filter.as_deref(), Some("done" | "cancelled"));

        let all = self.list_tasks(include_done)?;
        let mut matched: Vec<Task> = all
            .into_iter()
            .filter(|t| {
                if let Some(owner) = &owner_filter {
                    let task_owner = t.owner.as_deref().map(|o| o.trim_start_matches('@'));
                    if task_owner != Some(owner.as_str()) {
                        return false;
                    }
                }
                if let Some(status) = &status_filter {
                    if !t.status.eq_ignore_ascii_case(status) {
                        return false;
                    }
                }
                if let Some(since) = &since_ts {
                    if t.updated_at.as_str() < since.as_str() {
                        return false;
                    }
                }
                true
            })
            .collect();

        let total_matched = matched.len();
        if let Some(limit) = filter.limit.filter(|&n| n > 0) {
            if matched.len() > limit {
                matched.truncate(limit);
            }
        }
        let remaining = total_matched.saturating_sub(matched.len());
        for t in &mut matched {
            t.active_holds = self
                .active_holds_for_task_parts(&t.id, t.url.as_deref(), &t.scope, None)
                .unwrap_or_default();
        }

        Ok(TaskListResult {
            tasks: matched,
            total_matched,
            remaining,
        })
    }
}
