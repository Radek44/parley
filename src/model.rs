use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

fn is_zero(n: &usize) -> bool {
    *n == 0
}

fn default_true() -> bool {
    true
}

fn is_true(v: &bool) -> bool {
    *v
}

/// Scoped pointer to a shared reference document (`[[docs]]` in `.parley/config.toml`).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct DocRef {
    pub path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub section: Option<String>,
    pub summary: String,
    #[serde(default)]
    pub scope: Vec<String>,
}

/// Immutable event log row (`events` table).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Event {
    pub seq: i64,
    pub id: String,
    pub ts: String,
    pub actor: String,
    #[serde(rename = "type")]
    pub event_type: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub entity_id: Option<String>,
    pub payload: serde_json::Value,
}

/// Active or recently active agent session (`sessions` table).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Session {
    pub agent_id: String,
    pub harness: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    pub worktree: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub task_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_agent_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub build_id: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub observer: bool,
    /// `"active"` | `"stale"` | `"expired"` | `"left"` | `"stopped"` | `"blocked"`
    pub status: String,
    #[serde(default = "default_true", skip_serializing_if = "is_true")]
    pub returning: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stop_reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stopped_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub replaces_agent_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blocked_reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blocked_since: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    pub joined_at: String,
    pub last_seen_at: String,
    pub lease_expires_at: String,
}

/// Soft or guarded claim over paths, globs, `lane:<slug>`, or `resource:<slug>`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Claim {
    pub id: String,
    pub agent_id: String,
    pub worktree: String,
    pub globs: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub exclusions: Vec<String>,
    /// `"exclusive"` | `"shared"`
    pub mode: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub capacity: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub intent: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub held_by: Option<String>,
    /// `"active"` | `"stale"` | `"expired"` | `"released"` | `"stolen"`
    pub status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ttl_seconds: Option<i64>,
    pub created_at: String,
    pub lease_expires_at: String,
}

/// Polite release request asking an active claim owner to vacate part or all of a claim.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ClaimReleaseRequest {
    pub id: String,
    pub claim_id: String,
    pub requester: String,
    pub owner: String,
    pub globs: Vec<String>,
    pub reason: String,
    /// `"pending"` | `"accepted"` | `"declined"` | `"promoted"`
    pub status: String,
    pub timeout_seconds: i64,
    pub created_at: String,
    pub expires_at: String,
}

/// Shared unit of work or cross-lane change request (`tasks` table).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Task {
    pub id: String,
    /// `"task"` | `"request"`
    pub kind: String,
    pub title: String,
    /// `"open"` | `"in_progress"` | `"blocked"` | `"review"` | `"done"` | `"cancelled"`
    pub status: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub owner: Option<String>,
    #[serde(default)]
    pub scope: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub repro_cmd: Option<String>,
    #[serde(default)]
    pub depends_on: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub acceptance: Option<String>,
    #[serde(default)]
    pub doc_refs: Vec<String>,
    pub durable: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub durable_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub head: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ci: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub review: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub reviewers: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub writer: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub observed_at: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub owner_only: bool,
    pub updated_at: String,
    pub updated_by: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub active_holds: Vec<Hold>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TaskNote {
    pub id: String,
    pub task_id: String,
    pub author: String,
    pub body: String,
    pub seq: i64,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BoardEntry {
    pub task: Task,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub unattended: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner_status: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub latest_note: Option<TaskNote>,
    pub age_seconds: i64,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub active_holds: Vec<Hold>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BoardColumn {
    pub status: String,
    pub entries: Vec<BoardEntry>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BoardReport {
    pub project_id: String,
    pub total_open: usize,
    pub unattended_count: usize,
    pub counts: BTreeMap<String, usize>,
    pub columns: Vec<BoardColumn>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_cursor: Option<i64>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub has_more: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub total_matched: Option<usize>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BriefBoardSummary {
    pub total_open: usize,
    pub unattended_count: usize,
    pub counts: BTreeMap<String, usize>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub changed_since_cursor: Vec<BriefTask>,
}

/// External action receipt or planned intent recorded by `parley act` / `parley_act`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ActionRecord {
    pub id: String,
    pub seq: i64,
    pub kind: String,
    pub target: String,
    pub actor: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sha: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub claim_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub by_request: Option<String>,
    /// `"planned"` or `"recorded"`
    pub status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub planned_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub completed_at: Option<String>,
    pub created_at: String,
}

/// Outcome of recording or planning an external action.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ActionRecordResult {
    pub action: ActionRecord,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub closed_planned_ids: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TaskSyncItem {
    pub id: String,
    pub url: String,
    pub status: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub head: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub base: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ci: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub review: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub reviewers: Vec<String>,
    pub observed_at: String,
    pub updated: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TaskSyncReport {
    pub source: String,
    pub dry_run: bool,
    pub synced: usize,
    pub items: Vec<TaskSyncItem>,
}

/// Evidence attached to a keyed `Fact`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct FactEvidence {
    /// `"commit"` | `"test"` | `"build"` | `"inspection"` | `"decision"`
    pub kind: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub commit: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub passed: Option<bool>,
}

/// Keyed, supersedable truth, architectural decision, or pinned invariant (`facts` table).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Fact {
    pub id: String,
    pub key: String,
    pub statement: String,
    #[serde(default)]
    pub scope: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub evidence: Option<FactEvidence>,
    #[serde(default)]
    pub doc_refs: Vec<String>,
    pub pinned: bool,
    pub author: String,
    pub supersedes_id: Option<String>,
    pub superseded_by: Option<String>,
    pub durable: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub durable_path: Option<String>,
    pub created_at: String,
}

/// Targeted, optionally threaded asynchronous message (`messages` table).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Message {
    pub seq: i64,
    pub id: String,
    pub from: String,
    pub to: Vec<String>,
    /// `"info"` | `"question"` | `"warning"` | `"request"` | `"blocker"`
    pub kind: String,
    pub body: String,
    #[serde(default)]
    pub refs: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub thread_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reply_to: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub corrects: Vec<i64>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub retracts: Vec<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub corrected_by: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retracted_by: Option<i64>,
    pub created_at: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
}

/// Individual peer vote on a `Proposal`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ProposalVote {
    pub agent_id: String,
    /// `"agree"` | `"counter"` | `"object"`
    pub stance: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    pub ts: String,
}

