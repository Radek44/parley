use super::*;

/// The message a reply answers.
struct RepliedMessage {
    seq: i64,
    sender: String,
    to: Vec<String>,
    thread_id: Option<String>,
}

impl Store {
    pub fn record_fact(
        &self,
        req: FactRecordRequest,
        repo_root: Option<&Path>,
    ) -> Result<Fact, AppError> {
        let key = req.key.trim().to_string();
        if key.is_empty() {
            return Err(AppError::InvalidInput("fact `key` cannot be empty".into()));
        }
        let statement = guard_text(
            "statement",
            req.statement.trim(),
            &self.config.security,
            req.allow_secret_like,
        )?;
        if statement.is_empty() {
            return Err(AppError::InvalidInput(
                "fact `statement` cannot be empty".into(),
            ));
        }

        let evidence = match req.evidence {
            Some(mut e) => {
                let cfg = &self.config.security;
                e.command = guard_opt_text("evidence", e.command, cfg, req.allow_secret_like)?;
                e.commit = guard_opt_text("evidence", e.commit, cfg, req.allow_secret_like)?;
                Some(e)
            }
            None => None,
        };

        let mut norm_scope = Vec::with_capacity(req.scope.len());
        for s in &req.scope {
            norm_scope.push(normalize_scope_target(s, repo_root)?);
        }
        let doc_refs = guard_list(
            "doc_refs",
            &req.doc_refs,
            &self.config.security,
            req.allow_secret_like,
        )?;
        let doc_refs = normalize_doc_refs(&doc_refs, repo_root)?;

        let id = req.id.unwrap_or_else(new_ulid);
        let existing_same_id: Option<String> = self
            .conn
            .query_row("SELECT id FROM facts WHERE id = ?1", params![id], |row| {
                row.get(0)
            })
            .optional()?;
        if let Some(existing_id) = existing_same_id {
            return self
                .get_fact(&existing_id)?
                .ok_or_else(|| AppError::Internal(anyhow::anyhow!("fact disappeared")));
        }

        let prev_active_id: Option<String> = self
            .conn
            .query_row(
                "SELECT id FROM facts WHERE key = ?1 AND superseded_by IS NULL ORDER BY created_at DESC LIMIT 1",
                params![key],
                |row| row.get(0),
            )
            .optional()?;

        let created_at = req.created_at.unwrap_or_else(|| fmt_ts(now_utc()));
        let scope_json = serde_json::to_string(&norm_scope)
            .map_err(|e| AppError::Internal(anyhow::anyhow!(e)))?;
        let evidence_json = evidence
            .as_ref()
            .map(serde_json::to_string)
            .transpose()
            .map_err(|e| AppError::Internal(anyhow::anyhow!(e)))?;
        let doc_refs_json =
            serde_json::to_string(&doc_refs).map_err(|e| AppError::Internal(anyhow::anyhow!(e)))?;

        self.conn.execute(
            "INSERT INTO facts (id, key, statement, scope_json, evidence_json, doc_refs_json, pinned, author, supersedes_id, superseded_by, durable, created_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, NULL, ?10, ?11)",
            params![
                id,
                key,
                statement,
                scope_json,
                evidence_json,
                doc_refs_json,
                if req.pinned { 1 } else { 0 },
                req.author,
                prev_active_id,
                if req.durable { 1 } else { 0 },
                created_at
            ],
        )?;

        if let Some(ref prev_id) = prev_active_id {
            self.conn.execute(
                "UPDATE facts SET superseded_by = ?1 WHERE id = ?2",
                params![id, prev_id],
            )?;
            self.append_event(
                &req.author,
                "fact.superseded",
                Some(prev_id),
                &serde_json::json!({ "key": key, "superseded_by": id }),
            )?;
        }

        self.append_event(
            &req.author,
            "fact.recorded",
            Some(&id),
            &serde_json::json!({ "key": key, "pinned": req.pinned, "durable": req.durable }),
        )?;

        Ok(Fact {
            id,
            key,
            statement,
            scope: norm_scope,
            evidence,
            doc_refs,
            pinned: req.pinned,
            author: req.author,
            supersedes_id: prev_active_id,
            superseded_by: None,
            durable: req.durable,
            durable_path: None,
            created_at,
        })
    }

