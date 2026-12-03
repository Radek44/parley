pub mod brief;
pub mod cli;
pub mod config;
pub mod driver;
pub mod durable;
pub mod error;
pub mod git;
pub mod hook;
pub mod identity;
pub mod init;
pub mod mcp;
pub mod model;
pub mod registry;
pub mod security;
pub mod setup;
pub mod store;
pub mod telemetry;
pub mod util;
pub mod watch;

use crate::brief::{build_brief_with_meta, BriefRequest, BriefTelemetryMeta};
use crate::config::Config;
use crate::error::AppError;
use crate::git::{detect_git_context, GitContext};
use crate::identity::{detect_harness_from_env, normalize_harness, resolve_agent_id};
use crate::model::{
    BriefResponse, CapabilitiesReport, Event, Fact, Handoff, Message, PeerSummary, Proposal,
    ProposalVoteOutcome, Session, Task, Worker,
};
use crate::store::{
    derive_project_id, resolve_store_dir, ClaimAcquireRequest, ClaimAcquireResult,
    FactRecordRequest, HandoffCreateRequest, MessageSendRequest, ProposalCreateRequest,
    ProposalVoteRequest, Store, TaskUpsertRequest, WaitResult,
};
use serde::Serialize;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// Input specification for spawning a cross-harness worker (`parley spawn` / `parley_agent`).
#[derive(Debug, Clone, Default)]
pub struct SpawnWorkerRequest {
    pub agent_override: Option<String>,
    pub harness_override: Option<String>,
    pub target_harness: Option<String>,
    pub capability: Option<String>,
    pub workspace: Option<String>,
    pub agent_id: Option<String>,
    pub role: Option<String>,
    pub capabilities: Vec<String>,
    pub model: Option<String>,
    pub task_id: Option<String>,
    pub worktree_branch: Option<String>,
    pub permission_mode: Option<String>,
    pub prompt: String,
    pub queue: bool,
    pub wait: bool,
}

/// High-level coordination engine shared by the `parley` CLI and stdio MCP server.
pub struct Engine {
    pub project_id: String,
    pub cwd: PathBuf,
    pub git: Option<GitContext>,
    pub config: Config,
    pub store_dir: PathBuf,
    pub store: Store,
    /// When true (CLI invocations), a missing `--harness`/`--agent` is inferred from the
    /// environment and from the single active agent session in this worktree, so shell
    /// calls like `parley with-lock` act as the agent that ran them instead of spawning
    /// an `other-*` ghost session. MCP keeps this off: the client identifies itself.
    pub infer_identity: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct StatusReport {
    pub project_id: String,
    pub store_dir: String,
    pub journal_mode: String,
    pub repo_root: Option<String>,
    pub branch: Option<String>,
    pub latest_seq: i64,
    pub sessions: Vec<Session>,
    pub claims: Vec<crate::model::Claim>,
    pub tasks: Vec<Task>,
    pub facts: Vec<Fact>,
    pub proposals: Vec<Proposal>,
    pub handoffs: Vec<Handoff>,
    pub recent_messages: Vec<Message>,
    #[serde(default)]
    pub workers: Vec<Worker>,
    pub telemetry: crate::telemetry::TelemetrySummary,
}

#[derive(Debug, Clone, Serialize)]
pub struct WatchSnapshot {
    pub project_id: String,
    pub store_dir: String,
    pub repo_root: Option<String>,
    pub branch: Option<String>,
    pub latest_seq: i64,
    pub sessions: Vec<Session>,
    pub claims: Vec<crate::model::Claim>,
    pub tasks: Vec<Task>,
    pub facts: Vec<Fact>,
    pub proposals: Vec<Proposal>,
    pub handoffs: Vec<Handoff>,
    pub messages: Vec<Message>,
    pub recent_events: Vec<Event>,
    pub cursors: BTreeMap<String, i64>,
    pub dirty_files: Vec<String>,
    #[serde(default)]
    pub workers: Vec<Worker>,
    pub telemetry: crate::telemetry::TelemetrySummary,
}

#[derive(Debug, Clone, Serialize)]
pub struct DoctorReport {
    pub ok: bool,
    pub project_id: String,
    pub store_dir: String,
    pub db_path: String,
    pub journal_mode: String,
    pub git_detected: bool,
    pub repo_root: Option<String>,
    pub common_dir: Option<String>,
    pub branch: Option<String>,
    pub durable_dir_exists: bool,
    pub mcp_json_exists: bool,
    pub agents_md_managed: bool,
    pub claude_hooks_configured: bool,
}

impl Engine {
    pub fn open(cwd: &Path, store_override: Option<&Path>) -> Result<Self, AppError> {
        let cwd_abs = std::fs::canonicalize(cwd).unwrap_or_else(|_| cwd.to_path_buf());
        let git = detect_git_context(&cwd_abs);
        let repo_root = git.as_ref().map(|g| g.repo_root.as_path());
        let config = Config::load(repo_root)?;
        let project_id = derive_project_id(&config, git.as_ref(), repo_root.unwrap_or(&cwd_abs));
        let store_dir = resolve_store_dir(
            store_override,
            &cwd_abs,
            git.as_ref(),
            &config,
            &project_id,
            None,
        );
        let store = Store::open(&store_dir, config.clone())?;
        let _ = store.set_meta("project_id", &project_id);
        Ok(Self {
            project_id,
            cwd: cwd_abs,
            git,
            config,
            store_dir,
            store,
            infer_identity: false,
        })
    }