/// Structured multi-agent consensus proposal (`proposals` table).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Proposal {
    pub id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
    pub title: String,
    pub body: String,
    pub author: String,
    pub thread_id: String,
    #[serde(default)]
    pub scope: Vec<String>,
    #[serde(default)]
    pub doc_refs: Vec<String>,
    #[serde(default)]
    pub votes: Vec<ProposalVote>,
    pub round: u32,
    pub max_rounds: u32,
    /// `"open"` | `"ratified"` | `"needs_human"` | `"withdrawn"`
    pub status: String,
    pub durable: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub durable_path: Option<String>,
    pub created_at: String,
    pub updated_at: String,
}

/// Verification record attached to a `Handoff`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct VerifiedCommand {
    pub command: String,
    /// `None` when the sender did not report one; never assume a pass.
    #[serde(default)]
    pub exit_code: Option<i32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub commit: Option<String>,
}

/// Structured baton-pass across sessions, models, or harnesses (`handoffs` table).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Handoff {
    pub id: String,
    pub from: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub to: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub task_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    pub summary: String,
    #[serde(default)]
    pub changed_files: Vec<String>,
    #[serde(default)]
    pub verified: Vec<VerifiedCommand>,
    #[serde(default)]
    pub remaining: Vec<String>,
    #[serde(default)]
    pub risks: Vec<String>,
    /// `"pending"` | `"accepted"` | `"superseded"` | `"expired"`
    pub status: String,
    pub durable: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub durable_path: Option<String>,
    pub created_at: String,
    pub accepted_by: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dismissed_by: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
}

/// Claim overlap warning or strict conflict record.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Conflict {
    pub claim_id: String,
    pub owner: String,
    pub owner_status: String,
    pub mode: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    pub worktree: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub intent: Option<String>,
    pub overlapping_globs: Vec<String>,
}

/// Git reality or protected-path warning.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RealityWarning {
    /// `"unclaimed_dirty"` | `"foreign_dirty"` | `"claim_without_changes"` | `"stale_evidence"` | `"stale_cursor"` | `"protected_path"` | `"config_warning"`
    pub kind: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub worktree: Option<String>,
    #[serde(default)]
    pub paths: Vec<String>,
    pub total_count: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

/// FIFO waiting-queue entry for a counted `resource:<slug>` pool.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ResourceQueueEntry {
    pub id: String,
    pub resource: String,
    pub agent_id: String,
    pub capacity: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub intent: Option<String>,
    /// `"waiting"` | `"granted"` | `"cancelled"` | `"lapsed"`
    pub status: String,
    pub created_at: String,
}

/// Active holder entry on a cross-project shared resource pool (no unrelated project internals).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SharedResourceHolder {
    pub claim_id: String,
    pub project_id: String,
    pub agent_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub intent: Option<String>,
    pub lease_expires_at: String,
}