    pub fn batch_record_facts(
        &self,
        items: Vec<Result<FactRecordRequest, AppError>>,
        repo_root: Option<&Path>,
        write_file: impl Fn(&Fact) -> Result<(), AppError>,
    ) -> Result<(Vec<Fact>, crate::model::BatchWriteReport), AppError> {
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
            let saved = item.and_then(|req| self.record_fact(req, repo_root));
            match saved.and_then(|done| write_file(&done).map(|()| done)) {
                Ok(fact) => {
                    if let Err(e) = self.conn.execute_batch(&format!("RELEASE SAVEPOINT {sp};")) {
                        let _ = self.conn.execute_batch("ROLLBACK;");
                        return Err(e.into());
                    }
                    results.push(crate::model::BatchItemResult {
                        index,
                        ok: true,
                        id: Some(fact.id.clone()),
                        key: Some(fact.key.clone()),
                        error: None,
                    });
                    written.push(fact);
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

    pub fn get_fact(&self, id: &str) -> Result<Option<Fact>, AppError> {
        self.conn
            .query_row(
                "SELECT id, key, statement, scope_json, evidence_json, doc_refs_json, pinned, author, supersedes_id, superseded_by, durable, created_at FROM facts WHERE id = ?1",
                params![id],
                row_to_fact,
            )
            .optional()
            .map_err(AppError::from)
    }

    pub fn list_active_facts(&self) -> Result<Vec<Fact>, AppError> {
        let mut stmt = self.conn.prepare(
            "SELECT id, key, statement, scope_json, evidence_json, doc_refs_json, pinned, author, supersedes_id, superseded_by, durable, created_at FROM facts WHERE superseded_by IS NULL ORDER BY pinned DESC, created_at DESC",
        )?;
        let rows = stmt
            .query_map([], row_to_fact)?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    /// Ids of the facts that others than `agent_id` recorded after event `after_seq` and up to
    /// `up_to_seq`, oldest first. Counts facts read from `.parley/decisions/`, whose
    /// `created_at` can be much older than their arrival here.
    pub fn fact_ids_recorded_between(
        &self,
        after_seq: i64,
        up_to_seq: i64,
        agent_id: &str,
    ) -> Result<Vec<String>, AppError> {
        let mut stmt = self.conn.prepare(
            "SELECT entity_id FROM events WHERE seq > ?1 AND seq <= ?2 AND type = 'fact.recorded' AND actor <> ?3 AND entity_id IS NOT NULL ORDER BY seq",
        )?;
        let rows = stmt
            .query_map(params![after_seq, up_to_seq, agent_id], |row| row.get(0))?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    fn resolve_owned_message(
        &self,
        raw_target: &str,
        expected_sender: &str,
        verb: &str,
    ) -> Result<(i64, Vec<String>, Option<String>), AppError> {
        let trimmed = raw_target.trim();
        let parsed_seq: Option<i64> = trimmed.trim_start_matches('#').parse().ok();
        let row: Option<(i64, String, String, Option<String>)> = match parsed_seq {
            Some(seq_num) => self
                .conn
                .query_row(
                    "SELECT seq, sender, to_json, thread_id FROM messages WHERE id = ?1 OR seq = ?2 LIMIT 1",
                    params![trimmed, seq_num],
                    |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
                )
                .optional()?,
            None => self
                .conn
                .query_row(
                    "SELECT seq, sender, to_json, thread_id FROM messages WHERE id = ?1 LIMIT 1",
                    params![trimmed],
                    |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
                )
                .optional()?,
        };
        let Some((seq, sender, to_json, thread_id)) = row else {
            return Err(AppError::InvalidInput(format!(
                "{verb} target `{trimmed}` does not match any existing message id or seq"
            )));
        };
        if sender != expected_sender {
            return Err(AppError::InvalidInput(format!(
                "cannot {verb} message #{seq} sent by `{sender}`; only the original sender may {verb} it"
            )));
        }
        let orig_to: Vec<String> = serde_json::from_str(&to_json).unwrap_or_default();
        Ok((seq, orig_to, thread_id))
    }

    /// The recipients of messages `from` sent earlier and now corrects or retracts.
    pub(crate) fn recipients_of_own_messages(
        &self,
        targets: &[String],
        from: &str,
        verb: &str,
    ) -> Result<Vec<String>, AppError> {
        let mut out = Vec::new();
        for raw in parse_message_targets(targets) {
            out.extend(self.resolve_owned_message(&raw, from, verb)?.1);
        }
        Ok(out)
    }

    fn resolve_replied_message(&self, target: &str) -> Result<RepliedMessage, AppError> {
        // No message has seq 0, so a target that is not a number only matches by id.
        let seq: i64 = target.trim_start_matches('#').parse().unwrap_or(0);
        self.conn
            .query_row(
                "SELECT seq, sender, to_json, thread_id FROM messages WHERE id = ?1 OR seq = ?2 LIMIT 1",
                params![target, seq],
                |row| {
                    Ok(RepliedMessage {
                        seq: row.get(0)?,
                        sender: row.get(1)?,
                        to: serde_json::from_str(&row.get::<_, String>(2)?).unwrap_or_default(),
                        thread_id: row.get(3)?,
                    })
                },
            )
            .optional()?
            .ok_or_else(|| {
                AppError::InvalidInput(format!(
                    "reply_to `{target}` does not match any existing message id or seq"
                ))
            })
    }

    /// Who a reply goes to when the sender names nobody: the author of the message, or its
    /// recipients when an agent follows up on its own message. Empty for a notice from parley
    /// itself, which nobody can answer. Never an error: the sender did not choose these.
    fn default_reply_recipients(
        &self,
        parent: &RepliedMessage,
        from: &str,
        now: chrono::DateTime<chrono::Utc>,
    ) -> (Vec<String>, Vec<String>) {
        if parent.sender == from {
            return (parent.to.clone(), Vec::new());
        }
        if parent.sender == "system" {
            return (Vec::new(), Vec::new());
        }
        match self.validate_recipient_agent(&parent.sender, true, now) {
            Ok((id, warnings)) => (vec![format!("@{id}")], warnings),
            Err(_) => (Vec::new(), Vec::new()),
        }
    }

    pub fn send_message(&self, req: MessageSendRequest) -> Result<Message, AppError> {
        let kind = req.kind.to_ascii_lowercase();
        if !matches!(
            kind.as_str(),
            "info" | "question" | "warning" | "request" | "blocker" | "intent"
        ) {
            return Err(AppError::InvalidInput(format!(
                "invalid message kind `{kind}`"
            )));
        }

        let mut target_details: Vec<(i64, Vec<String>, Option<String>)> = Vec::new();
        let mut resolved_corrects: Vec<i64> = Vec::new();
        for raw in parse_message_targets(&req.corrects) {
            let (seq, orig_to, orig_thread) =
                self.resolve_owned_message(&raw, &req.from, "correct")?;
            if !resolved_corrects.contains(&seq) {
                resolved_corrects.push(seq);
                target_details.push((seq, orig_to, orig_thread));
            }
        }
        let mut resolved_retracts: Vec<i64> = Vec::new();
        for raw in parse_message_targets(&req.retracts) {
            let (seq, orig_to, orig_thread) =
                self.resolve_owned_message(&raw, &req.from, "retract")?;
            if resolved_corrects.contains(&seq) {
                return Err(AppError::InvalidInput(format!(
                    "message #{seq} cannot appear in both `corrects` and `retracts`"
                )));
            }
            if !resolved_retracts.contains(&seq) {
                resolved_retracts.push(seq);
                target_details.push((seq, orig_to, orig_thread));
            }
        }

        let raw_body = if req.body.trim().is_empty()
            && !resolved_retracts.is_empty()
            && resolved_corrects.is_empty()
        {
            let tags: Vec<String> = resolved_retracts.iter().map(|s| format!("#{s}")).collect();
            format!("Retracted {}", tags.join(", "))
        } else {
            req.body.trim().to_string()
        };
        let body = guard_text(
            "body",
            &raw_body,
            &self.config.security,
            req.allow_secret_like,
        )?;
        let refs = guard_list(
            "refs",
            &req.refs,
            &self.config.security,
            req.allow_secret_like,
        )?;
        if body.is_empty() {
            return Err(AppError::InvalidInput(
                "message `body` cannot be empty".into(),
            ));
        }

        let mut raw_to: Vec<String> = Vec::new();
        for entry in &req.to {
            if entry.trim().is_empty() {
                return Err(AppError::InvalidInput("recipient cannot be empty".into()));
            }
            for part in entry.split(',') {
                let p = part.trim();
                if p.is_empty() {
                    return Err(AppError::InvalidInput("recipient cannot be empty".into()));
                }
                if !raw_to.iter().any(|existing| existing == p) {
                    raw_to.push(p.to_string());
                }
            }
        }
        if raw_to.is_empty() && !target_details.is_empty() {
            for (_, orig_to, _) in &target_details {
                for r in orig_to {
                    if !raw_to.iter().any(|existing| existing == r) {
                        raw_to.push(r.clone());
                    }
                }
            }
        }
        let now = now_utc();
        let allow_unknown = req.allow_unknown_recipient || req.from == "system";
        let mut to: Vec<String> = Vec::new();
        let mut warnings = Vec::new();
        for recipient in raw_to {
            if recipient.starts_with('#') {
                if recipient == "#" || recipient.chars().any(char::is_whitespace) {
                    return Err(AppError::InvalidInput(format!(
                        "invalid topic recipient `{recipient}`"
                    )));
                }
                if !to.iter().any(|existing| existing == &recipient) {
                    to.push(recipient);
                }
                continue;
            }
            let (canonical_id, warns) =
                self.validate_recipient_agent(&recipient, allow_unknown, now)?;
            warnings.extend(warns);
            let normalized = format!("@{canonical_id}");
            if !to.iter().any(|existing| existing == &normalized) {
                to.push(normalized);
            }
        }
        let reply_to = req
            .reply_to
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        let replied_parent = reply_to
            .as_deref()
            .map(|target| self.resolve_replied_message(target))
            .transpose()?;
        if to.is_empty() {
            if let Some(ref parent) = replied_parent {
                let (inherited, warns) = self.default_reply_recipients(parent, &req.from, now);
                to = inherited;
                warnings.extend(warns);
            }
        }
        if to.is_empty() {
            to.push("#all".to_string());
        }

        // Ensure every prior reader whose cursor or read state had already passed an updated
        // original is directly included in recipients if not already covered.
        for (orig_seq, orig_to, _) in &target_details {
            let mut reader_stmt = self.conn.prepare(
                "SELECT DISTINCT agent_id FROM cursors WHERE last_seq >= ?1
                 UNION
                 SELECT DISTINCT agent_id FROM message_reads WHERE seq = ?1",
            )?;
            let readers = reader_stmt
                .query_map(params![orig_seq], |row| row.get::<_, String>(0))?
                .collect::<Result<Vec<_>, _>>()?;
            for reader in readers {
                if reader == req.from || !recipient_covers_agent(orig_to, &reader) {
                    continue;
                }
                if !recipient_covers_agent(&to, &reader) {
                    to.push(format!("@{reader}"));
                }
            }
        }

        let mut thread_id = req
            .thread_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        if thread_id.is_none() {
            thread_id = replied_parent.as_ref().and_then(|p| p.thread_id.clone());
        }
        if thread_id.is_none() {
            thread_id = target_details.iter().find_map(|(_, _, tid)| tid.clone());
        }

        let id = new_ulid();
        let created_at = fmt_ts(now_utc());
        let to_json =
            serde_json::to_string(&to).map_err(|e| AppError::Internal(anyhow::anyhow!(e)))?;
        let refs_json =
            serde_json::to_string(&refs).map_err(|e| AppError::Internal(anyhow::anyhow!(e)))?;
        let corrects_json = serde_json::to_string(&resolved_corrects)
            .map_err(|e| AppError::Internal(anyhow::anyhow!(e)))?;
        let retracts_json = serde_json::to_string(&resolved_retracts)
            .map_err(|e| AppError::Internal(anyhow::anyhow!(e)))?;

        let seq = self.append_event(
            &req.from,
            "message.sent",
            Some(&id),
            &serde_json::json!({
                "to": to,
                "kind": kind,
                "thread_id": thread_id,
                "corrects": resolved_corrects,
                "retracts": resolved_retracts,
            }),
        )?;

        self.conn.execute(
            "INSERT INTO messages (seq, id, sender, to_json, kind, body, refs_json, thread_id, reply_to, created_at, corrects_json, retracts_json, corrected_by, retracted_by)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, NULL, NULL)",
            params![
                seq,
                id,
                req.from,
                to_json,
                kind,
                body,
                refs_json,
                thread_id,
                reply_to,
                created_at,
                corrects_json,
                retracts_json
            ],
        )?;

        for &orig_seq in &resolved_corrects {
            self.conn.execute(
                "UPDATE messages SET corrected_by = ?1 WHERE seq = ?2",
                params![seq, orig_seq],
            )?;
        }
        for &orig_seq in &resolved_retracts {
            self.conn.execute(
                "UPDATE messages SET retracted_by = ?1 WHERE seq = ?2",
                params![seq, orig_seq],
            )?;
        }

        if let Some(parent_seq) = replied_parent.map(|p| p.seq) {
            if req.from != "system" {
                let _ = self.record_message_reads(&req.from, &[parent_seq]);
                let cursor: i64 = self
                    .conn
                    .query_row(
                        "SELECT COALESCE((SELECT last_seq FROM cursors WHERE agent_id = ?1), 0)",
                        params![req.from],
                        |row| row.get(0),
                    )
                    .unwrap_or(0);
                if cursor < parent_seq {
                    warnings.push(format!(
                        "your read cursor is at seq {cursor}, behind replied message #{parent_seq}; run `parley brief --ack` to advance it"
                    ));
                }
            }
        }

        Ok(Message {
            seq,
            id,
            from: req.from,
            to,
            kind,
            body,
            refs,
            thread_id,
            reply_to,
            corrects: resolved_corrects,
            retracts: resolved_retracts,
            corrected_by: None,
            retracted_by: None,
            created_at,
            warnings,
        })
    }

    pub fn list_messages_since(&self, since_seq: i64) -> Result<Vec<Message>, AppError> {
        let mut stmt = self.conn.prepare(
            "SELECT seq, id, sender, to_json, kind, body, refs_json, thread_id, reply_to, created_at, corrects_json, retracts_json, corrected_by, retracted_by FROM messages WHERE seq > ?1 ORDER BY seq ASC",
        )?;
        let rows = stmt
            .query_map(params![since_seq], row_to_message)?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    pub fn list_messages_in_thread(
        &self,
        thread_id: &str,
        since_seq: i64,
    ) -> Result<Vec<Message>, AppError> {
        let mut stmt = self.conn.prepare(
            "SELECT seq, id, sender, to_json, kind, body, refs_json, thread_id, reply_to, created_at, corrects_json, retracts_json, corrected_by, retracted_by FROM messages WHERE thread_id = ?1 AND seq > ?2 ORDER BY seq ASC",
        )?;
        let rows = stmt
            .query_map(params![thread_id, since_seq], row_to_message)?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    /// Creates a new structured consensus `Proposal` and opens a thread for discussion.
    pub fn create_proposal(
        &self,
        req: ProposalCreateRequest,
        repo_root: Option<&Path>,
    ) -> Result<Proposal, AppError> {
        let title = guard_text(
            "title",
            req.title.trim(),
            &self.config.security,
            req.allow_secret_like,
        )?;
        if title.is_empty() {
            return Err(AppError::InvalidInput(
                "proposal `title` cannot be empty".into(),
            ));
        }
        let body = guard_text(
            "body",
            req.body.trim(),
            &self.config.security,
            req.allow_secret_like,
        )?;
        if body.is_empty() {
            return Err(AppError::InvalidInput(
                "proposal `body` cannot be empty".into(),
            ));
        }

        let id = req.id.unwrap_or_else(new_ulid);
        if let Some(existing) = self.get_proposal(&id)? {
            return Ok(existing);
        }

        let mut norm_scope = Vec::with_capacity(req.scope.len());
        for s in &req.scope {
            norm_scope.push(normalize_scope_target(s, repo_root)?);
        }
        let doc_refs = guard_list(
            "doc_refs",
            &req.doc_refs,
            &self.config.security,
            req.allow_secret_like,
        )?;
        let doc_refs = normalize_doc_refs(&doc_refs, repo_root)?;
        let thread_id = req.thread_id.unwrap_or_else(|| {
            let short: String = id.chars().take(10).collect();
            format!("prop-{}", short.to_ascii_lowercase())
        });
        let max_rounds = req
            .max_rounds
            .unwrap_or(self.config.proposals.default_max_rounds)
            .max(1);
        let created_at = req.created_at.unwrap_or_else(|| fmt_ts(now_utc()));

        let votes = vec![ProposalVote {
            agent_id: req.author.clone(),
            stance: "agree".to_string(),
            note: Some("author".to_string()),
            ts: created_at.clone(),
        }];

        let scope_json = serde_json::to_string(&norm_scope)
            .map_err(|e| AppError::Internal(anyhow::anyhow!(e)))?;
        let doc_refs_json =
            serde_json::to_string(&doc_refs).map_err(|e| AppError::Internal(anyhow::anyhow!(e)))?;
        let votes_json =
            serde_json::to_string(&votes).map_err(|e| AppError::Internal(anyhow::anyhow!(e)))?;

        self.conn.execute(
            r#"
            INSERT INTO proposals (id, key, title, body, author, thread_id, scope_json, doc_refs_json, votes_json, round, max_rounds, status, durable, created_at, updated_at)
            VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, 1, ?10, 'open', ?11, ?12, ?12)
            "#,
            params![
                id,
                req.key,
                title,
                body,
                req.author,
                thread_id,
                scope_json,
                doc_refs_json,
                votes_json,
                max_rounds,
                if req.durable { 1 } else { 0 },
                created_at
            ],
        )?;

        self.append_event(
            &req.author,
            "proposal.created",
            Some(&id),
            &serde_json::json!({ "title": title, "key": req.key, "thread_id": thread_id }),
        )?;

        // Open the discussion thread with a targeted request message.
        let _ = self.send_message(MessageSendRequest {
            from: req.author.clone(),
            to: vec!["#all".to_string()],
            kind: "request".to_string(),
            body: format!("Proposal `{id}`: {title} — {body}"),
            refs: norm_scope.clone(),
            thread_id: Some(thread_id.clone()),
            reply_to: None,
            allow_secret_like: true,
            allow_unknown_recipient: true,
            ..Default::default()
        });

        Ok(Proposal {
            id,
            key: req.key,
            title,
            body,
            author: req.author,
            thread_id,
            scope: norm_scope,
            doc_refs,
            votes,
            round: 1,
            max_rounds,
            status: "open".to_string(),
            durable: req.durable,
            durable_path: None,
            created_at: created_at.clone(),
            updated_at: created_at,
        })
    }

    /// Records a vote, and settles the proposal when `ratify` is set and allowed. One locked
    /// step, so votes that arrive together all count and a refused one leaves nothing behind.
    pub fn vote_proposal(
        &self,
        req: ProposalVoteRequest,
        repo_root: Option<&Path>,
    ) -> Result<ProposalVoteOutcome, AppError> {
        self.in_write_tx(|| self.record_vote(req, repo_root))
    }

    /// What still keeps `agent_id` from settling `p`, judged by the votes in it. A person can
    /// always settle it. An agent needs the agreement of an agent that is neither the author
    /// nor a sub-agent, no open objection, and a proposal that was not handed to a person.
    fn ratify_blocker(
        p: &Proposal,
        agent_id: &str,
        known_workers: &BTreeSet<String>,
    ) -> Option<String> {
        if agent_id == "human" {
            return None;
        }
        if p.status == "needs_human" {
            return Some("it was escalated, so a person has to settle it".to_string());
        }
        let against: Vec<&str> = p
            .votes
            .iter()
            .filter(|v| v.stance != "agree")
            .map(|v| v.agent_id.as_str())
            .collect();
        if !against.is_empty() {
            return Some(format!(
                "`{}` did not agree; settle that first, or let a person decide (`--escalate`)",
                against.join("`, `")
            ));
        }
        let seconded = p.votes.iter().any(|v| {
            v.stance == "agree" && v.agent_id != p.author && !known_workers.contains(&v.agent_id)
        });
        (!seconded).then(|| {
            format!(
                "it needs the agreement of an agent other than its author `{}` (sub-agents don't \
                 count), or of a person",
                p.author
            )
        })
    }

    fn record_vote(
        &self,
        req: ProposalVoteRequest,
        repo_root: Option<&Path>,
    ) -> Result<ProposalVoteOutcome, AppError> {
        // Agents reach for everyday words; map them onto the three stances.
        let stance = match req.stance.trim().to_ascii_lowercase().as_str() {
            "yes" | "approve" | "accept" | "support" | "ok" | "+1" => "agree".to_string(),
            "disagree" | "reject" | "no" | "oppose" | "against" | "-1" => "object".to_string(),
            "amend" | "alternative" | "counterproposal" => "counter".to_string(),
            other => other.to_string(),
        };
        if !matches!(stance.as_str(), "agree" | "counter" | "object") {
            return Err(AppError::InvalidInput(format!(
                "invalid stance `{stance}`; expected `agree`, `counter`, or `object`"
            )));
        }

        let mut p = self.get_proposal(&req.proposal_id)?.ok_or_else(|| {
            AppError::InvalidInput(format!("proposal `{}` not found", req.proposal_id))
        })?;
        if p.status == "ratified" || p.status == "withdrawn" {
            return Err(AppError::InvalidInput(format!(
                "proposal `{}` is already `{}`",
                p.id, p.status
            )));
        }

        let note = guard_opt_text(
            "note",
            req.note,
            &self.config.security,
            req.allow_secret_like,
        )?;
        let now_str = fmt_ts(now_utc());

        if let Some(existing_vote) = p.votes.iter_mut().find(|v| v.agent_id == req.agent_id) {
            existing_vote.stance = stance.clone();
            existing_vote.note = note.clone();
            existing_vote.ts = now_str.clone();
        } else {
            p.votes.push(ProposalVote {
                agent_id: req.agent_id.clone(),
                stance: stance.clone(),
                note: note.clone(),
                ts: now_str.clone(),
            });
        }

        if stance == "counter" || stance == "object" {
            // The last round ends in escalation, not in a round past the limit.
            p.round = (p.round + 1).min(p.max_rounds.max(1));
        }

        let has_disagreement = p
            .votes
            .iter()
            .any(|v| v.stance == "counter" || v.stance == "object");

        let known_workers: BTreeSet<String> = self
            .list_sessions(true)?
            .into_iter()
            .filter(|s| s.parent_agent_id.is_some())
            .map(|s| s.agent_id)
            .collect();
        if req.ratify && !req.escalate {
            if stance != "agree" {
                return Err(AppError::InvalidInput(format!(
                    "`ratify` goes with the stance `agree`, not `{stance}`; nothing was saved"
                )));
            }
            if let Some(blocker) = Self::ratify_blocker(&p, &req.agent_id, &known_workers) {
                return Err(AppError::InvalidInput(format!(
                    "proposal `{}` can't be ratified yet: {blocker}. Nothing was saved; vote \
                     without `ratify` to record your stance",
                    p.id
                )));
            }
        }

        let mut ratified_fact = None;
        if req.escalate || (has_disagreement && p.round >= p.max_rounds && !req.ratify) {
            p.status = "needs_human".to_string();
        } else if req.ratify && stance == "agree" && !req.escalate {
            p.status = "ratified".to_string();
            if let Some(ref key) = p.key {
                // Preserve the ratified proposal specification rather than overwriting it with a voter note.
                let statement = format!("{}: {}", p.title, p.body);
                let fact = self.record_fact(
                    FactRecordRequest {
                        id: None,
                        key: key.clone(),
                        statement,
                        scope: p.scope.clone(),
                        evidence: Some(FactEvidence {
                            kind: "decision".to_string(),
                            command: None,
                            commit: None,
                            passed: Some(true),
                        }),
                        doc_refs: p.doc_refs.clone(),
                        pinned: false,
                        author: req.agent_id.clone(),
                        durable: p.durable,
                        created_at: None,
                        allow_secret_like: true,
                    },
                    repo_root,
                )?;
                ratified_fact = Some(fact);
            }
        }

        p.updated_at = now_str.clone();
        let votes_json =
            serde_json::to_string(&p.votes).map_err(|e| AppError::Internal(anyhow::anyhow!(e)))?;
        self.conn.execute(
            "UPDATE proposals SET votes_json = ?2, round = ?3, status = ?4, updated_at = ?5 WHERE id = ?1",
            params![p.id, votes_json, p.round, p.status, p.updated_at],
        )?;

        let msg_kind = match stance.as_str() {
            "agree" => "info",
            "counter" => "question",
            _ => "warning",
        };
        let _ = self.send_message(MessageSendRequest {
            from: req.agent_id.clone(),
            to: vec!["#all".to_string()],
            kind: msg_kind.to_string(),
            body: format!(
                "[Proposal {} | {} | round {}/{} -> {}] {}",
                p.id,
                stance,
                p.round,
                p.max_rounds,
                p.status,
                note.as_deref().unwrap_or(&p.title)
            ),
            refs: vec![p.id.clone()],
            thread_id: Some(p.thread_id.clone()),
            reply_to: None,
            allow_secret_like: true,
            allow_unknown_recipient: true,
            ..Default::default()
        });

        let ev_type = if p.status == "needs_human" {
            "proposal.escalated"
        } else if p.status == "ratified" {
            "proposal.ratified"
        } else {
            "proposal.voted"
        };
        self.append_event(
            &req.agent_id,
            ev_type,
            Some(&p.id),
            &serde_json::json!({ "stance": stance, "round": p.round, "status": p.status }),
        )?;

        let active_leads: Vec<String> = self
            .list_sessions(false)?
            .into_iter()
            .filter(|s| s.status == "active" && s.parent_agent_id.is_none())
            .map(|s| s.agent_id)
            .collect();
        let all_active_agreed = active_leads.iter().all(|id| {
            p.votes
                .iter()
                .any(|v| v.agent_id == *id && v.stance == "agree")
        });
        let agree_count = p
            .votes
            .iter()
            .filter(|v| v.stance == "agree" && !known_workers.contains(&v.agent_id))
            .count();
        let quorum_reached = p.status == "open"
            && !has_disagreement
            && all_active_agreed
            && (if active_leads.is_empty() {
                agree_count >= 2
            } else {
                agree_count >= active_leads.len() && (active_leads.len() >= 2 || agree_count >= 2)
            });
        let hint = if quorum_reached {
            Some(format!(
                "All active peers ({agree_count} agree) support `{}` — re-run with `ratify=true` / `--ratify` to finalize it.",
                p.id
            ))
        } else {
            None
        };

        Ok(ProposalVoteOutcome {
            proposal: p,
            ratified_fact,
            quorum_reached,
            hint,
        })
    }

    pub fn upsert_ingested_proposal(&self, p: &Proposal) -> Result<(), AppError> {
        let scope_json =
            serde_json::to_string(&p.scope).map_err(|e| AppError::Internal(anyhow::anyhow!(e)))?;
        let doc_refs_json = serde_json::to_string(&p.doc_refs)
            .map_err(|e| AppError::Internal(anyhow::anyhow!(e)))?;
        let votes_json =
            serde_json::to_string(&p.votes).map_err(|e| AppError::Internal(anyhow::anyhow!(e)))?;

        self.conn.execute(
            r#"
            INSERT INTO proposals (id, key, title, body, author, thread_id, scope_json, doc_refs_json, votes_json, round, max_rounds, status, durable, created_at, updated_at)
            VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, 1, ?13, ?14)
            ON CONFLICT(id) DO UPDATE SET
              title = excluded.title,
              body = excluded.body,
              votes_json = excluded.votes_json,
              round = excluded.round,
              status = excluded.status,
              durable = 1,
              updated_at = excluded.updated_at
            "#,
            params![
                p.id,
                p.key,
                p.title,
                p.body,
                p.author,
                p.thread_id,
                scope_json,
                doc_refs_json,
                votes_json,
                p.round,
                p.max_rounds,
                p.status,
                p.created_at,
                p.updated_at
            ],
        )?;
        Ok(())
    }

    pub fn get_proposal(&self, id: &str) -> Result<Option<Proposal>, AppError> {
        self.conn
            .query_row(
                "SELECT id, key, title, body, author, thread_id, scope_json, doc_refs_json, votes_json, round, max_rounds, status, durable, created_at, updated_at FROM proposals WHERE id = ?1",
                params![id],
                row_to_proposal,
            )
            .optional()
            .map_err(AppError::from)
    }

    pub fn list_proposals(&self, open_only: bool) -> Result<Vec<Proposal>, AppError> {
        let sql = if open_only {
            "SELECT id, key, title, body, author, thread_id, scope_json, doc_refs_json, votes_json, round, max_rounds, status, durable, created_at, updated_at FROM proposals WHERE status IN ('open', 'needs_human') ORDER BY updated_at DESC"
        } else {
            "SELECT id, key, title, body, author, thread_id, scope_json, doc_refs_json, votes_json, round, max_rounds, status, durable, created_at, updated_at FROM proposals ORDER BY updated_at DESC"
        };
        let mut stmt = self.conn.prepare(sql)?;
        let rows = stmt
            .query_map([], row_to_proposal)?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    /// Blocks up to `timeout_secs` polling for new messages (in `thread_id` or addressed to `@agent_id`),
    /// proposal changes, matching claim releases (`watch_globs`), or incoming handoffs (`on_handoff`) past `since_seq`.
    #[allow(clippy::too_many_arguments)]
    pub fn poll_activity_once(
        &self,
        agent_id: &str,
        thread_id: Option<&str>,
        since_seq: i64,
        norm_watch: &[String],
        on_handoff: bool,
    ) -> Result<WaitPollStep, AppError> {
        if !norm_watch.is_empty() {
            let _ = self.sweep_leases(now_utc());
        }
        let messages = if let Some(tid) = thread_id {
            self.list_messages_in_thread(tid, since_seq)?
                .into_iter()
                .filter(|m| m.from != agent_id)
                .collect::<Vec<_>>()
        } else {
            self.list_messages_since(since_seq)?
                .into_iter()
                .filter(|m| {
                    m.from != agent_id
                        && m.to.iter().any(|t| {
                            t == "#all"
                                || t.starts_with('#')
                                || t == &format!("@{agent_id}")
                                || t == agent_id
                        })
                })
                .collect::<Vec<_>>()
        };

        let proposals = if let Some(tid) = thread_id {
            self.list_proposals(false)?
                .into_iter()
                .filter(|p| p.thread_id == tid)
                .collect()
        } else {
            self.list_proposals(true)?
        };

        let latest_seq = self.latest_seq()?;
        let proposal_changed =
            latest_seq > since_seq && self.has_proposal_event_since(since_seq)?;
        let released_claims = if !norm_watch.is_empty() && latest_seq > since_seq {
            self.matching_claim_releases_since(since_seq, norm_watch)?
        } else {
            Vec::new()
        };
        let handoffs = if on_handoff && latest_seq > since_seq {
            self.matching_handoffs_since(since_seq, agent_id)?
        } else {
            Vec::new()
        };
        let upgrade_notice = self.upgrade_notice_for_current_build()?;
        let upgraded_since = latest_seq > since_seq
            && upgrade_notice.is_some()
            && self.has_upgrade_event_since(since_seq)?;

        if !messages.is_empty()
            || proposal_changed
            || !released_claims.is_empty()
            || !handoffs.is_empty()
            || upgraded_since
        {
            return Ok(WaitPollStep {
                ready: Some(WaitResult {
                    woke_up: true,
                    timed_out: false,
                    since_seq,
                    latest_seq,
                    messages,
                    proposals: proposals.clone(),
                    released_claims,
                    handoffs,
                    upgrade_notice: upgrade_notice.clone(),
                }),
                latest_seq,
                proposals,
                upgrade_notice,
            });
        }

        Ok(WaitPollStep {
            ready: None,
            latest_seq,
            proposals,
            upgrade_notice,
        })
    }

    #[allow(clippy::too_many_arguments)]
    pub fn wait_for_activity(
        &self,
        agent_id: &str,
        thread_id: Option<&str>,
        since_seq: i64,
        timeout_secs: u64,
        watch_globs: &[String],
        on_handoff: bool,
        repo_root: Option<&Path>,
    ) -> Result<WaitResult, AppError> {
        let mut norm_watch = Vec::with_capacity(watch_globs.len());
        for g in watch_globs {
            norm_watch.push(normalize_claim_target(g, repo_root)?);
        }

        let deadline =
            std::time::Instant::now() + std::time::Duration::from_secs(timeout_secs.max(1));
        let mut renewed_at = None;
        loop {
            self.renew_waiting_session(agent_id, &mut renewed_at)?;
            let step =
                self.poll_activity_once(agent_id, thread_id, since_seq, &norm_watch, on_handoff)?;
            if let Some(res) = step.ready {
                return Ok(res);
            }

            if std::time::Instant::now() >= deadline {
                return Ok(WaitResult {
                    woke_up: false,
                    timed_out: true,
                    since_seq,
                    latest_seq: step.latest_seq,
                    messages: Vec::new(),
                    proposals: step.proposals,
                    released_claims: Vec::new(),
                    handoffs: Vec::new(),
                    upgrade_notice: step.upgrade_notice,
                });
            }

            std::thread::sleep(std::time::Duration::from_millis(150));
        }
    }

    /// Branch switches recorded for `agent_id`'s session after `since_seq`, oldest first,
    /// as `(from, to)` pairs.
    pub fn branch_changes_since(
        &self,
        agent_id: &str,
        since_seq: i64,
    ) -> Result<Vec<BranchChange>, AppError> {
        let mut stmt = self.conn.prepare(
            "SELECT payload FROM events WHERE seq > ?1 AND actor = ?2 AND type = 'session.branch_changed' ORDER BY seq ASC",
        )?;
        let payloads: Vec<String> = stmt
            .query_map(params![since_seq, agent_id], |row| row.get(0))?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(payloads
            .iter()
            .filter_map(|p| serde_json::from_str::<serde_json::Value>(p).ok())
            .map(|v| {
                let field = |k: &str| v.get(k).and_then(|x| x.as_str()).map(str::to_string);
                (field("from"), field("to"))
            })
            .collect())
    }

    fn matching_claim_releases_since(
        &self,
        since_seq: i64,
        watch_globs: &[String],
    ) -> Result<Vec<String>, AppError> {
        let mut stmt = self.conn.prepare(
            "SELECT payload FROM events WHERE seq > ?1 AND type IN ('claim.released', 'claim.expired', 'claim.stolen', 'claim.partially_stolen', 'resource.slot_available') ORDER BY seq ASC",
        )?;
        let payloads: Vec<String> = stmt
            .query_map(params![since_seq], |row| row.get(0))?
            .collect::<Result<Vec<_>, _>>()?;
        let mut out = BTreeSet::new();
        for p in payloads {
            if let Ok(val) = serde_json::from_str::<serde_json::Value>(&p) {
                if let Some(arr) = val.get("globs").and_then(|v| v.as_array()) {
                    for g in arr.iter().filter_map(|x| x.as_str()) {
                        if watch_globs.iter().any(|w| globs_overlap(g, w)) {
                            out.insert(g.to_string());
                        }
                    }
                }
            }
        }
        Ok(out.into_iter().collect())
    }

    /// Returns `(agent_id, globs, lease_expires_at)` for `claim.expired` events recorded after `since_seq`.
    pub fn expired_claims_since(
        &self,
        since_seq: i64,
    ) -> Result<Vec<(String, Vec<String>, String)>, AppError> {
        let mut stmt = self.conn.prepare(
            "SELECT payload FROM events WHERE seq > ?1 AND type = 'claim.expired' ORDER BY seq ASC",
        )?;
        let payloads: Vec<String> = stmt
            .query_map(params![since_seq], |row| row.get(0))?
            .collect::<Result<Vec<_>, _>>()?;
        let mut out = Vec::new();
        for p in payloads {
            if let Ok(val) = serde_json::from_str::<serde_json::Value>(&p) {
                let Some(agent_id) = val.get("agent_id").and_then(|v| v.as_str()) else {
                    continue;
                };
                let globs: Vec<String> = val
                    .get("globs")
                    .and_then(|v| v.as_array())
                    .map(|arr| {
                        arr.iter()
                            .filter_map(|x| x.as_str().map(str::to_string))
                            .collect()
                    })
                    .unwrap_or_default();
                let exp = val
                    .get("lease_expires_at")
                    .and_then(|v| v.as_str())
                    .unwrap_or("-")
                    .to_string();
                out.push((agent_id.to_string(), globs, exp));
            }
        }
        Ok(out)
    }

    /// Returns lost claims for `agent_id` (`expired`, `stolen`, or externally `released`)
    /// that have not yet been surfaced in an acknowledged brief (`loss_reported_at IS NULL`),
    /// along with a display timestamp for when the claim ended.
    pub fn list_unreported_lost_claims_for_agent(
        &self,
        agent_id: &str,
    ) -> Result<Vec<(Claim, String)>, AppError> {
        let now = now_utc();
        let cutoff_24h = fmt_ts(now - Duration::seconds(86400));
        let mut stmt = self.conn.prepare(
            "SELECT id, agent_id, worktree, globs_json, exclusions_json, mode, capacity, intent, \
             status, ttl_seconds, created_at, lease_expires_at, held_by, ended_at \
             FROM claims \
             WHERE agent_id = ?1 \
               AND loss_reported_at IS NULL \
               AND (status IN ('expired', 'stolen') OR (status = 'released' AND COALESCE(ended_by, '') != ?1)) \
               AND COALESCE(ended_at, CASE WHEN created_at >= ?2 THEN created_at ELSE lease_expires_at END) >= ?2 \
             ORDER BY created_at DESC",
        )?;
        let rows = stmt
            .query_map(params![agent_id, cutoff_24h], |row| {
                let globs_json: String = row.get(3)?;
                let exclusions_json: String = row.get(4)?;
                let cap_opt: Option<i64> = row.get(6)?;
                let created_at: String = row.get(10)?;
                let lease_expires_at: String = row.get(11)?;
                let ended_at: Option<String> = row.get(13)?;
                let display_ended = ended_at.unwrap_or_else(|| lease_expires_at.clone());
                let globs: Vec<String> = serde_json::from_str(&globs_json).unwrap_or_default();
                let exclusions: Vec<String> =
                    serde_json::from_str(&exclusions_json).unwrap_or_default();
                Ok((
                    Claim {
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
                        created_at,
                        lease_expires_at,
                    },
                    display_ended,
                ))
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    pub fn mark_claim_losses_reported(&self, claim_ids: &[String]) -> Result<(), AppError> {
        if claim_ids.is_empty() {
            return Ok(());
        }
        let now_str = fmt_ts(now_utc());
        for cid in claim_ids {
            self.conn.execute(
                "UPDATE claims SET loss_reported_at = ?2 WHERE id = ?1 AND loss_reported_at IS NULL",
                params![cid, now_str],
            )?;
        }
        Ok(())
    }

    pub(super) fn notify_previous_holders_of_ended_claims(
        &self,
        new_holder: &str,
        new_globs: &[String],
        new_intent: Option<&str>,
        stolen_ids: &[String],
        live_owners: &[String],
        now: DateTime<Utc>,
    ) -> Result<(), AppError> {
        let default_ttl = self.config.leases.claim_ttl_seconds.max(1);
        let cutoff_recent = fmt_ts(now - Duration::seconds(86400));
        let mut stmt = self.conn.prepare(
            "SELECT id, agent_id, globs_json, exclusions_json, ttl_seconds, created_at, lease_expires_at, ended_at \
             FROM claims \
             WHERE agent_id != ?1 \
               AND (status IN ('expired', 'stolen') \
                    OR (status = 'released' AND COALESCE(ended_by, '') != agent_id)) \
               AND takeover_notified_at IS NULL \
               AND COALESCE(ended_at, CASE WHEN created_at >= ?2 THEN created_at ELSE lease_expires_at END) >= ?2",
        )?;
        let rows = stmt
            .query_map(params![new_holder, cutoff_recent], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?,
                    row.get::<_, Option<i64>>(4)?,
                    row.get::<_, String>(5)?,
                    row.get::<_, String>(6)?,
                    row.get::<_, Option<String>>(7)?,
                ))
            })?
            .collect::<Result<Vec<_>, _>>()?;

        let stolen_set: std::collections::HashSet<&str> =
            stolen_ids.iter().map(String::as_str).collect();
        // Per owner: the paths of the ended claims, and the new claim's paths that touch them.
        let mut by_owner: std::collections::BTreeMap<String, (BTreeSet<String>, BTreeSet<String>)> =
            std::collections::BTreeMap::new();
        let mut notified_ids: Vec<String> = Vec::new();

        for (cid, owner, globs_json, excl_json, ttl_opt, created_at, lease_exp, ended_opt) in rows {
            if stolen_set.contains(cid.as_str()) {
                continue;
            }
            // An owner who holds the paths again has already been told about the overlap;
            // "your ended claim was claimed" would read as if they had lost them.
            if live_owners.contains(&owner) {
                continue;
            }
            let window_secs = ttl_opt.unwrap_or(default_ttl).max(1800);
            let within_ttl = if let Some(ref ended_s) = ended_opt {
                parse_ts(ended_s)
                    .map(|ts| now <= ts + Duration::seconds(window_secs))
                    .unwrap_or(true)
            } else {
                parse_ts(&lease_exp)
                    .map(|ts| now <= ts + Duration::seconds(window_secs))
                    .unwrap_or_else(|_| false)
                    || parse_ts(&created_at)
                        .map(|ts| now <= ts + Duration::seconds(window_secs))
                        .unwrap_or(false)
            };
            if !within_ttl {
                continue;
            }
            let globs: Vec<String> = serde_json::from_str(&globs_json).unwrap_or_default();
            let excl: Vec<String> = serde_json::from_str(&excl_json).unwrap_or_default();
            let overlaps = globs_overlap_with_exclusions(&globs, &excl, new_globs, &[]);
            if overlaps.is_empty() {
                continue;
            }
            notified_ids.push(cid);
            let (ended, taken) = by_owner.entry(owner).or_default();
            ended.extend(overlaps);
            taken.extend(globs_overlap_with_exclusions(new_globs, &[], &globs, &excl));
        }

        if notified_ids.is_empty() {
            return Ok(());
        }
        let now_str = fmt_ts(now);
        for cid in &notified_ids {
            self.conn.execute(
                "UPDATE claims SET takeover_notified_at = ?2 WHERE id = ?1",
                params![cid, now_str],
            )?;
        }
        let intent_note = new_intent
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|i| format!(" (their intent: {i})"))
            .unwrap_or_default();
        for (prev_owner, (ended, taken)) in by_owner {
            let ended: Vec<String> = ended.into_iter().collect();
            let taken: Vec<String> = taken.into_iter().collect();
            let _ = self.send_message(MessageSendRequest {
                from: new_holder.to_string(),
                to: vec![format!("@{prev_owner}")],
                kind: "warning".to_string(),
                body: format!(
                    "`{new_holder}` claimed [{}], which overlaps your ended claim on [{}]{intent_note}.",
                    taken.join(", "),
                    ended.join(", "),
                ),
                refs: ended,
                thread_id: None,
                reply_to: None,
                allow_secret_like: true,
                allow_unknown_recipient: true,
                ..Default::default()
            });
        }
        Ok(())
    }

    fn matching_handoffs_since(
        &self,
        since_seq: i64,
        agent_id: &str,
    ) -> Result<Vec<Handoff>, AppError> {
        let mut stmt = self.conn.prepare(
            "SELECT entity_id FROM events WHERE seq > ?1 AND type = 'handoff.created' AND actor != ?2 ORDER BY seq ASC",
        )?;
        let ids: Vec<String> = stmt
            .query_map(params![since_seq, agent_id], |row| row.get(0))?
            .collect::<Result<Vec<_>, _>>()?;
        let mut out = Vec::new();
        for hid in ids {
            if let Some(h) = self.get_handoff(&hid)? {
                let directed = h
                    .to
                    .as_deref()
                    .is_none_or(|t| t == "#all" || t == agent_id || t == format!("@{agent_id}"));
                if directed && h.status == "pending" {
                    out.push(h);
                }
            }
        }
        Ok(out)
    }

    fn has_proposal_event_since(&self, since_seq: i64) -> Result<bool, AppError> {
        let count: i64 = self.conn.query_row(
            "SELECT COUNT(*) FROM events WHERE seq > ?1 AND type LIKE 'proposal.%'",
            params![since_seq],
            |row| row.get(0),
        )?;
        Ok(count > 0)
    }
}