    pub fn open_for_cli(cwd: &Path, store_override: Option<&Path>) -> Result<Self, AppError> {
        let mut engine = Self::open(cwd, store_override)?;
        engine.infer_identity = true;
        Ok(engine)
    }

    pub fn repo_root(&self) -> Option<&Path> {
        self.git.as_ref().map(|g| g.repo_root.as_path())
    }

    pub fn worktree_str(&self) -> String {
        self.git
            .as_ref()
            .map(|g| g.worktree_root.to_string_lossy().into_owned())
            .unwrap_or_else(|| self.cwd.to_string_lossy().into_owned())
    }

    pub fn branch(&self) -> Option<String> {
        self.git.as_ref().and_then(|g| g.branch.clone())
    }

    pub fn resolve_agent(
        &self,
        explicit: Option<&str>,
        harness: Option<&str>,
    ) -> Result<String, AppError> {
        Ok(self.identity(explicit, harness)?.0)
    }

    fn worktree_path(&self) -> &Path {
        self.git
            .as_ref()
            .map(|g| g.worktree_root.as_path())
            .unwrap_or(&self.cwd)
    }

    /// Resolves `(agent_id, normalized_harness)` for a call. See [`Engine::infer_identity`].
    pub fn identity(
        &self,
        explicit: Option<&str>,
        harness: Option<&str>,
    ) -> Result<(String, String), AppError> {
        let explicit = explicit.map(str::trim).filter(|s| !s.is_empty());
        let env_agent = std::env::var("PARLEY_AGENT_ID")
            .ok()
            .filter(|s| !s.trim().is_empty());
        if self.infer_identity && explicit.is_none() && env_agent.is_none() && harness.is_none() {
            let detected = detect_harness_from_env();
            if let Some(sess) = self.sole_worktree_session(detected.as_deref())? {
                return Ok((sess.agent_id, sess.harness));
            }
            let h = detected.unwrap_or_else(|| normalize_harness(None));
            let id = resolve_agent_id(None, &h, self.worktree_path(), &self.store_dir)?;
            return Ok((id, h));
        }
        let h = normalize_harness(harness);
        let id = resolve_agent_id(explicit, &h, self.worktree_path(), &self.store_dir)?;
        Ok((id, h))
    }

    /// The single active agent session registered in this worktree (optionally for one
    /// harness). `other`/`human` sessions are ignored; ambiguity returns `None`.
    fn sole_worktree_session(&self, harness: Option<&str>) -> Result<Option<Session>, AppError> {
        let wt = self.worktree_str();
        let mut candidates: Vec<Session> = self
            .store
            .list_sessions(false)?
            .into_iter()
            .filter(|s| s.status == "active" && s.worktree == wt)
            .filter(|s| s.harness != "other" && s.harness != "human")
            .filter(|s| harness.is_none_or(|h| s.harness == h))
            .collect();
        if candidates.len() == 1 {
            Ok(candidates.pop())
        } else {
            Ok(None)
        }
    }

