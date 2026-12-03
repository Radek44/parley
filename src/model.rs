use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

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
    pub role: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub capabilities: Vec<String>,
    /// `"active"` | `"stale"` | `"expired"` | `"left"`
    pub status: String,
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
    /// `"exclusive"` | `"shared"`
    pub mode: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub intent: Option<String>,
    /// `"active"` | `"stale"` | `"expired"` | `"released"` | `"stolen"`
    pub status: String,
    pub created_at: String,
    pub lease_expires_at: String,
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
    pub updated_at: String,
    pub updated_by: String,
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
    pub created_at: String,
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
    pub created_at: String,
    pub updated_at: String,
}

/// Verification record attached to a `Handoff`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct VerifiedCommand {
    pub command: String,
    pub exit_code: i32,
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
    /// `"pending"` | `"accepted"` | `"superseded"`
    pub status: String,
    pub durable: bool,
    pub created_at: String,
    pub accepted_by: Option<String>,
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
    /// `"unclaimed_dirty"` | `"foreign_dirty"` | `"claim_without_changes"` | `"stale_evidence"` | `"protected_path"`
    pub kind: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub worktree: Option<String>,
    #[serde(default)]
    pub paths: Vec<String>,
    pub total_count: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ClaimSummary {
    pub globs: Vec<String>,
    pub mode: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub intent: Option<String>,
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub capabilities: Vec<String>,
    pub status: String,
    pub claims: Vec<ClaimSummary>,
}

/// Managed cross-harness worker session (`workers` table).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Worker {
    pub id: String,
    pub agent_id: String,
    pub harness: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub capabilities: Vec<String>,
    pub parent_agent_id: String,
    pub workspace: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    pub thread_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub native_session_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pid: Option<u32>,
    /// `"running"` | `"idle"` | `"queued"` | `"completed"` | `"failed"` | `"stopped"`
    pub status: String,
    pub turns: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub permission_mode: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_prompt: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_output: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub log_path: Option<String>,
    pub created_at: String,
    pub updated_at: String,
}

/// Availability and specialization profile for one harness on this host.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HarnessCapabilityInfo {
    pub harness: String,
    pub available: bool,
    /// `"cli"` | `"custom"` | `"queued"`
    pub mode: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bin_path: Option<String>,
    #[serde(default)]
    pub capabilities: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notes: Option<String>,
}

/// Capabilities and active workforce summary (`parley capabilities` / `parley_agent(action: "capabilities")`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CapabilitiesReport {
    pub harnesses: Vec<HarnessCapabilityInfo>,
    pub active_peers: Vec<PeerSummary>,
    pub workers: Vec<Worker>,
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
    pub estimated_tokens: usize,
    pub truncated: bool,
    pub omitted: BTreeMap<String, usize>,
    pub conflicts: Vec<Conflict>,
    #[serde(default)]
    pub pinned_facts: Vec<BriefFact>,
    #[serde(default)]
    pub open_proposals: Vec<BriefProposal>,
    pub peers: Vec<PeerSummary>,
    pub unread_messages: Vec<BriefMessage>,
    pub pending_handoffs: Vec<BriefHandoff>,
    #[serde(default)]
    pub incoming_requests: Vec<BriefTask>,
    pub tasks: Vec<BriefTask>,
    pub facts: Vec<BriefFact>,
    #[serde(default)]
    pub relevant_docs: Vec<DocRef>,
    pub reality_warnings: Vec<RealityWarning>,
}