/// Minimal holder/queue summary for one configured `[shared_resources."resource:<name>"]` pool.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SharedResourceSummary {
    pub resource: String,
    pub capacity: u32,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub holders: Vec<SharedResourceHolder>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub queue: Vec<ResourceQueueEntry>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ClaimSummary {
    pub globs: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub exclusions: Vec<String>,
    pub mode: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub capacity: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub intent: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub held_by: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PeerSummary {
    pub agent_id: String,
    pub harness: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub task_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_agent_id: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub observer: bool,
    pub status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blocked_reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blocked_since: Option<String>,
    pub claims: Vec<ClaimSummary>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BriefMessage {
    pub seq: i64,
    pub from: String,
    pub to: Vec<String>,
    pub kind: String,
    pub body: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub thread_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reply_to: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub corrects: Vec<i64>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub retracts: Vec<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub corrected_by: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retracted_by: Option<i64>,
    /// Set on an unread question or request that is still open, so a brief carries it
    /// once (under unread messages) instead of repeating it under open questions.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub awaits_reply: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BriefHandoff {
    pub id: String,
    pub from: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub task_id: Option<String>,
    pub summary: String,
    pub remaining: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BriefTask {
    pub id: String,
    pub kind: String,
    pub title: String,
    pub status: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub owner: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub scope: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub repro_cmd: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ci: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub review: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub writer: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub observed_at: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub owner_only: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub latest_note: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub unattended: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BriefFact {
    pub key: String,
    pub statement: String,
    #[serde(default)]
    pub pinned: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub doc_refs: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub evidence: Option<FactEvidence>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BriefProposal {
    pub id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
    pub title: String,
    pub status: String,
    pub round: u32,
    pub max_rounds: u32,
    pub author: String,
    pub thread_id: String,
    pub votes_summary: String,
    /// Proposal text, present only while the caller has not voted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub body: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProposalVoteOutcome {
    pub proposal: Proposal,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ratified_fact: Option<Fact>,
    pub quorum_reached: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hint: Option<String>,
}

/// Token-budgeted projection returned by `parley_brief` and `parley brief --format json`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BriefResponse {
    pub project_id: String,
    pub agent_id: String,
    pub mode: String,
    pub cursor: i64,
    pub next_cursor: i64,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub unread_remaining: usize,
    pub estimated_tokens: usize,
    pub truncated: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub no_change: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub observer: bool,
    pub omitted: BTreeMap<String, usize>,
    pub conflicts: Vec<Conflict>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub release_requests: Vec<ClaimReleaseRequest>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub resource_queues: Vec<ResourceQueueEntry>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub shared_resources: Vec<SharedResourceSummary>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub holds: Vec<Hold>,
    #[serde(default)]
    pub pinned_facts: Vec<BriefFact>,
    /// Pinned invariants left out of a delta brief because this session already has them.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub pinned_unchanged: usize,
    #[serde(default)]
    pub open_proposals: Vec<BriefProposal>,
    pub peers: Vec<PeerSummary>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub stopped_peers: Vec<StoppedPeerSummary>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub orphaned_handoffs: Vec<OrphanHandoffSummary>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub orphaned_requests: Vec<OrphanRequestSummary>,
    pub unread_messages: Vec<BriefMessage>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub open_questions: Vec<BriefMessage>,
    pub pending_handoffs: Vec<BriefHandoff>,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub other_pending_handoffs: usize,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub superseded_handoffs_for_me: usize,
    #[serde(default)]
    pub incoming_requests: Vec<BriefTask>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub board_summary: Option<BriefBoardSummary>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub recent_actions: Vec<ActionRecord>,
    pub tasks: Vec<BriefTask>,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub done_tasks_count: usize,
    pub facts: Vec<BriefFact>,
    #[serde(default)]
    pub relevant_docs: Vec<DocRef>,
    pub reality_warnings: Vec<RealityWarning>,
}

/// Per-item outcome entry inside a [`BatchWriteReport`].
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BatchItemResult {
    pub index: usize,
    pub ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Aggregate report returned by batch task and fact writes.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BatchWriteReport {
    pub results: Vec<BatchItemResult>,
    pub succeeded: usize,
    pub failed: usize,
}

/// Active or recently seen long-lived MCP server process (`mcp_servers` table).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct McpServerRecord {
    pub pid: u32,
    pub transport: String,
    pub build_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sweep_version: Option<u32>,
    pub started_at: String,
    pub last_seen_at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_agent_id: Option<String>,
    #[serde(default)]
    pub up_to_date: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StoppedPeerSummary {
    pub agent_id: String,
    pub stopped_at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    pub age: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OrphanHandoffSummary {
    pub id: String,
    pub from: String,
    pub to: String,
    pub recipient_status: String,
    pub summary: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OrphanRequestSummary {
    pub seq: i64,
    pub from: String,
    pub to: Vec<String>,
    pub recipient_status: String,
    pub body_preview: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thread_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReplaceResult {
    pub old_agent_id: String,
    pub new_agent_id: String,
    pub reassigned_tasks: usize,
    pub reassigned_handoffs: usize,
}

/// Durable session-independent hold ("do not act") on a lane, task, PR, or scope.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Hold {
    pub id: String,
    pub target: String,
    pub holder: String,
    pub reason: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub until_at: Option<String>,
    /// `"active"` | `"cleared"` | `"expired"`
    pub status: String,
    pub created_at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cleared_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cleared_by: Option<String>,
    #[serde(default)]
    pub age: String,
}

/// Advisory surfaced on check/acquire when a recently expired claim was held by an external runner/writer.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExternalWriterAdvisory {
    pub claim_id: String,
    pub agent_id: String,
    pub held_by: String,
    pub overlapping_globs: Vec<String>,
    pub expired_at: String,
    pub message: String,
}