    /// Registers (or quietly renews) the caller's session on any write, so an agent
    /// that only records facts/tasks/messages is still visible to peers.
    fn touch_session(&self, agent_id: &str, harness: &str) -> Result<(), AppError> {
        let wt = self.worktree_str();
        let branch = self.branch();
        if self
            .store
            .renew_session_quiet(agent_id, &wt, branch.as_deref())?
        {
            return Ok(());
        }
        self.store.upsert_session(
            agent_id,
            harness,
            None,
            &wt,
            branch.as_deref(),
            None,
            None,
            None,
            None,
            false,
        )?;
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    pub fn brief(
        &self,
        agent_override: Option<&str>,
        harness: Option<&str>,
        model: Option<String>,
        task_id: Option<String>,
        summary: Option<String>,
        parent_agent_id: Option<String>,
        scope: Vec<String>,
        mode: String,
        since_seq: Option<i64>,
        max_tokens: Option<usize>,
        ack: bool,
    ) -> Result<BriefResponse, AppError> {
        self.brief_with_meta(
            agent_override,
            harness,
            model,
            task_id,
            summary,
            parent_agent_id,
            scope,
            mode,
            since_seq,
            max_tokens,
            ack,
        )
        .map(|(resp, _)| resp)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn brief_with_meta(
        &self,
        agent_override: Option<&str>,
        harness: Option<&str>,
        model: Option<String>,
        task_id: Option<String>,
        summary: Option<String>,
        parent_agent_id: Option<String>,
        scope: Vec<String>,
        mode: String,
        since_seq: Option<i64>,
        max_tokens: Option<usize>,
        ack: bool,
    ) -> Result<(BriefResponse, BriefTelemetryMeta), AppError> {
        let (agent_id, norm_h) = self.identity(agent_override, harness)?;
        let res = build_brief_with_meta(
            &self.store,
            &self.config,
            self.git.as_ref(),
            &self.cwd,
            BriefRequest {
                project_id: self.project_id.clone(),
                agent_id,
                harness: norm_h,
                model,
                worktree: self.worktree_str(),
                branch: self.branch(),
                task_id,
                summary,
                parent_agent_id,
                scope,
                mode,
                since_seq,
                max_tokens,
                ack,
            },
        )?;
        self.touch_registry();
        Ok(res)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn join(
        &self,
        agent_override: Option<&str>,
        harness: Option<&str>,
        model: Option<&str>,
        task_id: Option<&str>,
        summary: Option<&str>,
        parent_agent_id: Option<&str>,
        ttl_seconds: Option<i64>,
    ) -> Result<Session, AppError> {
        let (agent_id, norm_h) = self.identity(agent_override, harness)?;
        let sess = self.store.upsert_session(
            &agent_id,
            &norm_h,
            model,
            &self.worktree_str(),
            self.branch().as_deref(),
            task_id,
            summary,
            parent_agent_id,
            ttl_seconds,
            true,
        )?;
        self.touch_registry();
        Ok(sess)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn claim(
        &self,
        agent_override: Option<&str>,
        harness: Option<&str>,
        globs: Vec<String>,
        mode: String,
        intent: Option<String>,
        ttl_seconds: Option<i64>,
        force: bool,
        strict: bool,
        check_only: bool,
    ) -> Result<ClaimAcquireResult, AppError> {
        let (agent_id, norm_h) = self.identity(agent_override, harness)?;
        if !check_only {
            self.store.upsert_session(
                &agent_id,
                &norm_h,
                None,
                &self.worktree_str(),
                self.branch().as_deref(),
                None,
                None,
                None,
                None,
                false,
            )?;
        }
        let res = self.store.acquire_claim(
            ClaimAcquireRequest {
                agent_id,
                worktree: self.worktree_str(),
                globs,
                mode,
                intent,
                ttl_seconds,
                force,
                strict,
                check_only,
            },
            self.repo_root(),
        )?;
        if !check_only {
            self.touch_registry();
        }
        Ok(res)
    }

    pub fn release(
        &self,
        agent_override: Option<&str>,
        harness: Option<&str>,
        globs: Option<Vec<String>>,
        release_all: bool,
    ) -> Result<Vec<String>, AppError> {
        let (agent_id, _) = self.identity(agent_override, harness)?;
        self.store
            .release_claims(&agent_id, globs.as_deref(), release_all, self.repo_root())
    }

    #[allow(clippy::too_many_arguments)]
    pub fn upsert_task(
        &self,
        agent_override: Option<&str>,
        harness: Option<&str>,
        id: Option<String>,
        kind: Option<String>,
        title: Option<String>,
        status: Option<String>,
        owner: Option<String>,
        scope: Option<Vec<String>>,
        repro_cmd: Option<String>,
        depends_on: Option<Vec<String>>,
        acceptance: Option<String>,
        doc_refs: Option<Vec<String>>,
        durable: Option<bool>,
        allow_secret_like: bool,
    ) -> Result<Task, AppError> {
        let (agent_id, norm_h) = self.identity(agent_override, harness)?;
        self.touch_session(&agent_id, &norm_h)?;
        let task = self.store.upsert_task(
            TaskUpsertRequest {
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
                updated_by: agent_id,
                allow_secret_like,
            },
            self.repo_root(),
        )?;
        if task.durable {
            if let Some(root) = self.repo_root() {
                durable::write_durable_task(&self.store, root, &task, &self.config)?;
            }
        }
        Ok(task)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn record_fact(
        &self,
        agent_override: Option<&str>,
        harness: Option<&str>,
        key: String,
        statement: String,
        scope: Vec<String>,
        evidence: Option<crate::model::FactEvidence>,
        doc_refs: Vec<String>,
        pinned: bool,
        durable: bool,
        allow_secret_like: bool,
    ) -> Result<Fact, AppError> {
        let (agent_id, norm_h) = self.identity(agent_override, harness)?;
        self.touch_session(&agent_id, &norm_h)?;
        let fact = self.store.record_fact(
            FactRecordRequest {
                id: None,
                key,
                statement,
                scope,
                evidence,
                doc_refs,
                pinned,
                author: agent_id,
                durable,
                created_at: None,
                allow_secret_like,
            },
            self.repo_root(),
        )?;
        if durable {
            if let Some(root) = self.repo_root() {
                durable::write_durable_fact(&self.store, root, &fact, &self.config)?;
            }
        }
        Ok(fact)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn send_message(
        &self,
        agent_override: Option<&str>,
        harness: Option<&str>,
        to: Vec<String>,
        kind: String,
        body: String,
        refs: Vec<String>,
        thread_id: Option<String>,
        reply_to: Option<String>,
        allow_secret_like: bool,
    ) -> Result<Message, AppError> {
        let (agent_id, norm_h) = self.identity(agent_override, harness)?;
        self.touch_session(&agent_id, &norm_h)?;
        self.store.send_message(MessageSendRequest {
            from: agent_id,
            to,
            kind,
            body,
            refs,
            thread_id,
            reply_to,
            allow_secret_like,
        })
    }

    #[allow(clippy::too_many_arguments)]
    pub fn create_proposal(
        &self,
        agent_override: Option<&str>,
        harness: Option<&str>,
        key: Option<String>,
        title: String,
        body: String,
        scope: Vec<String>,
        doc_refs: Vec<String>,
        max_rounds: Option<u32>,
        durable: bool,
        allow_secret_like: bool,
    ) -> Result<Proposal, AppError> {
        let (agent_id, norm_h) = self.identity(agent_override, harness)?;
        self.touch_session(&agent_id, &norm_h)?;
        let prop = self.store.create_proposal(
            ProposalCreateRequest {
                id: None,
                key,
                title,
                body,
                author: agent_id,
                thread_id: None,
                scope,
                doc_refs,
                max_rounds,
                durable,
                created_at: None,
                allow_secret_like,
            },
            self.repo_root(),
        )?;
        if durable {
            if let Some(root) = self.repo_root() {
                durable::write_durable_proposal(&self.store, root, &prop, &self.config)?;
            }
        }
        Ok(prop)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn vote_proposal(
        &self,
        agent_override: Option<&str>,
        harness: Option<&str>,
        proposal_id: String,
        stance: String,
        note: Option<String>,
        escalate: bool,
        ratify: bool,
        allow_secret_like: bool,
    ) -> Result<ProposalVoteOutcome, AppError> {
        let (agent_id, norm_h) = self.identity(agent_override, harness)?;
        self.touch_session(&agent_id, &norm_h)?;
        let outcome = self.store.vote_proposal(
            ProposalVoteRequest {
                proposal_id,
                agent_id,
                stance,
                note,
                escalate,
                ratify,
                allow_secret_like,
            },
            self.repo_root(),
        )?;
        if outcome.proposal.durable {
            if let Some(root) = self.repo_root() {
                durable::write_durable_proposal(
                    &self.store,
                    root,
                    &outcome.proposal,
                    &self.config,
                )?;
                if let Some(ref f) = outcome.ratified_fact {
                    durable::write_durable_fact(&self.store, root, f, &self.config)?;
                }
            }
        }
        Ok(outcome)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn wait(
        &self,
        agent_override: Option<&str>,
        harness: Option<&str>,
        thread_id: Option<&str>,
        since_seq: Option<i64>,
        timeout_secs: u64,
        watch_globs: &[String],
        on_handoff: bool,
    ) -> Result<WaitResult, AppError> {
        let (agent_id, _) = self.identity(agent_override, harness)?;
        let seq = match since_seq {
            Some(s) => s,
            None => self.store.latest_seq()?,
        };
        let res = self.store.wait_for_activity(
            &agent_id,
            thread_id,
            seq,
            timeout_secs,
            watch_globs,
            on_handoff,
            self.repo_root(),
        )?;
        if res.woke_up && res.latest_seq > seq {
            self.store.advance_cursor(&agent_id, res.latest_seq)?;
        }
        Ok(res)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn create_handoff(
        &self,
        agent_override: Option<&str>,
        harness: Option<&str>,
        to: Option<String>,
        task_id: Option<String>,
        summary: String,
        changed_files: Vec<String>,
        verified: Vec<crate::model::VerifiedCommand>,
        remaining: Vec<String>,
        risks: Vec<String>,
        durable: bool,
        allow_secret_like: bool,
    ) -> Result<Handoff, AppError> {
        let (agent_id, norm_h) = self.identity(agent_override, harness)?;
        self.touch_session(&agent_id, &norm_h)?;
        let handoff = self.store.create_handoff(
            HandoffCreateRequest {
                id: None,
                from: agent_id,
                to,
                task_id,
                branch: self.branch(),
                summary,
                changed_files,
                verified,
                remaining,
                risks,
                durable,
                created_at: None,
                allow_secret_like,
            },
            self.repo_root(),
        )?;
        if durable {
            if let Some(root) = self.repo_root() {
                durable::write_durable_handoff(&self.store, root, &handoff, &self.config)?;
            }
        }
        Ok(handoff)
    }

    pub fn accept_handoff(
        &self,
        agent_override: Option<&str>,
        harness: Option<&str>,
        handoff_id: &str,
    ) -> Result<Handoff, AppError> {
        let (agent_id, norm_h) = self.identity(agent_override, harness)?;
        self.touch_session(&agent_id, &norm_h)?;
        let h = self.store.accept_handoff(handoff_id, &agent_id)?;
        if h.durable {
            if let Some(root) = self.repo_root() {
                durable::write_durable_handoff(&self.store, root, &h, &self.config)?;
            }
        }
        Ok(h)
    }

    pub fn dismiss_handoff(
        &self,
        agent_override: Option<&str>,
        harness: Option<&str>,
        handoff_id: &str,
    ) -> Result<Handoff, AppError> {
        let (agent_id, norm_h) = self.identity(agent_override, harness)?;
        self.touch_session(&agent_id, &norm_h)?;
        let h = self.store.dismiss_handoff(handoff_id, &agent_id)?;
        if h.durable {
            if let Some(root) = self.repo_root() {
                durable::write_durable_handoff(&self.store, root, &h, &self.config)?;
            }
        }
        Ok(h)
    }

    pub fn inbox_hint(
        &self,
        agent_override: Option<&str>,
        harness: Option<&str>,
    ) -> Result<Option<String>, AppError> {
        let (agent_id, _) = self.identity(agent_override, harness)?;
        self.store.compute_inbox_hint(&agent_id)
    }

    pub fn promote(
        &self,
        agent_override: Option<&str>,
        harness: Option<&str>,
        id: &str,
    ) -> Result<PathBuf, AppError> {
        let (agent_id, norm_h) = self.identity(agent_override, harness)?;
        self.touch_session(&agent_id, &norm_h)?;
        let root = self.repo_root().unwrap_or(&self.cwd);
        durable::promote_record(&self.store, root, id, &agent_id, &self.config)
    }

    pub fn leave(
        &self,
        agent_override: Option<&str>,
        harness: Option<&str>,
        summary: Option<&str>,
    ) -> Result<(String, usize), AppError> {
        let (agent_id, _) = self.identity(agent_override, harness)?;
        let released = self.store.leave_session(&agent_id, summary)?;
        self.touch_registry();
        Ok((agent_id, released))
    }

    pub fn touch_registry(&self) {
        let root = self
            .git
            .as_ref()
            .map(|g| g.repo_root.as_path())
            .unwrap_or(&self.cwd);
        let active_peers = self
            .store
            .list_sessions(false)
            .map(|v| v.len())
            .unwrap_or(0);
        let open_proposals = self
            .store
            .list_proposals(true)
            .map(|v| v.len())
            .unwrap_or(0);
        let open_tasks = self.store.list_tasks(false).map(|v| v.len()).unwrap_or(0);
        let latest_seq = self.store.latest_seq().unwrap_or(0);
        crate::registry::touch_registry_entry(
            None,
            crate::registry::RegistryEntry {
                project_id: self.project_id.clone(),
                repo_root: root.to_string_lossy().into_owned(),
                store_dir: self.store_dir.to_string_lossy().into_owned(),
                branch: self.branch(),
                active_peers,
                open_proposals,
                open_tasks,
                latest_seq,
                updated_at: crate::util::fmt_ts(crate::util::now_utc()),
            },
        );
    }

    pub fn record_telemetry(&self, rec: crate::telemetry::TelemetryRecord) {
        self.store.record_telemetry(&rec);
    }

    pub fn set_profile(
        &self,
        agent_override: Option<&str>,
        harness: Option<&str>,
        role: Option<&str>,
        capabilities: &[String],
    ) -> Result<(), AppError> {
        if role.is_none() && capabilities.is_empty() {
            return Ok(());
        }
        let (agent_id, _) = self.identity(agent_override, harness)?;
        self.store
            .set_session_profile(&agent_id, role, capabilities)
    }

    pub fn capabilities(&self) -> Result<CapabilitiesReport, AppError> {
        let harnesses = driver::list_harness_capabilities(&self.config);
        let sessions = self.store.list_sessions(false)?;
        let active_peers = sessions
            .into_iter()
            .map(|s| PeerSummary {
                agent_id: s.agent_id,
                harness: s.harness,
                model: s.model,
                branch: s.branch,
                task_id: s.task_id,
                parent_agent_id: s.parent_agent_id,
                role: s.role,
                capabilities: s.capabilities,
                status: s.status,
                claims: Vec::new(),
            })
            .collect();
        let workers = self.store.list_workers(false)?;
        Ok(CapabilitiesReport {
            harnesses,
            active_peers,
            workers,
        })
    }

    pub fn list_workers(&self, include_stopped: bool) -> Result<Vec<Worker>, AppError> {
        self.store.list_workers(include_stopped)
    }

    pub fn get_worker(&self, id_or_agent: &str) -> Result<Option<Worker>, AppError> {
        self.store.get_worker(id_or_agent)
    }

    fn effective_config_for_workspace(&self, workspace: &Path) -> Config {
        let mut merged = Config::load(Some(workspace)).unwrap_or_else(|_| self.config.clone());
        for (k, v) in &self.config.harnesses {
            merged
                .harnesses
                .entry(k.clone())
                .or_insert_with(|| v.clone());
        }
        merged
    }

    pub fn spawn_worker(&self, req: SpawnWorkerRequest) -> Result<Worker, AppError> {
        let (parent_id, _) = self.identity(
            req.agent_override.as_deref(),
            req.harness_override.as_deref(),
        )?;
        let base_ws = match req
            .workspace
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            Some(p) => {
                let pb = PathBuf::from(p);
                if pb.is_absolute() {
                    pb
                } else {
                    self.cwd.join(pb)
                }
            }
            None => self.repo_root().unwrap_or(&self.cwd).to_path_buf(),
        };
        if !base_ws.is_dir() {
            return Err(AppError::InvalidInput(format!(
                "worker workspace `{}` does not exist or is not a directory",
                base_ws.display()
            )));
        }
        let target_ws = if let Some(ref br) = req.worktree_branch {
            let repo_for_wt = detect_git_context(&base_ws)
                .map(|g| g.repo_root)
                .or_else(|| self.repo_root().map(Path::to_path_buf))
                .unwrap_or_else(|| base_ws.clone());
            driver::create_isolated_worktree(&repo_for_wt, br)?
        } else {
            std::fs::canonicalize(&base_ws).unwrap_or(base_ws)
        };

        let merged_cfg = self.effective_config_for_workspace(&target_ws);
        let target_harness = if let Some(h) = req
            .target_harness
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            normalize_harness(Some(h))
        } else if let Some(cap) = req
            .capability
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            driver::select_harness_for_capability(&merged_cfg, cap)?
        } else {
            return Err(AppError::InvalidInput(
                "specify `harness` or `capability` to spawn a worker".into(),
            ));
        };

        let drv = driver::resolve_driver(&merged_cfg, &target_harness);
        let worker_id = crate::util::new_ulid();
        let short_suffix: String = worker_id
            .chars()
            .rev()
            .take(4)
            .collect::<String>()
            .to_ascii_lowercase();
        let agent_id = req
            .agent_id
            .unwrap_or_else(|| format!("{target_harness}-w-{short_suffix}"));
        if self.store.get_worker(&agent_id)?.is_some() {
            return Err(AppError::InvalidInput(format!(
                "worker agent `{agent_id}` already exists; pass a unique `agent_id` or use `parley send`"
            )));
        }

        let target_git = detect_git_context(&target_ws);
        let target_branch = target_git.and_then(|g| g.branch);
        let thread_id = format!("agent-{}", worker_id.to_ascii_lowercase());
        let caps = if !req.capabilities.is_empty() {
            req.capabilities
        } else {
            drv.profile.capabilities.clone()
        };
        let is_queued = req.queue || !drv.available;

        let task_id = if let Some(tid) = req.task_id {
            Some(tid)
        } else if is_queued {
            let auto_task = self.store.upsert_task(
                TaskUpsertRequest {
                    id: Some(format!(
                        "REQ-{}",
                        &worker_id[worker_id.len().saturating_sub(6)..]
                    )),
                    kind: Some("request".to_string()),
                    title: Some(format!(
                        "Cross-harness dispatch to `{agent_id}` ({target_harness})"
                    )),
                    status: Some("open".to_string()),
                    owner: Some(agent_id.clone()),
                    scope: None,
                    repro_cmd: None,
                    depends_on: None,
                    acceptance: None,
                    doc_refs: None,
                    durable: Some(false),
                    updated_by: parent_id.clone(),
                    allow_secret_like: false,
                },
                self.repo_root(),
            )?;
            Some(auto_task.id)
        } else {
            None
        };

        let log_path = self
            .store_dir
            .join("workers")
            .join(format!("{agent_id}.log"))
            .to_string_lossy()
            .into_owned();
        let now_str = crate::util::fmt_ts(crate::util::now_utc());
        let worker = Worker {
            id: worker_id.clone(),
            agent_id: agent_id.clone(),
            harness: target_harness.clone(),
            model: req.model.or_else(|| drv.profile.default_model.clone()),
            role: req.role,
            capabilities: caps.clone(),
            parent_agent_id: parent_id.clone(),
            workspace: target_ws.to_string_lossy().into_owned(),
            branch: target_branch.clone(),
            thread_id: thread_id.clone(),
            task_id: task_id.clone(),
            native_session_id: None,
            pid: None,
            status: if is_queued {
                "queued".to_string()
            } else {
                "running".to_string()
            },
            turns: 0,
            permission_mode: req
                .permission_mode
                .or_else(|| drv.profile.default_permission_mode.clone()),
            last_prompt: Some(req.prompt.clone()),
            last_output: None,
            last_error: None,
            log_path: Some(log_path),
            created_at: now_str.clone(),
            updated_at: now_str,
        };

        // Pre-register the worker as a peer session with its parent and capabilities.
        let _ = self.store.upsert_session(
            &agent_id,
            &target_harness,
            worker.model.as_deref(),
            &worker.workspace,
            worker.branch.as_deref(),
            worker.task_id.as_deref(),
            Some("cross-harness worker"),
            Some(&parent_id),
            None,
            false,
        );
        let _ = self
            .store
            .set_session_profile(&agent_id, worker.role.as_deref(), &caps);

        let worker = self.store.create_worker(&worker)?;

        // Post initial prompt on the shared coordination thread.
        let _ = self.store.send_message(MessageSendRequest {
            from: parent_id.clone(),
            to: vec![format!("@{agent_id}")],
            kind: if is_queued {
                "question".to_string()
            } else {
                "info".to_string()
            },
            body: req.prompt.clone(),
            refs: Vec::new(),
            thread_id: Some(thread_id),
            reply_to: None,
            allow_secret_like: false,
        });
        self.touch_registry();

        if is_queued {
            return Ok(worker);
        }

        let wrapped = driver::build_worker_prompt(&worker, &req.prompt, true);
        let cfg_dir = self.repo_root().or(Some(self.cwd.as_path()));
        if req.wait {
            return self.run_worker_turn_blocking(&worker.id, &wrapped, false, cfg_dir);
        }

        let pid =
            driver::spawn_detached_runner(&self.store_dir, cfg_dir, &worker, &wrapped, false)?;
        self.store
            .update_worker_running(&worker.id, pid, &req.prompt)?;
        Ok(self.store.get_worker(&worker.id)?.unwrap_or(worker))
    }

    pub fn send_worker(
        &self,
        agent_override: Option<&str>,
        harness_override: Option<&str>,
        id_or_agent: &str,
        message: &str,
        wait: bool,
    ) -> Result<Worker, AppError> {
        let (caller_id, _) = self.identity(agent_override, harness_override)?;
        let worker = self
            .store
            .get_worker(id_or_agent)?
            .ok_or_else(|| AppError::InvalidInput(format!("worker `{id_or_agent}` not found")))?;
        if worker.status == "running" {
            return Err(AppError::InvalidInput(format!(
                "worker `{}` is currently running a turn; wait on thread `{}` or check `parley workers` first",
                worker.agent_id, worker.thread_id
            )));
        }
        if worker.status == "stopped" {
            return Err(AppError::InvalidInput(format!(
                "worker `{}` is stopped; spawn a new worker instead",
                worker.agent_id
            )));
        }

        let _ = self.store.send_message(MessageSendRequest {
            from: caller_id,
            to: vec![format!("@{}", worker.agent_id)],
            kind: "question".to_string(),
            body: message.to_string(),
            refs: Vec::new(),
            thread_id: Some(worker.thread_id.clone()),
            reply_to: None,
            allow_secret_like: false,
        });

        if worker.status == "queued" {
            return Ok(self.store.get_worker(&worker.id)?.unwrap_or(worker));
        }

        let is_resume = worker.native_session_id.is_some();
        let wrapped = driver::build_worker_prompt(&worker, message, !is_resume);
        let cfg_dir = self.repo_root().or(Some(self.cwd.as_path()));
        if wait {
            return self.run_worker_turn_blocking(&worker.id, &wrapped, is_resume, cfg_dir);
        }

        let pid =
            driver::spawn_detached_runner(&self.store_dir, cfg_dir, &worker, &wrapped, is_resume)?;
        self.store.update_worker_running(&worker.id, pid, message)?;
        Ok(self.store.get_worker(&worker.id)?.unwrap_or(worker))
    }

    pub fn stop_worker(
        &self,
        agent_override: Option<&str>,
        harness_override: Option<&str>,
        id_or_agent: &str,
    ) -> Result<Worker, AppError> {
        let _ = self.identity(agent_override, harness_override)?;
        let worker = self
            .store
            .get_worker(id_or_agent)?
            .ok_or_else(|| AppError::InvalidInput(format!("worker `{id_or_agent}` not found")))?;
        if let Some(pid) = worker.pid {
            driver::terminate_pid(pid);
        }
        let stopped = self.store.stop_worker_record(&worker.id)?;
        let _ = self
            .store
            .leave_session(&stopped.agent_id, Some("stopped by parent"));
        self.touch_registry();
        Ok(stopped)
    }

    pub fn run_worker_turn_blocking(
        &self,
        worker_id: &str,
        prompt: &str,
        is_resume: bool,
        config_dir: Option<&Path>,
    ) -> Result<Worker, AppError> {
        let worker = self
            .store
            .get_worker(worker_id)?
            .ok_or_else(|| AppError::InvalidInput(format!("worker `{worker_id}` not found")))?;
        let mut merged_cfg = self.effective_config_for_workspace(Path::new(&worker.workspace));
        if let Some(dir) = config_dir {
            if let Ok(caller_cfg) = Config::load(Some(dir)) {
                for (k, v) in caller_cfg.harnesses {
                    merged_cfg.harnesses.entry(k).or_insert(v);
                }
            }
        }
        let outcome =
            driver::execute_worker_turn(&worker, &merged_cfg, &self.store_dir, prompt, is_resume);

        let new_status = if outcome.success { "idle" } else { "failed" };
        let updated = self.store.update_worker_turn_result(
            &worker.id,
            new_status,
            outcome.native_session_id.as_deref(),
            if outcome.output.is_empty() {
                None
            } else {
                Some(outcome.output.as_str())
            },
            outcome.error.as_deref(),
            outcome.success,
        )?;

        // Renew session and post response back to parent on the worker's coordination thread.
        let _ = self.store.upsert_session(
            &updated.agent_id,
            &updated.harness,
            updated.model.as_deref(),
            &updated.workspace,
            updated.branch.as_deref(),
            updated.task_id.as_deref(),
            Some("cross-harness worker"),
            Some(&updated.parent_agent_id),
            None,
            false,
        );
        let reply_body = if outcome.success {
            outcome.output.clone()
        } else {
            format!(
                "Worker turn failed: {}",
                outcome
                    .error
                    .as_deref()
                    .unwrap_or("unknown execution error")
            )
        };
        if let Err(err) = self.store.send_message(MessageSendRequest {
            from: updated.agent_id.clone(),
            to: vec![format!("@{}", updated.parent_agent_id)],
            kind: if outcome.success {
                "info".to_string()
            } else {
                "blocker".to_string()
            },
            body: reply_body.clone(),
            refs: Vec::new(),
            thread_id: Some(updated.thread_id.clone()),
            reply_to: None,
            allow_secret_like: true,
        }) {
            eprintln!(
                "parley worker {}: send_message error: {err}",
                updated.agent_id
            );
        }
        self.record_telemetry(crate::telemetry::TelemetryRecord::simple(
            "worker",
            if is_resume {
                "worker.resume"
            } else {
                "worker.spawn"
            },
            Some(&updated.agent_id),
            Some(&updated.harness),
            crate::util::estimate_tokens(prompt),
            crate::util::estimate_tokens(&reply_body),
            if outcome.success { "ok" } else { "error" },
        ));
        self.touch_registry();
        Ok(updated)
    }

    pub fn telemetry_summary(&self, since_iso: Option<&str>) -> crate::telemetry::TelemetrySummary {
        let root = self.repo_root().map(|p| p.to_string_lossy().into_owned());
        crate::telemetry::summarize_store_read_only(
            &self.store_dir,
            Some(&self.project_id),
            root.as_deref(),
            since_iso,
            &self.config.telemetry,
        )
    }

    pub fn status(&self) -> Result<StatusReport, AppError> {
        if let Some(root) = self.repo_root() {
            let _ = durable::ingest_durable(&self.store, root);
        }
        let latest_seq = self.store.latest_seq()?;
        let since = (latest_seq - 20).max(0);
        Ok(StatusReport {
            project_id: self.project_id.clone(),
            store_dir: self.store_dir.to_string_lossy().into_owned(),
            journal_mode: self.store.journal_mode().to_string(),
            repo_root: self.repo_root().map(|p| p.to_string_lossy().into_owned()),
            branch: self.branch(),
            latest_seq,
            sessions: self.store.list_sessions(true)?,
            claims: self.store.list_claims(true)?,
            tasks: self.store.list_tasks(true)?,
            facts: self.store.list_active_facts()?,
            proposals: self.store.list_proposals(false)?,
            handoffs: self.store.list_handoffs(false)?,
            recent_messages: self.store.list_messages_since(since)?,
            workers: self.store.list_workers(true)?,
            telemetry: self.telemetry_summary(None),
        })
    }

    pub fn watch_snapshot(
        &self,
        message_limit: usize,
        event_limit: usize,
    ) -> Result<WatchSnapshot, AppError> {
        if let Some(root) = self.repo_root() {
            let _ = durable::ingest_durable(&self.store, root);
        }
        let latest_seq = self.store.latest_seq()?;
        let mut messages = self.store.list_messages_since(0)?;
        if messages.len() > message_limit {
            let keep_from = messages.len() - message_limit;
            messages = messages.split_off(keep_from);
        }
        Ok(WatchSnapshot {
            project_id: self.project_id.clone(),
            store_dir: self.store_dir.to_string_lossy().into_owned(),
            repo_root: self.repo_root().map(|p| p.to_string_lossy().into_owned()),
            branch: self.branch(),
            latest_seq,
            sessions: self.store.list_sessions(true)?,
            claims: self.store.list_claims(true)?,
            tasks: self.store.list_tasks(true)?,
            facts: self.store.list_active_facts()?,
            proposals: self.store.list_proposals(false)?,
            handoffs: self.store.list_handoffs(false)?,
            messages,
            recent_events: self.store.list_recent_events(event_limit)?,
            cursors: self.store.list_cursors()?,
            dirty_files: self
                .repo_root()
                .map(crate::git::worktree_dirty_paths)
                .unwrap_or_default(),
            workers: self.store.list_workers(false)?,
            telemetry: self.telemetry_summary(None),
        })
    }

    pub fn doctor(&self) -> DoctorReport {
        let root = self.repo_root().unwrap_or(&self.cwd);
        let durable_dir_exists = root.join(".parley").is_dir();
        let mcp_json_exists = root.join(".mcp.json").is_file();
        let agents_md_managed = std::fs::read_to_string(root.join("AGENTS.md"))
            .map(|s| s.contains("<!-- parley:start -->"))
            .unwrap_or(false);
        let claude_hooks_configured =
            std::fs::read_to_string(root.join(".claude").join("settings.json"))
                .map(|s| s.contains("parley brief"))
                .unwrap_or(false);

        DoctorReport {
            ok: self.store.db_path().is_file(),
            project_id: self.project_id.clone(),
            store_dir: self.store_dir.to_string_lossy().into_owned(),
            db_path: self.store.db_path().to_string_lossy().into_owned(),
            journal_mode: self.store.journal_mode().to_string(),
            git_detected: self.git.is_some(),
            repo_root: self.repo_root().map(|p| p.to_string_lossy().into_owned()),
            common_dir: self
                .git
                .as_ref()
                .map(|g| g.common_dir.to_string_lossy().into_owned()),
            branch: self.branch(),
            durable_dir_exists,
            mcp_json_exists,
            agents_md_managed,
            claude_hooks_configured,
        }
    }
}
