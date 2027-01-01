use crate::brief::format_brief_markdown;
use crate::error::AppError;
use crate::init::{run_init, InitOptions};
use crate::mcp::{run_mcp_http_server, run_mcp_server};
use crate::model::{FactEvidence, VerifiedCommand};
use crate::setup::{run_global_doctor, run_setup, GlobalDoctorReport, SetupOptions};
use crate::{DoctorReport, Engine, StatusReport, UpgradeOptions, UpgradeReport};
use clap::{Args, Parser, Subcommand, ValueEnum};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum OutputFormat {
    Md,
    Json,
}

#[derive(Debug, Parser)]
#[command(
    name = "parley",
    version = env!("PARLEY_BUILD_VERSION"),
    about = "Parley: local-first coordination CLI and stdio MCP server for independent AI coding agents"
)]
pub struct Cli {
    /// Output format (`md` or `json`)
    #[arg(long, global = true, value_enum, default_value_t = OutputFormat::Md)]
    pub format: OutputFormat,

    /// Explicit agent ID override (defaults to PARLEY_AGENT_ID or derived worktree+harness ID)
    #[arg(long, global = true)]
    pub agent: Option<String>,

    /// Explicit store directory override (defaults to PARLEY_DIR or git-common-dir/parley)
    #[arg(long, global = true)]
    pub store: Option<PathBuf>,

    /// Harness identifier (`claude-code`, `codex`, `antigravity`, `cursor`, `gemini-cli`, `other`)
    #[arg(long, global = true)]
    pub harness: Option<String>,

    #[command(subcommand)]
    pub command: Commands,
}

#[derive(Debug, Subcommand)]
pub enum Commands {
    /// Install parley globally into installed agent harnesses (Antigravity, Codex, Claude Code, Cursor)
    Setup(SetupArgs),

    /// Bootstrap workspace integration files, live store, and optional durable/hooks/skill setup
    Init(InitArgs),

    /// Mark this repo parley-enabled so MCP clients auto-join on startup (all worktrees)
    Enable,

    /// Opt this repo out of MCP auto-join without removing any files or state
    Disable,

    /// Join/renew session and print bounded situational brief
    Brief(BriefArgs),

    /// Explicitly register or renew session lease
    Join(JoinArgs),

    /// Print resolved agent identity (`--export` prints shell env vars)
    Whoami(WhoamiArgs),

    /// Acquire, renew, or check file/glob, lane:<slug>, or resource:<slug> claims
    Claim(ClaimArgs),

    /// Release active claims
    Release(ReleaseArgs),

    /// Manage shared tasks and cross-lane change requests
    Task(TaskArgs),

    /// Record or supersede a keyed fact, decision, or pinned Tier-1 invariant
    Fact(FactArgs),

    /// Send a targeted or threaded async message (@agent, #topic, #all)
    Msg(MsgArgs),

    /// Open, vote on, ratify, or escalate consensus proposals
    Propose(ProposeArgs),

    /// Block briefly until a peer replies in a thread or sends a message
    Wait(WaitArgs),

    /// Create, accept, or list structured handoffs
    Handoff(HandoffArgs),

    /// Promote a live fact, task, handoff, or proposal into durable .parley/ Markdown
    Promote(PromoteArgs),

    /// Compact task board grouped by status with PR state, latest notes, and unattended flags
    Board(BoardArgs),

    /// Record or list external action receipts and planned intents (commits, pushes, PR edits/merges)
    Act(ActArgs),

    /// Place, release, or list durable session-independent holds ("do not act") on lanes, tasks, or PRs
    Hold(HoldArgs),

    /// End session cleanly and release active claims
    Leave(LeaveArgs),

    /// Mark session away between turns or while waiting on a human, preserving claims across TTL
    Pause(PauseArgs),

    /// Full diagnostic view of sessions, claims, tasks, facts, proposals, and messages
    Status(StatusArgs),

    /// Live terminal UI (or one-shot snapshot) to monitor peers, decisions, conversations, and tasks
    Watch(WatchArgs),

    /// Run a command while exclusively holding one or more claims, releasing on exit
    WithLock(WithLockArgs),

    /// Check store, SQLite journal mode, git discovery, and harness integration
    Doctor(DoctorArgs),

    /// Check session builds against the installed binary and optionally broadcast an upgrade notice
    Upgrade(UpgradeArgs),

    /// Show Parley token spend and positive coordination impact (`--all` across repos)
    Stats(StatsArgs),

    /// Discover Parley-coordinated repositories nearby and across the machine registry
    Discover(DiscoverArgs),

    /// Run silent-when-solo harness lifecycle hooks
    Hook(HookArgs),

    /// Start synchronous JSON-RPC 2.0 stdio MCP server
    Mcp(McpArgs),

    /// Read coordination events without initializing, joining, or mutating store state
    Log(LogArgs),

    /// Structured acknowledgement of message seq numbers (closes tracked open questions/requests)
    Ack(AckArgs),

    /// Ingest file-based updates from a directory (for file-only/sandboxed agents) into attributed Parley messages
    Ingest(IngestArgs),
}

#[derive(Debug, Args)]
pub struct IngestArgs {
    /// Directory containing `.md`, `.txt`, `.json`, or `.log` notes to ingest
    pub dir: PathBuf,
    /// Recipients (`@agent`, `#topic`, `#all`); defaults to frontmatter `to` or `#all`
    #[arg(long)]
    pub to: Vec<String>,
    /// Message kind (`info`, `question`, `warning`, `request`, `blocker`, `intent`)
    #[arg(long)]
    pub kind: Option<String>,
    /// Explicit sender attribution override (otherwise frontmatter `from`/`author`, filename prefix `<agent>-*`, or caller ID)
    #[arg(long)]
    pub sender: Option<String>,
    /// Optional thread ID to post messages into
    #[arg(long)]
    pub thread: Option<String>,
    /// Truncate ingested file bodies past this byte cap
    #[arg(long, default_value_t = 8192)]
    pub max_bytes: usize,
    /// Poll continuously for new/updated files until interrupted
    #[arg(long)]
    pub watch: bool,
    /// Polling interval in milliseconds when `--watch` is enabled
    #[arg(long, default_value_t = 1000)]
    pub interval_ms: u64,
    /// Allow messages that match secret-like patterns
    #[arg(long)]
    pub allow_secret_like: bool,
}

#[derive(Debug, Args)]
pub struct AckArgs {
    /// One or more message seq numbers to acknowledge
    #[arg(required = true)]
    pub seqs: Vec<i64>,
}

#[derive(Debug, Args)]
pub struct LogArgs {
    /// Return events with seq strictly greater than this value
    #[arg(long, default_value_t = 0)]
    pub since: i64,
    /// Maximum number of events to return (0 for unlimited)
    #[arg(long, default_value_t = 100)]
    pub limit: usize,
    /// Filter by event type (exact or trailing `*` prefix, e.g. `message.*`)
    #[arg(long = "type")]
    pub event_type: Option<String>,
}

#[derive(Debug, Args)]
pub struct UpgradeArgs {
    /// Post direct `@agent` and `#all` upgrade warnings naming outdated live/running peers
    #[arg(long)]
    pub notify: bool,
    /// Preview planned `--notify` recipients without writing messages
    #[arg(long)]
    pub dry_run: bool,
    /// Confirm sending direct warnings when more than 5 recipients would be notified
    #[arg(long)]
    pub yes: bool,
    /// Cap the number of direct upgrade notification recipients
    #[arg(long)]
    pub limit: Option<usize>,
    /// Include `left`/`expired` sessions and MCP servers seen within this window (`24h`, `7d`, `all`, or RFC3339)
    #[arg(long, default_value = "24h")]
    pub since: String,
}

#[derive(Debug, Args)]
pub struct McpArgs {
    /// Disable automatic in-place re-exec when the on-disk `parley` binary changes
    #[arg(long)]
    pub no_auto_upgrade: bool,
    /// Serve JSON-RPC 2.0 MCP over HTTP instead of stdio (e.g. `127.0.0.1:8787` or `127.0.0.1:0`)
    #[arg(long)]
    pub http: Option<String>,
    /// Optional Bearer auth token for `--http` (required for non-loopback binds)
    #[arg(long, env = "PARLEY_MCP_TOKEN", hide_env_values = true)]
    pub auth_token: Option<String>,
}

#[derive(Debug, Args)]
pub struct StatsArgs {
    /// Aggregate telemetry across all discovered Parley-coordinated repositories
    #[arg(long)]
    pub all: bool,
    /// Time window filter (e.g. 24h, 7d, 30m, all, or RFC3339 timestamp)
    #[arg(long)]
    pub since: Option<String>,
    /// Override HOME directory for registry lookup (for testing)
    #[arg(long)]
    pub home: Option<PathBuf>,
}

#[derive(Debug, Args)]
pub struct DiscoverArgs {
    /// Root directory to search (defaults to current working directory)
    pub path: Option<PathBuf>,
    /// Include all repositories recorded in ~/.parley/registry.json
    #[arg(long)]
    pub all: bool,
    /// Override HOME directory for registry lookup (for testing)
    #[arg(long)]
    pub home: Option<PathBuf>,
}

#[derive(Debug, Args)]
pub struct HookArgs {
    #[command(subcommand)]
    pub sub: HookSubcommand,
}

#[derive(Debug, Subcommand)]
pub enum HookSubcommand {
    /// Silent-when-solo SessionStart hook (prints brief without advancing cursor unless `--ack`)
    SessionStart {
        /// Advance the agent read cursor during SessionStart brief
        #[arg(long)]
        ack: bool,
        /// explicitly skip advancing the cursor (default)
        #[arg(long)]
        no_ack: bool,
    },
    /// Silent-when-solo PreToolUse hook checking conflicting active claims
    PreEdit {
        /// Optional file path being edited (otherwise parsed from stdin JSON tool_input)
        #[arg(long)]
        file: Option<String>,
        /// Exit non-zero when blocked by another peer's exclusive claim
        #[arg(long)]
        block: bool,
    },
    /// Check for `git commit`: compares the staged files with the claims of other agents. Exits 3 on a conflict in strict mode
    PreCommit,
    /// Silent-when-solo PreToolUse hook for shell/MCP calls surfacing unread intents and new peer claims
    PreTool,
    /// Silent-when-solo Stop hook checking unread peer messages or pending handoffs
    Stop,
    /// Silent-when-solo SessionEnd hook leaving the session and releasing claims
    SessionEnd,
    /// Silent-when-solo Notification hook marking the session blocked on a human prompt
    Notification {
        /// Notification type (e.g. `permission_prompt`, `idle_prompt`)
        #[arg(long = "type")]
        notification_type: Option<String>,
        /// Explicit blocked reason (otherwise extracted from stdin JSON payload)
        #[arg(long)]
        reason: Option<String>,
    },
}

#[derive(Debug, Args)]
pub struct SetupArgs {
    /// Configure Claude Code (~/.claude.json + ~/.claude/skills/parley)
    #[arg(long)]
    pub claude: bool,
    /// Configure Codex (~/.codex/config.toml + ~/.agents/skills/parley)
    #[arg(long)]
    pub codex: bool,
    /// Configure Antigravity (~/.gemini/config/mcp_config.json + skill)
    #[arg(long)]
    pub antigravity: bool,
    /// Configure Cursor (~/.cursor/mcp.json)
    #[arg(long)]
    pub cursor: bool,
    /// Preview changes without writing files
    #[arg(long)]
    pub dry_run: bool,
    /// Remove global parley MCP and skill entries
    #[arg(long)]
    pub uninstall: bool,
    /// Do not copy binary to ~/.local/bin/parley
    #[arg(long)]
    pub no_install_bin: bool,
    /// Override HOME directory (for testing)
    #[arg(long)]
    pub home: Option<PathBuf>,
    /// Override binary path written into MCP configs
    #[arg(long)]
    pub bin_path: Option<PathBuf>,
    /// Do not install global always-on micro-rules
    #[arg(long)]
    pub no_global_rules: bool,
    /// Do not configure global silent-when-solo Claude Code hooks
    #[arg(long)]
    pub no_global_hooks: bool,
    /// Only install or update missing Claude Code hook entries without changing binary, MCP, skill, or rules
    #[arg(long)]
    pub hooks_only: bool,
}

#[derive(Debug, Args)]
pub struct DoctorArgs {
    /// Inspect global harness installation (~/.local/bin/parley, Antigravity, Codex, Claude, Cursor)
    #[arg(long)]
    pub global: bool,
    /// Override HOME directory (used with --global)
    #[arg(long)]
    pub home: Option<PathBuf>,
}

#[derive(Debug, Args)]
pub struct InitArgs {
    /// Show what would change without writing anything
    #[arg(long)]
    pub dry_run: bool,
    /// Also create `.parley/` with its settings file and folders for records that are committed
    #[arg(long)]
    pub durable: bool,
    /// Also add the Claude Code hooks to the repository's `.claude/settings.json`, and a git pre-commit check
    #[arg(long)]
    pub hooks: bool,
    /// With `--hooks`, for strict claims: what Claude Code does with an edit when parley is missing or crashes. Stays as it is if not given
    #[arg(
        long,
        value_enum,
        value_name = "WHAT",
        requires = "hooks",
        conflicts_with = "uninstall"
    )]
    pub on_hook_failure: Option<crate::claude_hooks::OnFailure>,
    /// Also write the parley skill to `.agents/skills/parley/SKILL.md`
    #[arg(long)]
    pub skill: bool,
    /// Remove what `init` added. Records in `.parley/` stay
    #[arg(long)]
    pub uninstall: bool,
    /// With `--uninstall`, also delete `.parley/` and the live store
    #[arg(long)]
    pub purge: bool,
}

#[derive(Debug, Args)]
pub struct BriefArgs {
    /// `full`, or `delta` for what changed since the last brief
    #[arg(long, default_value = "full")]
    pub mode: String,
    /// Start from this sequence number instead of the last one read
    #[arg(long)]
    pub since_seq: Option<i64>,
    /// Approximate size limit in tokens (default: 900 for full, 300 for delta)
    #[arg(long)]
    pub max_tokens: Option<usize>,
    /// Paths you work on, to pick matching facts and documents (repeatable)
    #[arg(long)]
    pub scope: Vec<String>,
    #[arg(long)]
    pub model: Option<String>,
    #[arg(long)]
    pub task: Option<String>,
    /// What you are working on, shown to the others
    #[arg(long)]
    pub summary: Option<String>,
    #[arg(long = "parent")]
    pub parent_agent_id: Option<String>,
    /// Advance read cursor (default: true)
    #[arg(long, conflicts_with = "no_ack")]
    pub ack: bool,
    /// Do not advance read cursor
    #[arg(long)]
    pub no_ack: bool,
    /// Replace a prior stopped/expired agent id and take over its open tasks and pending handoffs
    #[arg(long)]
    pub replaces: Option<String>,
    /// Skip the secret scan for this command
    #[arg(long)]
    pub allow_secret_like: bool,
}

#[derive(Debug, Args)]
pub struct JoinArgs {
    #[arg(long)]
    pub model: Option<String>,
    #[arg(long)]
    pub task: Option<String>,
    #[arg(long)]
    pub summary: Option<String>,
    #[arg(long = "parent")]
    pub parent_agent_id: Option<String>,
    #[arg(long)]
    pub ttl: Option<i64>,
    /// Join as a read-only observer (cannot acquire claims)
    #[arg(long)]
    pub observer: bool,
    /// Replace a prior stopped/expired agent id and take over its open tasks and pending handoffs
    #[arg(long)]
    pub replaces: Option<String>,
    /// Skip the secret scan for this command
    #[arg(long)]
    pub allow_secret_like: bool,
}

#[derive(Debug, Args)]
pub struct WhoamiArgs {
    /// Emit `export PARLEY_AGENT_ID=...` and `export PARLEY_HARNESS=...` for `eval`
    #[arg(long)]
    pub export: bool,
}

#[derive(Debug, Args)]
pub struct ClaimArgs {
    /// What to claim: paths or quoted patterns such as "src/auth/**", `lane:<name>`, `resource:<name>` or `action:<name>`
    pub globs: Vec<String>,
    /// `exclusive` or `shared`
    #[arg(long, default_value = "exclusive")]
    pub mode: String,
    /// Pool capacity N for `resource:<slug>` claims (up to N holders at once). Others are queued (exit code 5), and a free slot is held for the first of them for 5 minutes
    #[arg(long)]
    pub capacity: Option<u32>,
    /// What you plan to do, shown to the others
    #[arg(long)]
    pub intent: Option<String>,
    /// Seconds until the claim runs out unless it is renewed (default: 1200)
    #[arg(long)]
    pub ttl: Option<i64>,
    /// Take over from another agent. Needs `--reason`
    #[arg(long)]
    pub force: bool,
    /// Required justification when `--force` overrides an active peer claim, or reason for `--request-release` / `--decline-release`
    #[arg(long)]
    pub reason: Option<String>,
    /// Refuse the claim if it overlaps with one of another agent, or if the pool is full (exit code 3), instead of warning or queueing
    #[arg(long)]
    pub strict: bool,
    /// Only check for overlaps and claim nothing. Exits 0 on an overlap unless strict mode is on
    #[arg(long, alias = "check")]
    pub check_only: bool,
    /// Record an external runner/writer holding this claim (preserved across normal `parley leave`)
    #[arg(long = "held-by")]
    pub held_by: Option<String>,
    /// Politely ask the owner of `<CLAIM_ID>` to release matching `globs` (or the whole claim)
    #[arg(long = "request-release")]
    pub request_release: Option<String>,
    /// Voluntarily carve out `globs` from one of your own active claims by adding exclusions
    #[arg(long = "release-part")]
    pub release_part: Option<String>,
    /// Accept a pending release request ID and carve out its requested globs
    #[arg(long = "accept-release")]
    pub accept_release: Option<String>,
    /// Decline a pending release request ID
    #[arg(long = "decline-release")]
    pub decline_release: Option<String>,
    /// Escalation timeout in seconds for `--request-release` (auto-promotes only if owner goes stale/expired/left)
    #[arg(long)]
    pub timeout: Option<i64>,
    /// List active claims instead of acquiring a claim
    #[arg(long)]
    pub list: bool,
    /// When used with `--list`, filter to claims held by the calling agent
    #[arg(long)]
    pub mine: bool,
    /// Override an active durable hold on a target (holder is notified)
    #[arg(long)]
    pub override_hold: bool,
    /// Acknowledge and clear recently expired external-writer advisories overlapping these globs
    #[arg(long = "ack-expired", alias = "ack-expired-writer")]
    pub ack_expired: bool,
    /// Skip the secret scan for this command
    #[arg(long)]
    pub allow_secret_like: bool,
}

#[derive(Debug, Args)]
pub struct ReleaseArgs {
    /// Targets or claim ids to release. A claim on more than the target stays, without that part
    pub globs: Vec<String>,
    /// Release every claim you hold
    #[arg(long)]
    pub all: bool,
}

#[derive(Debug, Args)]
pub struct TaskArgs {
    #[command(subcommand)]
    pub sub: TaskSubcommand,
}

#[derive(Debug, Subcommand)]
pub enum TaskSubcommand {
    Add {
        /// Short id such as `T-1` (default: a generated one)
        #[arg(long)]
        id: Option<String>,
        /// `task`, or `request` for something you need from others
        #[arg(long, default_value = "task")]
        kind: String,
        /// What is to be done
        #[arg(long)]
        title: String,
        /// `open`, `in_progress`, `review`, `blocked`, `done` or `cancelled`
        #[arg(long, default_value = "open")]
        status: String,
        /// Agent who does it
        #[arg(long)]
        owner: Option<String>,
        #[arg(long)]
        scope: Vec<String>,
        #[arg(long)]
        repro_cmd: Option<String>,
        /// Id of a task that has to come first (repeatable)
        #[arg(long)]
        depends_on: Vec<String>,
        #[arg(long)]
        acceptance: Option<String>,
        #[arg(long)]
        doc_ref: Vec<String>,
        /// Also write it to `.parley/tasks/`, to be committed
        #[arg(long)]
        durable: bool,
        #[arg(long)]
        url: Option<String>,
        #[arg(long)]
        head: Option<String>,
        #[arg(long)]
        base: Option<String>,
        #[arg(long)]
        ci: Option<String>,
        #[arg(long)]
        review: Option<String>,
        #[arg(long = "reviewer")]
        reviewers: Vec<String>,
        #[arg(long)]
        writer: Option<String>,
        #[arg(long)]
        observed_at: Option<String>,
        #[arg(long)]
        owner_only: bool,
        #[arg(long)]
        allow_secret_like: bool,
        /// Optional initial progress note (if status=blocked, also creates a durable hold with this note)
        #[arg(long)]
        note: Option<String>,
    },
    Update {
        id: String,
        #[arg(long)]
        kind: Option<String>,
        #[arg(long)]
        title: Option<String>,
        #[arg(long)]
        status: Option<String>,
        #[arg(long)]
        owner: Option<String>,
        #[arg(long)]
        scope: Vec<String>,
        #[arg(long)]
        repro_cmd: Option<String>,
        #[arg(long)]
        depends_on: Vec<String>,
        #[arg(long)]
        acceptance: Option<String>,
        #[arg(long)]
        doc_ref: Vec<String>,
        #[arg(long)]
        durable: bool,
        #[arg(long)]
        url: Option<String>,
        #[arg(long)]
        head: Option<String>,
        #[arg(long)]
        base: Option<String>,
        #[arg(long)]
        ci: Option<String>,
        #[arg(long)]
        review: Option<String>,
        #[arg(long = "reviewer")]
        reviewers: Vec<String>,
        #[arg(long)]
        writer: Option<String>,
        #[arg(long)]
        observed_at: Option<String>,
        #[arg(long)]
        owner_only: Option<bool>,
        #[arg(long)]
        allow_secret_like: bool,
        /// Optional progress note (if status=blocked, also creates a durable hold with this note)
        #[arg(long)]
        note: Option<String>,
    },
    List {
        #[arg(long)]
        all: bool,
        #[arg(long)]
        owner: Option<String>,
        #[arg(long)]
        status: Option<String>,
        #[arg(long)]
        updated_since: Option<String>,
        #[arg(long)]
        compact: bool,
        #[arg(long, default_value_t = 25)]
        limit: usize,
    },
    /// Save tasks from a JSONL file (or `-` for stdin). A line with an invalid value is counted as failed and the others are saved
    Upsert {
        #[arg(long)]
        file: std::path::PathBuf,
    },
    /// Sync external PR/CI/review metadata onto tasks from supported trackers (opt-in)
    Sync {
        /// Sync PR state, branches, CI status, and reviews via GitHub CLI (`gh`)
        #[arg(long)]
        github: bool,
        /// Restrict sync to a single task ID
        #[arg(long)]
        id: Option<String>,
        /// Preview sync updates without writing to the store
        #[arg(long)]
        dry_run: bool,
    },
    /// Append an audit-trailed progress note to a task
    Note {
        id: String,
        #[arg(required = true)]
        body: Vec<String>,
        #[arg(long)]
        allow_secret_like: bool,
    },
}

#[derive(Debug, Args)]
pub struct FactArgs {
    /// Name of the fact, such as `auth.ttl`. Recording the same name again replaces it
    pub key: Option<String>,
    /// The fact itself
    pub statement: Option<String>,
    /// Record facts from a JSONL file (or `-` for stdin). A line with an invalid value is counted as failed and the others are saved
    #[arg(long)]
    pub file: Option<std::path::PathBuf>,
    /// Paths the fact is about (repeatable)
    #[arg(long)]
    pub scope: Vec<String>,
    #[arg(long)]
    pub evidence_kind: Option<String>,
    #[arg(long)]
    pub evidence_cmd: Option<String>,
    #[arg(long)]
    pub commit: Option<String>,
    #[arg(long)]
    pub passed: Option<bool>,
    #[arg(long = "doc-ref")]
    pub doc_refs: Vec<String>,
    /// Show the fact in every full brief
    #[arg(long)]
    pub pinned: bool,
    /// Also write it to `.parley/decisions/`, to be committed
    #[arg(long)]
    pub durable: bool,
    #[arg(long)]
    pub allow_secret_like: bool,
}

#[derive(Debug, Args)]
pub struct MsgArgs {
    /// The text. Names at its start, such as `@bob`, choose who gets it
    pub body: Vec<String>,
    /// Who gets it: `@agent`, `#topic` or `#all` (repeatable)
    #[arg(long = "to")]
    pub to: Vec<String>,
    /// `info`, `question`, `warning`, `request`, `blocker` or `intent`
    #[arg(long, default_value = "info")]
    pub kind: String,
    #[arg(long = "ref")]
    pub refs: Vec<String>,
    /// Name of the conversation it belongs to
    #[arg(long)]
    pub thread: Option<String>,
    /// Message number or id that it replies to
    #[arg(long)]
    pub reply_to: Option<String>,
    /// Mark a question or request seq/id as answered (sets reply_to and closes tracking)
    #[arg(long)]
    pub answers: Option<String>,
    /// Mark this message as correcting an earlier message id/seq sent by you (repeatable)
    #[arg(long = "corrects")]
    pub corrects: Vec<String>,
    /// Mark an earlier message id/seq sent by you as retracted/ignored (repeatable)
    #[arg(long = "retracts")]
    pub retracts: Vec<String>,
    #[arg(long)]
    pub allow_secret_like: bool,
    /// Allow targeting an agent id that has not joined this store yet
    #[arg(long)]
    pub allow_unknown_recipient: bool,
}

#[derive(Debug, Args)]
pub struct ProposeArgs {
    #[command(subcommand)]
    pub sub: ProposeSubcommand,
}

#[derive(Debug, Subcommand)]
pub enum ProposeSubcommand {
    Create {
        /// Name of the fact that the proposal becomes when it is ratified
        #[arg(long)]
        key: Option<String>,
        /// The decision in one line
        #[arg(long)]
        title: String,
        /// The full text
        #[arg(long)]
        body: String,
        #[arg(long)]
        scope: Vec<String>,
        #[arg(long = "doc-ref")]
        doc_refs: Vec<String>,
        #[arg(long)]
        max_rounds: Option<u32>,
        #[arg(long)]
        durable: bool,
        #[arg(long)]
        allow_secret_like: bool,
    },
    Vote {
        id: String,
        /// `agree`, `counter` or `object`
        #[arg(long)]
        stance: String,
        /// Reason for the vote
        #[arg(long)]
        note: Option<String>,
        /// Ask a person to decide
        #[arg(long)]
        escalate: bool,
        /// Settle the proposal and record it as a fact. Needs the agreement of an agent other
        /// than its author and no objection; a person (`--agent human`) can always do it
        #[arg(long)]
        ratify: bool,
        #[arg(long)]
        allow_secret_like: bool,
    },
    List {
        #[arg(long)]
        all: bool,
    },
}

#[derive(Debug, Args)]
pub struct WaitArgs {
    /// Wait for messages in this conversation
    #[arg(long)]
    pub thread: Option<String>,
    /// Also return messages after this sequence number that are already there
    #[arg(long)]
    pub since_seq: Option<i64>,
    /// Longest wait in seconds
    #[arg(long, default_value_t = 30)]
    pub timeout: u64,
    /// Also wake up when a claim on this target is released (repeatable)
    #[arg(long = "watch-glob")]
    pub watch_globs: Vec<String>,
    /// Also wake up when a handoff arrives
    #[arg(long)]
    pub on_handoff: bool,
}

#[derive(Debug, Args)]
pub struct HandoffArgs {
    #[command(subcommand)]
    pub sub: HandoffSubcommand,
}

#[derive(Debug, Subcommand)]
pub enum HandoffSubcommand {
    Create {
        /// Agent who should take over (default: anyone)
        #[arg(long)]
        to: Option<String>,
        /// Id of the task it belongs to
        #[arg(long)]
        task: Option<String>,
        /// What was done
        #[arg(long)]
        summary: String,
        /// File that was changed (repeatable)
        #[arg(long = "changed-file")]
        changed_files: Vec<String>,
        /// Command that was run to check the work (repeatable). parley records it and does not run it
        #[arg(long = "verified-cmd")]
        verified_cmds: Vec<String>,
        /// Exit code of the `--verified-cmd` commands; stored as not reported when left out
        #[arg(long, requires = "verified_cmds")]
        verified_exit: Option<i32>,
        #[arg(long)]
        commit: Option<String>,
        /// What is still to do (repeatable)
        #[arg(long)]
        remaining: Vec<String>,
        /// What to look out for (repeatable)
        #[arg(long)]
        risk: Vec<String>,
        /// Also write it to `.parley/handoffs/`, to be committed
        #[arg(long)]
        durable: bool,
        #[arg(long)]
        supersedes: Option<String>,
        #[arg(long)]
        allow_secret_like: bool,
        /// Allow targeting an agent id that has not joined this store yet
        #[arg(long)]
        allow_unknown_recipient: bool,
    },
    Amend {
        id: String,
        #[arg(long)]
        to: Option<String>,
        #[arg(long)]
        task: Option<String>,
        #[arg(long)]
        summary: Option<String>,
        #[arg(long = "changed-file")]
        changed_files: Vec<String>,
        #[arg(long = "verified-cmd")]
        verified_cmds: Vec<String>,
        /// Exit code of the `--verified-cmd` commands; stored as not reported when left out
        #[arg(long, requires = "verified_cmds")]
        verified_exit: Option<i32>,
        #[arg(long)]
        commit: Option<String>,
        #[arg(long)]
        remaining: Vec<String>,
        #[arg(long)]
        risk: Vec<String>,
        #[arg(long)]
        durable: bool,
        #[arg(long)]
        allow_secret_like: bool,
        /// Allow targeting an agent id that has not joined this store yet
        #[arg(long)]
        allow_unknown_recipient: bool,
    },
    Accept {
        id: String,
        /// Take over a handoff that is addressed to another agent
        #[arg(long, requires = "reason")]
        force: bool,
        /// Why you take it over; the sender and the addressee get to read it
        #[arg(long)]
        reason: Option<String>,
    },
    Dismiss {
        id: String,
    },
    List {
        #[arg(long)]
        all: bool,
    },
}

#[derive(Debug, Args)]
pub struct WithLockArgs {
    /// Claim target(s) to acquire exclusively (e.g. resource:node-test, resource:git-commit)
    #[arg(required = true)]
    pub targets: Vec<String>,
    /// Text recorded on the lock and shown to the others (default: the command line, without what looks like a key)
    #[arg(long)]
    pub intent: Option<String>,
    /// Skip the secret scan for this command
    #[arg(long)]
    pub allow_secret_like: bool,
    /// Command and arguments to run after `--`
    #[arg(last = true, required = true)]
    pub command: Vec<String>,
}

#[derive(Debug, Args)]
pub struct PromoteArgs {
    pub id: String,
}

#[derive(Debug, Args)]
pub struct BoardArgs {
    /// Filter board to tasks owned by the calling agent
    #[arg(long)]
    pub mine: bool,
    /// Filter board to tasks owned by a specific agent
    #[arg(long)]
    pub owner: Option<String>,
    /// Show only tasks updated or noted after this sequence number
    #[arg(long)]
    pub since: Option<i64>,
    /// With `--since`, also include open tasks whose owner's unattended status transitioned (left, expired, or returned)
    #[arg(long = "include-unattended-changes")]
    pub include_unattended_changes: bool,
    /// Maximum changed rows to return per incremental page (lossless on tied sequence numbers)
    #[arg(long)]
    pub limit: Option<usize>,
    /// Include completed (`done` / `cancelled`) tasks
    #[arg(long)]
    pub all: bool,
    /// Write rendered Markdown board to a generated tracker file
    #[arg(long)]
    pub out: Option<PathBuf>,
}

#[derive(Debug, Args)]
pub struct LeaveArgs {
    #[arg(long)]
    pub summary: Option<String>,
    /// Keep active claims alive when leaving (for remote writers or multi-turn continuations)
    #[arg(long)]
    pub keep_claims: bool,
    /// Mark this session as permanently stopped (not returning) instead of a turn-end leave
    #[arg(long = "final")]
    pub final_stop: bool,
    /// Explicitly declare whether this agent is returning (`false` is equivalent to `--final`)
    #[arg(long)]
    pub returning: Option<bool>,
    /// Reason recorded when stopping permanently (e.g. `budget stop`)
    #[arg(long)]
    pub reason: Option<String>,
    /// Task ID to update and/or note as part of leaving
    #[arg(long)]
    pub task: Option<String>,
    /// New status to set on `--task` before leaving (`open`, `in_progress`, `review`, `blocked`, `done`)
    #[arg(long)]
    pub status: Option<String>,
    /// Progress note to append to `--task` before leaving
    #[arg(long)]
    pub note: Option<String>,
    /// Skip the secret scan for this command
    #[arg(long)]
    pub allow_secret_like: bool,
}

#[derive(Debug, Args)]
pub struct PauseArgs {
    /// Optional reason recorded on the `away` session
    #[arg(long)]
    pub reason: Option<String>,
}

#[derive(Debug, Args)]
pub struct ActArgs {
    /// Action kind (e.g. commit, push, pr-create, pr-merge, pr-edit, branch-delete)
    pub kind: Option<String>,
    /// External target identifier or URL (e.g. branch:main, pr:38, https://github.com/...)
    pub target: Option<String>,
    /// Commit SHA associated with the action
    #[arg(long)]
    pub sha: Option<String>,
    /// Claim ID covering this work
    #[arg(long)]
    pub claim: Option<String>,
    /// Brief context or explanation note
    #[arg(long)]
    pub note: Option<String>,
    /// Requesting peer or human (e.g. @coord)
    #[arg(long)]
    pub by_request: Option<String>,
    /// Record a planned intent before performing the action (auto-closed on completion)
    #[arg(long)]
    pub planned: bool,
    /// List recent external action receipts instead of recording a new one
    #[arg(long)]
    pub list: bool,
    /// Maximum actions to show when listing
    #[arg(long, default_value_t = 20)]
    pub limit: usize,
    #[arg(long)]
    pub allow_secret_like: bool,
    /// Override an active durable hold on this target (holder is notified)
    #[arg(long)]
    pub override_hold: bool,
}

#[derive(Debug, Args)]
pub struct HoldArgs {
    /// Hold target (`lane:<slug>`, task id, `pr:<n>`, PR URL, or repo path), or hold ID/target when using `--release` or `--list`
    pub target: Option<String>,
    /// Reason explaining why agents must not act on this target
    #[arg(long)]
    pub reason: Option<String>,
    /// Optional expiry timestamp (RFC3339) or relative duration (`30m`, `4h`, `2d`)
    #[arg(long, conflicts_with = "until_cleared")]
    pub until: Option<String>,
    /// Keep hold active until explicitly cleared (default)
    #[arg(long = "until-cleared")]
    pub until_cleared: bool,
    /// Clear/release an active hold by hold ID or target
    #[arg(long)]
    pub release: Option<String>,
    /// List active holds
    #[arg(long)]
    pub list: bool,
    /// Include cleared and expired holds when listing
    #[arg(long)]
    pub all: bool,
    #[arg(long)]
    pub allow_secret_like: bool,
}

#[derive(Debug, Args)]
pub struct StatusArgs {
    /// Mark the caller's session as `blocked` with a reason (keeps claims alive)
    #[arg(long)]
    pub blocked: Option<String>,
    /// Clear the caller's `blocked` status back to `active`
    #[arg(long)]
    pub unblocked: bool,
    /// Filter recent_actions in status output to a specific target or PR/URL
    #[arg(long)]
    pub target: Option<String>,
}

#[derive(Debug, Args)]
pub struct WatchArgs {
    /// Refresh interval in milliseconds for live TUI mode
    #[arg(long, default_value_t = 500)]
    pub interval: u64,
    /// Print a single snapshot and exit without entering the terminal UI
    #[arg(long)]
    pub once: bool,
    /// Monitor all discovered Parley-coordinated repositories across the machine registry
    #[arg(long)]
    pub all: bool,
}

pub fn execute(cli: Cli, cwd: &Path) -> Result<String, AppError> {
    match cli.command {
        Commands::Setup(args) => {
            let report = run_setup(&SetupOptions {
                claude: args.claude,
                codex: args.codex,
                antigravity: args.antigravity,
                cursor: args.cursor,
                dry_run: args.dry_run,
                uninstall: args.uninstall,
                no_install_bin: args.no_install_bin,
                no_global_rules: args.no_global_rules,
                no_global_hooks: args.no_global_hooks,
                hooks_only: args.hooks_only,
                home_override: args.home,
                bin_path_override: args.bin_path,
            })?;
            return format_output(cli.format, &report, || {
                let mut s = format!(
                    "parley setup{} (bin: {}, targets: {})\n",
                    if report.uninstall { " uninstall" } else { "" },
                    report.bin_path,
                    report.targets.join(", ")
                );
                if report.actions.is_empty() {
                    s.push_str("- already up to date\n");
                } else {
                    for a in &report.actions {
                        s.push_str(&format!("- {a}\n"));
                    }
                }
                s
            });
        }
        Commands::Doctor(ref args) if args.global => {
            let report = run_global_doctor(args.home.as_deref())?;
            return format_output(cli.format, &report, || format_global_doctor_md(&report));
        }
        Commands::Enable | Commands::Disable => {
            let git = crate::git::detect_git_context(cwd);
            let enable = matches!(cli.command, Commands::Enable);
            let report = crate::init::set_enabled(cwd, git.as_ref(), cli.store.as_deref(), enable)?;
            return format_output(cli.format, &report, || {
                format!(
                    "parley {} for this repository ({}; store: {})\n",
                    if report.enabled {
                        "enabled"
                    } else {
                        "disabled"
                    },
                    report.reason,
                    report.store_dir
                )
            });
        }
        Commands::Init(args) => {
            let git = crate::git::detect_git_context(cwd);
            let report = run_init(
                cwd,
                git.as_ref(),
                cli.store.as_deref(),
                &InitOptions {
                    dry_run: args.dry_run,
                    durable: args.durable,
                    hooks: args.hooks,
                    on_hook_failure: args.on_hook_failure,
                    skill: args.skill,
                    uninstall: args.uninstall,
                    purge: args.purge,
                },
            )?;
            return format_output(cli.format, &report, || {
                let mut s = format!(
                    "parley {} (store: {})\n",
                    if report.uninstall {
                        "uninstall"
                    } else {
                        "init"
                    },
                    report.store_dir
                );
                for a in &report.actions {
                    s.push_str(&format!("- {a}\n"));
                }
                s
            });
        }
        Commands::Stats(ref args) if args.all => {
            let since_iso = crate::telemetry::parse_since_window(args.since.as_deref())?;
            let cfg = crate::config::Config::load(cwd, None).unwrap_or_default();
            let report = crate::telemetry::summarize_all_projects(
                cwd,
                args.home.as_deref(),
                args.since.as_deref(),
                since_iso.as_deref(),
                &cfg.telemetry,
            );
            return format_output(cli.format, &report, || {
                crate::telemetry::format_multi_stats_md(&report)
            });
        }
        Commands::Discover(args) => {
            let target = args.path.as_deref().unwrap_or(cwd);
            let projects =
                crate::registry::discover_projects(target, args.home.as_deref(), args.all);
            return format_output(cli.format, &projects, || {
                crate::registry::format_discovered_md(target, &projects)
            });
        }
        Commands::Hook(args) => {
            let store = cli.store.as_deref();
            let agent = cli.agent.as_deref();
            let harness = cli.harness.as_deref();
            let starting = matches!(args.sub, HookSubcommand::SessionStart { .. });
            let committing = matches!(args.sub, HookSubcommand::PreCommit);
            let result = match args.sub {
                HookSubcommand::SessionStart { ack, no_ack } => {
                    let do_ack = ack && !no_ack;
                    let input = crate::hook::HookInput::from_stdin_if_sent();
                    crate::hook::run_hook_session_start(cwd, store, agent, harness, do_ack, &input)
                }
                HookSubcommand::PreCommit => {
                    crate::hook::run_hook_pre_commit(cwd, store, agent, harness)
                }
                HookSubcommand::PreEdit { file, block } => {
                    // An explicit `--file` is a manual call: leave stdin alone.
                    let input = if file.is_some() {
                        crate::hook::HookInput::default()
                    } else {
                        crate::hook::HookInput::from_stdin()
                    };
                    crate::hook::run_hook_pre_edit(
                        cwd,
                        store,
                        agent,
                        harness,
                        file.as_deref(),
                        block,
                        &input,
                    )
                }
                HookSubcommand::PreTool => {
                    let input = crate::hook::HookInput::from_stdin();
                    crate::hook::run_hook_pre_tool(cwd, store, agent, harness, &input)
                }
                HookSubcommand::Stop => {
                    let input = crate::hook::HookInput::from_stdin();
                    crate::hook::run_hook_stop(cwd, store, agent, harness, &input)
                }
                HookSubcommand::SessionEnd => {
                    crate::hook::run_hook_session_end(cwd, store, agent, harness)
                }
                HookSubcommand::Notification {
                    notification_type,
                    reason,
                } => crate::hook::run_hook_notification(
                    cwd,
                    store,
                    agent,
                    harness,
                    notification_type.as_deref(),
                    reason.as_deref(),
                ),
            };
            // A hook that can't do its job must not stop the agent's. Only strict mode may:
            // on a conflict, and when an edit can't be checked.
            return match result {
                Err(err)
                    if !matches!(
                        err,
                        AppError::StrictConflict { .. } | AppError::EditNotChecked(_)
                    ) =>
                {
                    let what = if committing {
                        "parley: claim check"
                    } else {
                        "parley hook"
                    };
                    eprintln!("{what} skipped: {err}");
                    Ok(if starting {
                        "_parley warning: hooks are skipped here because of an error. \
                         Run `parley status` to see it._\n"
                            .to_string()
                    } else {
                        String::new()
                    })
                }
                other => other,
            };
        }
        Commands::Watch(ref args) if args.all => {
            if args.once {
                let projects = crate::registry::discover_projects(cwd, None, true);
                return format_output(cli.format, &projects, || {
                    crate::registry::format_discovered_md(cwd, &projects)
                });
            }
            crate::watch::run_watch_all_tui(cwd, args.interval)?;
            return Ok(String::new());
        }
        Commands::Mcp(args) => {
            crate::mcp::set_json_results_default(cli.format == OutputFormat::Json);
            if let Some(bind_addr) = args.http.as_deref() {
                run_mcp_http_server(
                    bind_addr,
                    cwd,
                    cli.store.as_deref(),
                    cli.agent.as_deref(),
                    cli.harness.as_deref(),
                    args.auth_token.as_deref(),
                )?;
            } else {
                run_mcp_server(
                    cwd,
                    cli.store.as_deref(),
                    cli.agent.as_deref(),
                    cli.harness.as_deref(),
                    !args.no_auto_upgrade,
                )?;
            }
            return Ok(String::new());
        }
        Commands::Log(args) => {
            let cwd_abs = std::fs::canonicalize(cwd).unwrap_or_else(|_| cwd.to_path_buf());
            let git = crate::git::detect_git_context(&cwd_abs);
            let root = git.as_ref().map_or(cwd_abs.as_path(), |g| &g.repo_root);
            let config = crate::config::Config::load(root, git.as_ref())?;
            let store_dir = crate::store::resolve_existing_store_dir(
                cli.store.as_deref(),
                &cwd_abs,
                git.as_ref(),
                &config,
                None,
            );
            let events = match store_dir {
                Some(ref sd) => crate::store::Store::read_events_since_read_only(
                    sd,
                    args.since,
                    args.limit,
                    args.event_type.as_deref(),
                )
                // SQLite can need to write even for reading, so say it if that is the cause.
                .map_err(|err| crate::store::require_writable(sd).err().unwrap_or(err))?,
                None => Vec::new(),
            };
            return format_output(cli.format, &events, || {
                if events.is_empty() {
                    return "No events.\n".to_string();
                }
                let mut out = String::new();
                for ev in &events {
                    let ent = ev
                        .entity_id
                        .as_deref()
                        .map(|id| format!(" ({id})"))
                        .unwrap_or_default();
                    let payload = if ev.payload.is_null() {
                        String::new()
                    } else {
                        format!(": {}", ev.payload)
                    };
                    out.push_str(&format!(
                        "- seq {} [{}] `{}` by `{}`{}{}\n",
                        ev.seq, ev.ts, ev.event_type, ev.actor, ent, payload
                    ));
                }
                out
            });
        }
        _ => {}
    }

    let engine = match Engine::open_for_cli(cwd, cli.store.as_deref()) {
        Err(ref err @ AppError::StoreUnwritable { ref dir, .. })
            if matches!(cli.command, Commands::Doctor(_)) =>
        {
            let report = DoctorReport::for_unusable_store(cwd, dir, err);
            let out = format_output(cli.format, &report, || format_doctor_md(&report))?;
            print!("{out}");
            return Err(AppError::ChildExit(err.exit_code()));
        }
        opened => opened?,
    };
    for warning in &engine.config.warnings {
        eprintln!("warning: {warning}");
    }
    let agent = cli.agent.as_deref();
    let harness = cli.harness.as_deref();

    match cli.command {
        Commands::Brief(args) => {
            let ack = !args.no_ack || args.ack;
            let (agent_id, norm_h) = engine.identity(agent, harness)?;
            let mode_used = args.mode.clone();
            let (resp, meta) = engine.brief_with_meta(
                agent,
                harness,
                args.model,
                args.task,
                args.summary,
                args.parent_agent_id,
                args.scope,
                args.mode,
                args.since_seq,
                args.max_tokens,
                ack,
                args.replaces,
                args.allow_secret_like,
            )?;
            let rendered = format_output(cli.format, &resp, || format_brief_markdown(&resp))?;
            engine.record_telemetry(crate::telemetry::TelemetryRecord::from_brief(
                "cli",
                "cli.brief",
                &agent_id,
                &norm_h,
                &mode_used,
                0,
                crate::util::estimate_tokens(&rendered),
                &meta,
            ));
            Ok(rendered)
        }
        Commands::Join(args) => {
            let mut sess = engine.join(
                agent,
                harness,
                args.model.as_deref(),
                args.task.as_deref(),
                args.summary.as_deref(),
                args.parent_agent_id.as_deref(),
                args.ttl,
                args.observer,
                args.allow_secret_like,
            )?;
            let replace_res = if let Some(ref old) = args.replaces {
                let res = engine.replace_agent(agent, harness, old)?;
                if let Some(updated) = engine.store.get_session(&sess.agent_id)? {
                    sess = updated;
                }
                Some(res)
            } else {
                None
            };
            let rendered = format_output(cli.format, &sess, || {
                let obs_note = if sess.observer { " [observer]" } else { "" };
                let rep_note = replace_res
                    .as_ref()
                    .map(|r| {
                        format!(
                            "; replaces `{}` (reassigned {} task(s), {} pending handoff(s))",
                            r.old_agent_id, r.reassigned_tasks, r.reassigned_handoffs
                        )
                    })
                    .unwrap_or_default();
                format!(
                    "Joined session `{}`{obs_note} (harness: {}, branch: {}, lease_expires_at: {}{rep_note})\n",
                    sess.agent_id,
                    sess.harness,
                    sess.branch.as_deref().unwrap_or("-"),
                    sess.lease_expires_at
                )
            })?;
            record_cli_simple(&engine, agent, harness, "cli.join", &rendered, "ok", &[]);
            Ok(rendered)
        }
        Commands::Whoami(args) => {
            let (agent_id, norm_harness) = engine.identity(agent, harness)?;
            if args.export {
                Ok(format!(
                    "export PARLEY_AGENT_ID={}\nexport PARLEY_HARNESS={}\n",
                    shell_single_quote(&agent_id),
                    shell_single_quote(&norm_harness),
                ))
            } else {
                let payload = serde_json::json!({
                    "agent_id": agent_id,
                    "harness": norm_harness,
                    "project_id": engine.project_id,
                    "worktree": engine.worktree_str(),
                    "repo_root": engine.repo_root().map(|p| p.to_string_lossy().into_owned()),
                });
                format_output(cli.format, &payload, || {
                    format!(
                        "Agent: `{agent_id}`\nHarness: `{norm_harness}`\nWorktree: `{}`\nProject: `{}`\n",
                        engine.worktree_str(),
                        engine.project_id,
                    )
                })
            }
        }
        Commands::Claim(args) => {
            if args.list {
                let mut claims = engine.list_active_claims()?;
                if args.mine {
                    let (aid, _) = engine.identity(agent, harness)?;
                    claims.retain(|c| c.agent_id == aid);
                }
                let payload = serde_json::json!({ "claims": claims });
                let rendered = format_output(cli.format, &payload, || {
                    if claims.is_empty() {
                        return "No active claims.\n".to_string();
                    }
                    let mut out = format!("## Active Claims ({})\n", claims.len());
                    for c in &claims {
                        let excl = if c.exclusions.is_empty() {
                            String::new()
                        } else {
                            format!(" excl=[{}]", c.exclusions.join(","))
                        };
                        let intent = c
                            .intent
                            .as_deref()
                            .map(|i| format!(" — {i}"))
                            .unwrap_or_default();
                        out.push_str(&format!(
                            "- `{}` [{}] `{}` by `{}`{excl} (expires `{}`){intent}\n",
                            c.id,
                            c.mode,
                            c.globs.join(", "),
                            c.agent_id,
                            c.lease_expires_at
                        ));
                    }
                    out
                })?;
                return Ok(rendered);
            }
            if let Some(claim_id) = args.request_release {
                let reason = args.reason.as_deref().ok_or_else(|| {
                    AppError::InvalidInput(
                        "`--request-release` requires `--reason \"<why>\"`".into(),
                    )
                })?;
                let req = engine.request_claim_release(
                    agent,
                    harness,
                    &claim_id,
                    args.globs,
                    reason,
                    args.timeout,
                )?;
                let rendered = format_output(cli.format, &req, || {
                    format!(
                        "Release request `{}` sent to `{}` for claim `{}` [{}] (expires: {})\n",
                        req.id,
                        req.owner,
                        req.claim_id,
                        req.globs.join(", "),
                        req.expires_at
                    )
                })?;
                record_cli_simple(
                    &engine,
                    agent,
                    harness,
                    "cli.claim_request_release",
                    &rendered,
                    "ok",
                    &[],
                );
                return Ok(rendered);
            }
            if let Some(claim_id) = args.release_part {
                let claim = engine.release_claim_part(agent, harness, &claim_id, args.globs)?;
                let rendered = format_output(cli.format, &claim, || {
                    let excl = if claim.exclusions.is_empty() {
                        String::new()
                    } else {
                        format!(", exclusions=[{}]", claim.exclusions.join(", "))
                    };
                    format!(
                        "Claim `{}` status=`{}` globs=[{}]{}\n",
                        claim.id,
                        claim.status,
                        claim.globs.join(", "),
                        excl
                    )
                })?;
                record_cli_simple(
                    &engine,
                    agent,
                    harness,
                    "cli.claim_release_part",
                    &rendered,
                    "ok",
                    &[],
                );
                return Ok(rendered);
            }
            if let Some(req_id) = args.accept_release {
                let (req, claim) = engine.accept_claim_release(agent, harness, &req_id)?;
                let payload = serde_json::json!({ "request": req, "claim": claim });
                let rendered = format_output(cli.format, &payload, || {
                    format!(
                        "Accepted release request `{}` for claim `{}` (status=`{}`)\n",
                        req.id, claim.id, claim.status
                    )
                })?;
                record_cli_simple(
                    &engine,
                    agent,
                    harness,
                    "cli.claim_accept_release",
                    &rendered,
                    "ok",
                    &[],
                );
                return Ok(rendered);
            }
            if let Some(req_id) = args.decline_release {
                let req = engine.decline_claim_release(
                    agent,
                    harness,
                    &req_id,
                    args.reason.as_deref(),
                )?;
                let rendered = format_output(cli.format, &req, || {
                    format!("Declined release request `{}`.\n", req.id)
                })?;
                record_cli_simple(
                    &engine,
                    agent,
                    harness,
                    "cli.claim_decline_release",
                    &rendered,
                    "ok",
                    &[],
                );
                return Ok(rendered);
            }

            let res = match engine.claim_with_hold_override(
                agent,
                harness,
                args.globs,
                args.mode,
                args.capacity,
                args.intent,
                args.ttl,
                args.force,
                args.reason,
                args.strict,
                args.check_only,
                args.held_by,
                args.override_hold,
                args.ack_expired,
                args.allow_secret_like,
            ) {
                Ok(r) => r,
                Err(err @ AppError::StrictConflict { .. }) => {
                    let cnt = if let AppError::StrictConflict { ref conflicts, .. } = err {
                        conflicts.len().max(1)
                    } else {
                        1
                    };
                    record_cli_simple(
                        &engine,
                        agent,
                        harness,
                        "cli.claim",
                        &err.to_string(),
                        "blocked",
                        &[("conflicts_detected", cnt)],
                    );
                    return Err(err);
                }
                Err(err) => return Err(err),
            };
            let rendered = format_output(cli.format, &res, || {
                let mut out = String::new();
                if let Some(ref c) = res.claim {
                    let cap_note = c.capacity.map(|n| format!(" cap={n}")).unwrap_or_default();
                    out.push_str(&format!(
                        "Claim `{}` [{}{cap_note}] acquired for `{}`\n",
                        c.id,
                        c.mode,
                        c.globs.join(", ")
                    ));
                } else if let Some(ref q) = res.queued {
                    out.push_str(&format!(
                        "No slot of `{}` (cap={}) for you yet: queued at position #{} (`{}`). You get a message when a slot is held for you; then claim it again.\n",
                        q.resource,
                        q.capacity,
                        res.queue_position.unwrap_or(1),
                        q.id
                    ));
                } else {
                    out.push_str("Claim check completed.\n");
                }
                if !res.partially_stolen_ids.is_empty() {
                    out.push_str(&format!(
                        "Partially carved claims (exclusions added): {}\n",
                        res.partially_stolen_ids.join(", ")
                    ));
                }
                if !res.stolen_ids.is_empty() {
                    out.push_str(&format!(
                        "Force-stole claims: {}\n",
                        res.stolen_ids.join(", ")
                    ));
                }
                if !res.protected_warnings.is_empty() {
                    out.push_str("Protected Warnings:\n");
                    for pw in &res.protected_warnings {
                        out.push_str(&format!("- {pw}\n"));
                    }
                }
                if !res.lane_warnings.is_empty() {
                    out.push_str("Lane Ownership Warnings:\n");
                    for lw in &res.lane_warnings {
                        out.push_str(&format!("- {lw}\n"));
                    }
                }
                if !res.warnings.is_empty() {
                    out.push_str("Warnings:\n");
                    for w in &res.warnings {
                        out.push_str(&format!("- WARNING: {w}\n"));
                    }
                }
                if !res.expired_external_advisories.is_empty() {
                    out.push_str("Expired External Writer Advisories:\n");
                    for adv in &res.expired_external_advisories {
                        out.push_str(&format!("- ADVISORY: {}\n", adv.message));
                    }
                }
                if !res.conflicts.is_empty() {
                    out.push_str("Conflicts:\n");
                    for c in &res.conflicts {
                        out.push_str(&format!(
                            "- {} ({}, {}): `{}`\n",
                            c.owner,
                            c.mode,
                            c.owner_status,
                            c.overlapping_globs.join(", ")
                        ));
                    }
                }
                for hint in &res.takeover_hints {
                    out.push_str(&format!("Hint: {hint}\n"));
                }
                out
            })?;
            record_cli_simple(
                &engine,
                agent,
                harness,
                "cli.claim",
                &rendered,
                "ok",
                &[
                    ("conflicts_detected", res.conflicts.len()),
                    ("protected_warnings", res.protected_warnings.len()),
                    ("lane_warnings", res.lane_warnings.len()),
                ],
            );
            if res.queued.is_some() {
                return Err(AppError::Queued(rendered));
            }
            Ok(rendered)
        }
        Commands::Release(args) => {
            if !args.all && args.globs.is_empty() {
                return Err(AppError::InvalidInput(
                    "pass one or more targets or claim ids, or `--all`, to release claims".into(),
                ));
            }
            let globs = if args.globs.is_empty() {
                None
            } else {
                Some(args.globs)
            };
            let report = engine.release(agent, harness, globs, args.all)?;
            let rendered = format_output(cli.format, &report, || {
                let mut out = String::new();
                if !report.released_ids.is_empty() || report.partly_released.is_empty() {
                    out = format!("Released {} claim(s).\n", report.released_ids.len());
                }
                for c in &report.partly_released {
                    let except = if c.exclusions.is_empty() {
                        String::new()
                    } else {
                        format!(" except `{}`", c.exclusions.join(", "))
                    };
                    out.push_str(&format!(
                        "Released a part of claim `{}`; you still hold `{}`{except}\n",
                        c.id,
                        c.globs.join(", ")
                    ));
                }
                out
            })?;
            record_cli_simple(&engine, agent, harness, "cli.release", &rendered, "ok", &[]);
            Ok(rendered)
        }
        Commands::Task(args) => match args.sub {
            TaskSubcommand::Add {
                id,
                kind,
                title,
                status,
                owner,
                scope,
                repro_cmd,
                depends_on,
                acceptance,
                doc_ref,
                durable,
                url,
                head,
                base,
                ci,
                review,
                reviewers,
                writer,
                observed_at,
                owner_only,
                allow_secret_like,
                note,
            } => {
                let task = engine.upsert_task_req(
                    agent,
                    harness,
                    crate::store::TaskUpsertRequest {
                        id,
                        kind: Some(kind),
                        title: Some(title),
                        status: Some(status),
                        owner,
                        scope: (!scope.is_empty()).then_some(scope),
                        repro_cmd,
                        depends_on: (!depends_on.is_empty()).then_some(depends_on),
                        acceptance,
                        doc_refs: (!doc_ref.is_empty()).then_some(doc_ref),
                        durable: Some(durable),
                        url,
                        head,
                        base,
                        ci,
                        review,
                        reviewers: (!reviewers.is_empty()).then_some(reviewers),
                        writer,
                        observed_at,
                        owner_only: owner_only.then_some(true),
                        allow_secret_like,
                        note,
                        ..Default::default()
                    },
                )?;
                let rendered = format_output(cli.format, &task, || {
                    let mut out = format!(
                        "Task `{}` ({}) [{}]: {}{}\n",
                        task.id,
                        task.kind,
                        task.status,
                        task.title,
                        task.durable_path
                            .as_deref()
                            .map(|p| format!(" (durable: {p})"))
                            .unwrap_or_default()
                    );
                    for w in &task.warnings {
                        out.push_str(&format!("Warning: {w}\n"));
                    }
                    out
                })?;
                record_cli_simple(&engine, agent, harness, "cli.task", &rendered, "ok", &[]);
                Ok(rendered)
            }
            TaskSubcommand::Update {
                id,
                kind,
                title,
                status,
                owner,
                scope,
                repro_cmd,
                depends_on,
                acceptance,
                doc_ref,
                durable,
                url,
                head,
                base,
                ci,
                review,
                reviewers,
                writer,
                observed_at,
                owner_only,
                allow_secret_like,
                note,
            } => {
                let task = engine.upsert_task_req(
                    agent,
                    harness,
                    crate::store::TaskUpsertRequest {
                        id: Some(id),
                        kind,
                        title,
                        status,
                        owner,
                        scope: (!scope.is_empty()).then_some(scope),
                        repro_cmd,
                        depends_on: (!depends_on.is_empty()).then_some(depends_on),
                        acceptance,
                        doc_refs: (!doc_ref.is_empty()).then_some(doc_ref),
                        durable: durable.then_some(true),
                        url,
                        head,
                        base,
                        ci,
                        review,
                        reviewers: (!reviewers.is_empty()).then_some(reviewers),
                        writer,
                        observed_at,
                        owner_only,
                        allow_secret_like,
                        note,
                        ..Default::default()
                    },
                )?;
                let rendered = format_output(cli.format, &task, || {
                    let mut out = format!(
                        "Task `{}` ({}) [{}]: {}{}\n",
                        task.id,
                        task.kind,
                        task.status,
                        task.title,
                        task.durable_path
                            .as_deref()
                            .map(|p| format!(" (durable: {p})"))
                            .unwrap_or_default()
                    );
                    for w in &task.warnings {
                        out.push_str(&format!("Warning: {w}\n"));
                    }
                    out
                })?;
                record_cli_simple(&engine, agent, harness, "cli.task", &rendered, "ok", &[]);
                Ok(rendered)
            }
            TaskSubcommand::List {
                all,
                owner,
                status,
                updated_since,
                compact,
                limit,
            } => {
                engine.read_committed_records();
                let res = engine
                    .store
                    .list_tasks_filtered(&crate::store::TaskListFilter {
                        include_done: all,
                        owner,
                        status,
                        updated_since,
                        limit: (limit > 0).then_some(limit),
                    })?;
                let render_md = || {
                    if res.tasks.is_empty() {
                        return "No tasks.\n".to_string();
                    }
                    let mut out = String::new();
                    for t in &res.tasks {
                        let tag = if t.kind == "request" { "[REQ] " } else { "" };
                        if compact {
                            match t.owner.as_deref() {
                                Some(o) => out.push_str(&format!(
                                    "- `{}` {tag}[{}] {} ({o})\n",
                                    t.id, t.status, t.title
                                )),
                                None => out.push_str(&format!(
                                    "- `{}` {tag}[{}] {}\n",
                                    t.id, t.status, t.title
                                )),
                            }
                        } else {
                            let ci_s =
                                t.ci.as_deref()
                                    .map(|c| format!(" ci={c}"))
                                    .unwrap_or_default();
                            let rev_s = t
                                .review
                                .as_deref()
                                .map(|r| format!(" review={r}"))
                                .unwrap_or_default();
                            let lock_s = if t.owner_only { " [owner-only]" } else { "" };
                            let hold_s = if t.active_holds.is_empty() {
                                String::new()
                            } else {
                                let parts: Vec<String> = t
                                    .active_holds
                                    .iter()
                                    .map(|h| {
                                        format!("HELD by @{} ({}): {}", h.holder, h.age, h.reason)
                                    })
                                    .collect();
                                format!(" [{}]", parts.join("; "))
                            };
                            out.push_str(&format!(
                                "- `{}` {tag}[{}] {} (owner: {}{ci_s}{rev_s}){lock_s}{hold_s}\n",
                                t.id,
                                t.status,
                                t.title,
                                t.owner.as_deref().unwrap_or("-")
                            ));
                        }
                    }
                    if res.remaining > 0 {
                        out.push_str(&format!(
                            "... and {} more (pass --limit 0 or refine filters)\n",
                            res.remaining
                        ));
                    }
                    out
                };
                if compact {
                    let compact_rows: Vec<serde_json::Value> = res
                        .tasks
                        .iter()
                        .map(|t| {
                            serde_json::json!({
                                "id": t.id,
                                "kind": t.kind,
                                "status": t.status,
                                "owner": t.owner,
                                "title": t.title,
                                "updated_at": t.updated_at,
                            })
                        })
                        .collect();
                    format_output(cli.format, &compact_rows, render_md)
                } else {
                    format_output(cli.format, &res.tasks, render_md)
                }
            }
            TaskSubcommand::Upsert { file } => {
                let items = read_jsonl_items(&file)?;
                let report = engine.batch_upsert_tasks(agent, harness, items)?;
                let rendered = format_output(cli.format, &report, || {
                    format!(
                        "Batch task upsert: {} succeeded, {} failed\n",
                        report.succeeded, report.failed
                    )
                })?;
                record_cli_simple(
                    &engine,
                    agent,
                    harness,
                    "cli.task.batch",
                    &rendered,
                    if report.failed == 0 { "ok" } else { "partial" },
                    &[],
                );
                Ok(rendered)
            }
            TaskSubcommand::Sync {
                github,
                id,
                dry_run,
            } => {
                if !github {
                    return Err(AppError::InvalidInput(
                        "pass `--github` to sync task PR metadata via `gh`".into(),
                    ));
                }
                let report = engine.sync_tasks_github(agent, harness, id.as_deref(), dry_run)?;
                let rendered = format_output(cli.format, &report, || {
                    let mut out = format!(
                        "GitHub task sync (dry_run={}): {} task(s) updated\n",
                        report.dry_run, report.synced
                    );
                    for it in &report.items {
                        out.push_str(&format!(
                            "- `{}` [{}] ci={} review={} ({})\n",
                            it.id,
                            it.status,
                            it.ci.as_deref().unwrap_or("-"),
                            it.review.as_deref().unwrap_or("-"),
                            it.url
                        ));
                    }
                    out
                })?;
                record_cli_simple(
                    &engine,
                    agent,
                    harness,
                    "cli.task.sync_github",
                    &rendered,
                    "ok",
                    &[],
                );
                Ok(rendered)
            }
            TaskSubcommand::Note {
                id,
                body,
                allow_secret_like,
            } => {
                let text = body.join(" ");
                let note = engine.add_task_note(agent, harness, &id, &text, allow_secret_like)?;
                let rendered = format_output(cli.format, &note, || {
                    format!(
                        "Note `{}` recorded on task `{}` (seq #{}).\n",
                        note.id, note.task_id, note.seq
                    )
                })?;
                record_cli_simple(
                    &engine,
                    agent,
                    harness,
                    "cli.task.note",
                    &rendered,
                    "ok",
                    &[],
                );
                Ok(rendered)
            }
        },
        Commands::Fact(args) => {
            if let Some(file) = args.file {
                if let Some(ref k) = args.key {
                    if k != "upsert" || args.statement.is_some() {
                        return Err(AppError::InvalidInput(
                            "cannot combine `--file` with positional `key`/`statement` (except `parley fact upsert --file <path>`)"
                                .into(),
                        ));
                    }
                }
                let items = read_jsonl_items(&file)?;
                let report = engine.batch_record_facts(agent, harness, items)?;
                let rendered = format_output(cli.format, &report, || {
                    format!(
                        "Batch fact upsert: {} succeeded, {} failed\n",
                        report.succeeded, report.failed
                    )
                })?;
                record_cli_simple(
                    &engine,
                    agent,
                    harness,
                    "cli.fact.batch",
                    &rendered,
                    if report.failed == 0 { "ok" } else { "partial" },
                    &[],
                );
                return Ok(rendered);
            }
            let key = args.key.ok_or_else(|| {
                AppError::InvalidInput(
                    "`key` and `statement` are required (or pass `--file`)".into(),
                )
            })?;
            let statement = args.statement.ok_or_else(|| {
                AppError::InvalidInput("`statement` is required (or pass `--file`)".into())
            })?;
            let evidence = if args.evidence_kind.is_some()
                || args.evidence_cmd.is_some()
                || args.commit.is_some()
                || args.passed.is_some()
            {
                Some(FactEvidence {
                    kind: args.evidence_kind.unwrap_or_else(|| {
                        if args.evidence_cmd.is_some() {
                            "test".to_string()
                        } else if args.commit.is_some() {
                            "commit".to_string()
                        } else {
                            "decision".to_string()
                        }
                    }),
                    command: args.evidence_cmd,
                    commit: args.commit,
                    passed: args.passed,
                })
            } else {
                None
            };
            let fact = engine.record_fact(
                agent,
                harness,
                key,
                statement,
                args.scope,
                evidence,
                args.doc_refs,
                args.pinned,
                args.durable,
                args.allow_secret_like,
            )?;
            let rendered = format_output(cli.format, &fact, || {
                format!(
                    "Recorded{} fact `{}` (`{}`){}{}\n",
                    if fact.pinned { " pinned" } else { "" },
                    fact.key,
                    fact.id,
                    fact.supersedes_id
                        .as_deref()
                        .map(|s| format!(" superseding `{s}`"))
                        .unwrap_or_default(),
                    fact.durable_path
                        .as_deref()
                        .map(|p| format!(" (durable: {p})"))
                        .unwrap_or_default()
                )
            })?;
            record_cli_simple(&engine, agent, harness, "cli.fact", &rendered, "ok", &[]);
            Ok(rendered)
        }
        Commands::Msg(args) => {
            if args.reply_to.is_some()
                && args.answers.is_some()
                && args.reply_to.as_deref() != args.answers.as_deref()
            {
                return Err(AppError::InvalidInput(
                    "cannot pass differing `--reply-to` and `--answers` values".into(),
                ));
            }
            let reply_to = args.reply_to.or(args.answers);
            let body = args.body.join(" ");
            let msg = engine.send_message_with_corrections(
                agent,
                harness,
                args.to,
                args.kind,
                body,
                args.refs,
                args.thread,
                reply_to,
                args.corrects,
                args.retracts,
                args.allow_secret_like,
                args.allow_unknown_recipient,
            )?;
            let rendered = format_output(cli.format, &msg, || {
                let tags = crate::brief::format_msg_correction_tags(
                    &msg.corrects,
                    &msg.retracts,
                    msg.corrected_by,
                    msg.retracted_by,
                );
                let mut s = format!(
                    "Sent message #{} [{}] to `{}`{}{tags}\n",
                    msg.seq,
                    msg.kind,
                    msg.to.join(", "),
                    msg.thread_id
                        .as_deref()
                        .map(|t| format!(" (thread `{t}`)"))
                        .unwrap_or_default()
                );
                for w in &msg.warnings {
                    s.push_str(&format!("Warning: {w}\n"));
                }
                s
            })?;
            record_cli_simple(&engine, agent, harness, "cli.msg", &rendered, "ok", &[]);
            Ok(rendered)
        }
        Commands::Ack(args) => {
            let (_, acked) = engine.ack_messages(agent, harness, args.seqs)?;
            let rendered =
                format_output(cli.format, &serde_json::json!({ "acked": acked }), || {
                    let list: Vec<String> = acked.iter().map(|s| format!("#{s}")).collect();
                    format!("Acked message(s): {}\n", list.join(", "))
                })?;
            record_cli_simple(&engine, agent, harness, "cli.ack", &rendered, "ok", &[]);
            Ok(rendered)
        }
        Commands::Propose(args) => match args.sub {
            ProposeSubcommand::Create {
                key,
                title,
                body,
                scope,
                doc_refs,
                max_rounds,
                durable,
                allow_secret_like,
            } => {
                let p = engine.create_proposal(
                    agent,
                    harness,
                    key,
                    title,
                    body,
                    scope,
                    doc_refs,
                    max_rounds,
                    durable,
                    allow_secret_like,
                )?;
                let rendered = format_output(cli.format, &p, || {
                    format!(
                        "Proposal `{}` [{}] opened (thread `{}`): {}{}\n",
                        p.id,
                        p.status,
                        p.thread_id,
                        p.title,
                        p.durable_path
                            .as_deref()
                            .map(|dp| format!(" (durable: {dp})"))
                            .unwrap_or_default()
                    )
                })?;
                record_cli_simple(&engine, agent, harness, "cli.propose", &rendered, "ok", &[]);
                Ok(rendered)
            }
            ProposeSubcommand::Vote {
                id,
                stance,
                note,
                escalate,
                ratify,
                allow_secret_like,
            } => {
                let outcome = engine.vote_proposal(
                    agent,
                    harness,
                    id,
                    stance,
                    note,
                    escalate,
                    ratify,
                    allow_secret_like,
                )?;
                let ratified_sig = usize::from(outcome.ratified_fact.is_some());
                let rendered = format_output(cli.format, &outcome, || {
                    let mut md = format!(
                        "Proposal `{}` is now [{}] (round {}/{}){}\n",
                        outcome.proposal.id,
                        outcome.proposal.status,
                        outcome.proposal.round,
                        outcome.proposal.max_rounds,
                        outcome
                            .ratified_fact
                            .as_ref()
                            .map(|f| format!(" — ratified fact `{}`", f.key))
                            .unwrap_or_default()
                    );
                    if let Some(ref hint) = outcome.hint {
                        md.push_str(&format!("Hint: {hint}\n"));
                    }
                    md
                })?;
                record_cli_simple(
                    &engine,
                    agent,
                    harness,
                    "cli.propose",
                    &rendered,
                    "ok",
                    &[("proposals_ratified", ratified_sig)],
                );
                Ok(rendered)
            }
            ProposeSubcommand::List { all } => {
                engine.read_committed_records();
                let list = engine.store.list_proposals(!all)?;
                format_output(cli.format, &list, || {
                    if list.is_empty() {
                        return "No proposals.\n".to_string();
                    }
                    let mut out = String::new();
                    for p in &list {
                        out.push_str(&format!(
                            "- `{}` [{} round {}/{}] **{}** (thread `{}`)\n",
                            p.id, p.status, p.round, p.max_rounds, p.title, p.thread_id
                        ));
                    }
                    out
                })
            }
        },
        Commands::Wait(args) => {
            let res = engine.wait(
                agent,
                harness,
                args.thread.as_deref(),
                args.since_seq,
                args.timeout,
                &args.watch_globs,
                args.on_handoff,
            )?;
            let timed_out = !res.woke_up;
            let rendered = format_output(cli.format, &res, || {
                if res.woke_up {
                    let mut out = format!(
                        "Woke up at seq {} ({} message(s), {} release(s), {} handoff(s))\n",
                        res.latest_seq,
                        res.messages.len(),
                        res.released_claims.len(),
                        res.handoffs.len()
                    );
                    for m in &res.messages {
                        out.push_str(&format!(
                            "- [#{} {}] {}: {}\n",
                            m.seq, m.kind, m.from, m.body
                        ));
                    }
                    for g in &res.released_claims {
                        out.push_str(&format!("- [RELEASED] `{g}`\n"));
                    }
                    for h in &res.handoffs {
                        out.push_str(&format!(
                            "- [HANDOFF `{}`] {}: {}\n",
                            h.id, h.from, h.summary
                        ));
                    }
                    out
                } else {
                    format!(
                        "Timed out at seq {} (no matching updates)\n",
                        res.latest_seq
                    )
                }
            })?;
            record_cli_simple(
                &engine,
                agent,
                harness,
                "cli.wait",
                &rendered,
                if timed_out { "timeout" } else { "ok" },
                &[("wait_timeout", usize::from(timed_out))],
            );
            Ok(rendered)
        }
        Commands::Handoff(args) => match args.sub {
            HandoffSubcommand::Create {
                to,
                task,
                summary,
                changed_files,
                verified_cmds,
                verified_exit,
                commit,
                remaining,
                risk,
                durable,
                supersedes,
                allow_secret_like,
                allow_unknown_recipient,
            } => {
                let verified: Vec<VerifiedCommand> = verified_cmds
                    .into_iter()
                    .map(|cmd| VerifiedCommand {
                        command: cmd,
                        exit_code: verified_exit,
                        commit: commit.clone(),
                    })
                    .collect();
                let h = engine.create_handoff(
                    agent,
                    harness,
                    to,
                    task,
                    summary,
                    changed_files,
                    verified,
                    remaining,
                    risk,
                    durable,
                    supersedes,
                    allow_secret_like,
                    allow_unknown_recipient,
                )?;
                let rendered = format_output(cli.format, &h, || {
                    let mut out = format!(
                        "Created handoff `{}` (durable: {}): {}{}\n",
                        h.id,
                        h.durable,
                        h.summary,
                        h.durable_path
                            .as_deref()
                            .map(|dp| format!(" (durable: {dp})"))
                            .unwrap_or_default()
                    );
                    for w in &h.warnings {
                        out.push_str(&format!("Warning: {w}\n"));
                    }
                    out
                })?;
                record_cli_simple(&engine, agent, harness, "cli.handoff", &rendered, "ok", &[]);
                Ok(rendered)
            }
            HandoffSubcommand::Amend {
                id,
                to,
                task,
                summary,
                changed_files,
                verified_cmds,
                verified_exit,
                commit,
                remaining,
                risk,
                durable,
                allow_secret_like,
                allow_unknown_recipient,
            } => {
                let verified = (!verified_cmds.is_empty()).then(|| {
                    verified_cmds
                        .into_iter()
                        .map(|cmd| VerifiedCommand {
                            command: cmd,
                            exit_code: verified_exit,
                            commit: commit.clone(),
                        })
                        .collect()
                });
                let h = engine.amend_handoff(
                    agent,
                    harness,
                    &id,
                    to.map(Some),
                    task.map(Some),
                    summary,
                    (!changed_files.is_empty()).then_some(changed_files),
                    verified,
                    (!remaining.is_empty()).then_some(remaining),
                    (!risk.is_empty()).then_some(risk),
                    durable.then_some(true),
                    allow_secret_like,
                    allow_unknown_recipient,
                )?;
                let rendered = format_output(cli.format, &h, || {
                    let mut out = format!("Amended handoff `{}`: {}\n", h.id, h.summary);
                    for w in &h.warnings {
                        out.push_str(&format!("Warning: {w}\n"));
                    }
                    out
                })?;
                record_cli_simple(&engine, agent, harness, "cli.handoff", &rendered, "ok", &[]);
                Ok(rendered)
            }
            HandoffSubcommand::Accept { id, force, reason } => {
                let caller = engine.identity(agent, harness).ok().map(|(a, _)| a);
                let h = engine.accept_handoff(agent, harness, &id, force, reason.as_deref())?;
                let cross_peer = usize::from(caller.as_deref().is_some_and(|a| h.from != a));
                let rendered = format_output(cli.format, &h, || {
                    format!(
                        "Accepted handoff `{}` by `{}`\n{}",
                        h.id,
                        h.accepted_by.as_deref().unwrap_or("-"),
                        format_handoff_content(&h)
                    )
                })?;
                record_cli_simple(
                    &engine,
                    agent,
                    harness,
                    "cli.handoff",
                    &rendered,
                    "ok",
                    &[("handoffs_accepted", cross_peer)],
                );
                Ok(rendered)
            }
            HandoffSubcommand::Dismiss { id } => {
                let h = engine.dismiss_handoff(agent, harness, &id)?;
                let rendered = format_output(cli.format, &h, || {
                    format!("Dismissed handoff `{}` (now `{}`)\n", h.id, h.status)
                })?;
                record_cli_simple(&engine, agent, harness, "cli.handoff", &rendered, "ok", &[]);
                Ok(rendered)
            }
            HandoffSubcommand::List { all } => {
                engine.read_committed_records();
                let list = engine.store.list_handoffs(!all)?;
                format_output(cli.format, &list, || {
                    if list.is_empty() {
                        return "No handoffs.\n".to_string();
                    }
                    let mut out = String::new();
                    for h in &list {
                        out.push_str(&format!(
                            "- `{}` [{}] from `{}`: {}\n",
                            h.id, h.status, h.from, h.summary
                        ));
                    }
                    out
                })
            }
        },
        Commands::Promote(args) => {
            let path = engine.promote(agent, harness, &args.id)?;
            let payload = serde_json::json!({ "id": args.id, "path": path.to_string_lossy() });
            format_output(cli.format, &payload, || {
                format!("Promoted `{}` to {}\n", args.id, path.display())
            })
        }
        Commands::Board(args) => {
            let owner = if args.mine {
                let (aid, _) = engine.identity(agent, harness)?;
                Some(aid)
            } else {
                args.owner
            };
            let report = engine.board_with_query(
                owner.as_deref(),
                args.all,
                args.since,
                args.include_unattended_changes,
                args.limit,
            )?;
            let md = crate::format_board_markdown(&report);
            if let Some(ref out_path) = args.out {
                let resolved = if out_path.is_absolute() {
                    out_path.clone()
                } else {
                    cwd.join(out_path)
                };
                crate::util::atomic_write(&resolved, md.as_bytes())?;
            }
            format_output(cli.format, &report, || md.clone())
        }
        Commands::Act(args) => {
            if args.list {
                let target_filter = args.target.as_deref().or(args.kind.as_deref());
                let actions = engine.list_actions(target_filter, args.limit)?;
                let payload = serde_json::json!({ "actions": actions });
                return format_output(cli.format, &payload, || {
                    if actions.is_empty() {
                        return "No recorded external actions.\n".to_string();
                    }
                    let mut out = format!("## External Actions ({})\n", actions.len());
                    for a in &actions {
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
                        let note = a
                            .note
                            .as_deref()
                            .map(|n| format!(" — {n}"))
                            .unwrap_or_default();
                        out.push_str(&format!(
                            "- `#{}` `{}` on `{}` by `{}`{tag}{sha}{note}\n",
                            a.seq, a.kind, a.target, a.actor
                        ));
                    }
                    out
                });
            }
            let kind = args.kind.as_deref().ok_or_else(|| {
                AppError::InvalidInput("`<kind>` is required unless `--list` is passed".into())
            })?;
            let target = args.target.as_deref().ok_or_else(|| {
                AppError::InvalidInput("`<target>` is required unless `--list` is passed".into())
            })?;
            let res = engine.record_action(
                agent,
                harness,
                crate::RecordActionInput {
                    kind,
                    target,
                    sha: args.sha.as_deref(),
                    claim_id: args.claim.as_deref(),
                    note: args.note.as_deref(),
                    by_request: args.by_request.as_deref(),
                    planned: args.planned,
                    allow_secret_like: args.allow_secret_like,
                    override_hold: args.override_hold,
                },
            )?;
            let rendered = format_output(cli.format, &res, || {
                let verb = if res.action.status == "planned" {
                    "Planned"
                } else {
                    "Recorded"
                };
                let mut out = format!(
                    "{verb} `{}` on `{}` by `{}` (id `{}`, seq #{})\n",
                    res.action.kind,
                    res.action.target,
                    res.action.actor,
                    res.action.id,
                    res.action.seq
                );
                if !res.closed_planned_ids.is_empty() {
                    out.push_str(&format!(
                        "- Closed planned intent(s): {}\n",
                        res.closed_planned_ids.join(", ")
                    ));
                }
                for w in &res.warnings {
                    out.push_str(&format!("- WARNING: {w}\n"));
                }
                out
            })?;
            record_cli_simple(&engine, agent, harness, "cli.act", &rendered, "ok", &[]);
            Ok(rendered)
        }
        Commands::Hold(args) => {
            if args.list || (args.release.is_none() && args.target.is_none()) {
                let holds = engine.list_holds(args.all, args.target.as_deref())?;
                return format_output(cli.format, &holds, || {
                    if holds.is_empty() {
                        return "No holds.\n".to_string();
                    }
                    let mut out = format!("## Durable Holds ({})\n", holds.len());
                    for h in &holds {
                        let until = h
                            .until_at
                            .as_deref()
                            .map(|u| format!(", until {u}"))
                            .unwrap_or_else(|| ", until cleared".to_string());
                        out.push_str(&format!(
                            "- `{}` [{}] `{}` held by @{} ({}{until}): {}\n",
                            h.id, h.status, h.target, h.holder, h.age, h.reason
                        ));
                    }
                    out
                });
            }
            if let Some(ref target_or_id) = args.release {
                let released = engine.release_hold(agent, harness, target_or_id)?;
                let payload = serde_json::json!({
                    "released": released,
                    "target": target_or_id,
                });
                let rendered = format_output(cli.format, &payload, || {
                    format!("Cleared {released} hold(s) matching `{target_or_id}`.\n")
                })?;
                record_cli_simple(&engine, agent, harness, "cli.hold", &rendered, "ok", &[]);
                return Ok(rendered);
            }
            let target = args.target.as_deref().ok_or_else(|| {
                AppError::InvalidInput(
                    "`<target>` is required unless `--list` or `--release` is passed".into(),
                )
            })?;
            let reason = args.reason.as_deref().ok_or_else(|| {
                AppError::InvalidInput(
                    "`--reason \"<why>\"` is required when setting a hold".into(),
                )
            })?;
            let until = if args.until_cleared {
                None
            } else {
                args.until.as_deref()
            };
            let hold = engine.set_hold(
                agent,
                harness,
                target,
                reason,
                until,
                args.allow_secret_like,
            )?;
            let rendered = format_output(cli.format, &hold, || {
                let until_s = hold
                    .until_at
                    .as_deref()
                    .map(|u| format!(" (until {u})"))
                    .unwrap_or_else(|| " (until cleared)".to_string());
                format!(
                    "Hold `{}` set on `{}` by @{}{until_s}: {}\n",
                    hold.id, hold.target, hold.holder, hold.reason
                )
            })?;
            record_cli_simple(&engine, agent, harness, "cli.hold", &rendered, "ok", &[]);
            Ok(rendered)
        }
        Commands::Leave(args) => {
            let is_final = args.final_stop || args.returning == Some(false);
            let effective_reason =
                args.reason
                    .clone()
                    .or_else(|| if is_final { args.summary.clone() } else { None });
            let (agent_id, released) = engine.leave_detailed(
                agent,
                harness,
                args.summary.as_deref(),
                args.keep_claims,
                is_final,
                args.reason.as_deref(),
                args.task.as_deref(),
                args.status.as_deref(),
                args.note.as_deref(),
                args.allow_secret_like,
            )?;
            let status_label = if is_final { "stopped" } else { "left" };
            let payload = serde_json::json!({
                "agent_id": agent_id,
                "released_claims": released,
                "keep_claims": args.keep_claims,
                "final": is_final,
                "returning": !is_final,
                "stop_reason": effective_reason,
                "task_id": args.task,
                "task_status": args.status,
                "status": status_label,
            });
            let rendered = format_output(cli.format, &payload, || {
                let task_note = args
                    .task
                    .as_deref()
                    .map(|t| format!(", updated task `{t}`"))
                    .unwrap_or_default();
                if is_final {
                    let reason_note = effective_reason
                        .as_deref()
                        .map(|r| format!(": {r}"))
                        .unwrap_or_default();
                    format!(
                        "Session `{agent_id}` stopped (final{reason_note}; {released} claim(s) released{task_note}).\n"
                    )
                } else {
                    format!(
                        "Session `{agent_id}` left ({released} claim(s) released{task_note}).\n"
                    )
                }
            })?;
            record_cli_simple(&engine, agent, harness, "cli.leave", &rendered, "ok", &[]);
            Ok(rendered)
        }
        Commands::Pause(args) => {
            let sess = engine.pause(agent, harness, args.reason.as_deref())?;
            let rendered = format_output(cli.format, &sess, || {
                let reason = sess
                    .blocked_reason
                    .as_deref()
                    .map(|r| format!(" ({r})"))
                    .unwrap_or_default();
                format!("Session `{}` marked away{reason}.\n", sess.agent_id)
            })?;
            record_cli_simple(&engine, agent, harness, "cli.pause", &rendered, "ok", &[]);
            Ok(rendered)
        }
        Commands::Status(args) => {
            if let Some(reason) = args.blocked.as_deref() {
                engine.set_blocked(agent, harness, reason)?;
            } else if args.unblocked {
                engine.clear_blocked(agent, harness)?;
            }
            let report = engine.status_for_target(args.target.as_deref())?;
            format_output(cli.format, &report, || format_status_md(&report))
        }
        Commands::Stats(args) => {
            let since_iso = crate::telemetry::parse_since_window(args.since.as_deref())?;
            let summary = engine.telemetry_summary(since_iso.as_deref());
            format_output(cli.format, &summary, || {
                crate::telemetry::format_stats_md(&summary)
            })
        }
        Commands::Watch(args) => {
            if args.once {
                let snap = engine.watch_snapshot(200, 100)?;
                format_output(cli.format, &snap, || {
                    crate::watch::render_snapshot_md(&snap)
                })
            } else {
                crate::watch::run_watch_tui(&engine, args.interval)?;
                Ok(String::new())
            }
        }
        Commands::WithLock(args) => {
            let intent = args.intent.unwrap_or_else(|| {
                let command = format!("with-lock: {}", args.command.join(" "));
                crate::security::redact_text(&command, &engine.config.security)
            });
            let res = engine.claim_with_hold_override(
                agent,
                harness,
                args.targets,
                "exclusive".to_string(),
                None,
                Some(intent),
                None,
                false,
                None,
                true,
                false,
                None,
                false,
                false,
                args.allow_secret_like,
            );
            if let Err(AppError::StrictConflict { message, conflicts }) = &res {
                record_cli_simple(
                    &engine,
                    agent,
                    harness,
                    "cli.with_lock",
                    message,
                    "blocked",
                    &[("conflicts_detected", conflicts.len().max(1))],
                );
            }
            let res = res?;
            let Some(lock) = res.claim else {
                return Err(AppError::Internal(anyhow::anyhow!(
                    "the lock was not granted"
                )));
            };

            let status_res = std::process::Command::new(&args.command[0])
                .args(&args.command[1..])
                .current_dir(cwd)
                .status();

            // A claim the agent held before stays; it only got a new lease.
            if !res.renewed {
                let _ = engine.release_claim(agent, harness, &lock.id);
            }

            let status = status_res?;
            if status.success() {
                record_cli_simple(&engine, agent, harness, "cli.with_lock", "", "ok", &[]);
                Ok(String::new())
            } else {
                record_cli_simple(&engine, agent, harness, "cli.with_lock", "", "error", &[]);
                Err(AppError::ChildExit(status.code().unwrap_or(1)))
            }
        }
        Commands::Doctor(_) => {
            let report = engine.doctor();
            format_output(cli.format, &report, || format_doctor_md(&report))
        }
        Commands::Upgrade(args) => {
            let report = engine.upgrade_report(&UpgradeOptions {
                notify: args.notify,
                dry_run: args.dry_run,
                yes: args.yes,
                limit: args.limit,
                since: Some(args.since),
            })?;
            format_output(cli.format, &report, || format_upgrade_md(&report))
        }
        Commands::Ingest(args) => {
            let opts = crate::ingest::IngestOptions {
                dir: args.dir,
                to: (!args.to.is_empty()).then_some(args.to),
                kind: args.kind,
                sender: args.sender,
                thread_id: args.thread,
                max_bytes: args.max_bytes,
                watch: args.watch,
                interval_ms: args.interval_ms,
                allow_secret_like: args.allow_secret_like,
            };
            if opts.watch {
                crate::ingest::run_ingest_watch(&engine, agent, harness, &opts)?;
                Ok(String::new())
            } else {
                let report = crate::ingest::ingest_once(&engine, agent, harness, &opts)?;
                let rendered = format_output(cli.format, &report, || {
                    let mut out = format!(
                        "Ingested {} new/updated file(s) from `{}` (scanned {}, skipped {} unchanged)\n",
                        report.ingested, report.dir, report.scanned, report.skipped_unchanged
                    );
                    for entry in &report.entries {
                        out.push_str(&format!(
                            "- `{}` as `{}` -> {} [#{} {}]\n",
                            entry.filename,
                            entry.sender,
                            entry.to.join(", "),
                            entry.seq,
                            entry.kind
                        ));
                    }
                    out
                })?;
                record_cli_simple(&engine, agent, harness, "cli.ingest", &rendered, "ok", &[]);
                Ok(rendered)
            }
        }
        Commands::Setup(_)
        | Commands::Init(_)
        | Commands::Enable
        | Commands::Disable
        | Commands::Discover(_)
        | Commands::Hook(_)
        | Commands::Mcp(_)
        | Commands::Log(_) => unreachable!(),
    }
}

fn shell_single_quote(raw: &str) -> String {
    format!("'{}'", raw.replace('\'', "'\\''"))
}

fn read_jsonl_items(path: &std::path::Path) -> Result<Vec<serde_json::Value>, AppError> {
    let raw = if path == std::path::Path::new("-") {
        use std::io::Read;
        let mut s = String::new();
        std::io::stdin().read_to_string(&mut s)?;
        s
    } else {
        std::fs::read_to_string(path)?
    };
    let mut items = Vec::new();
    for (idx, line) in raw.lines().enumerate() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let val: serde_json::Value = serde_json::from_str(trimmed).map_err(|e| {
            AppError::InvalidInput(format!("invalid JSON on line {}: {e}", idx + 1))
        })?;
        items.push(val);
    }
    if items.is_empty() {
        return Err(AppError::InvalidInput(
            "batch input contains no JSON objects".into(),
        ));
    }
    Ok(items)
}

fn record_cli_simple(
    engine: &Engine,
    agent: Option<&str>,
    harness: Option<&str>,
    op: &str,
    response_text: &str,
    outcome: &str,
    signals: &[(&str, usize)],
) {
    let ident = engine.identity(agent, harness).ok();
    let aid = ident.as_ref().map(|(a, _)| a.as_str()).or(agent);
    let hid = ident.as_ref().map(|(_, h)| h.as_str()).or(harness);
    let mut rec = crate::telemetry::TelemetryRecord::simple(
        "cli",
        op,
        aid,
        hid,
        0,
        crate::util::estimate_tokens(response_text),
        outcome,
    );
    for (k, v) in signals {
        rec = rec.with_signal(k, *v);
    }
    engine.record_telemetry(rec);
}

fn format_output<T: serde::Serialize, F: FnOnce() -> String>(
    fmt: OutputFormat,
    val: &T,
    md_fn: F,
) -> Result<String, AppError> {
    match fmt {
        OutputFormat::Json => serde_json::to_string_pretty(val)
            .map(|s| format!("{s}\n"))
            .map_err(|e| AppError::Internal(anyhow::anyhow!(e))),
        OutputFormat::Md => Ok(md_fn()),
    }
}

fn format_status_md(s: &StatusReport) -> String {
    let mut out = String::new();
    let schema_note = s
        .schema_version
        .as_deref()
        .map(|v| format!(" (schema v{v})"))
        .unwrap_or_default();
    out.push_str(&format!(
        "## parley status\n- Project ID: `{}`\n- Build: `{}`{}\n- Store: `{}` ({})\n- Branch: `{}`\n- Latest seq: `{}`\n- Token Impact: spend `{}`, brief_saved `+{}`, modeled_saved `+{}`, est_net `{}`\n",
        s.project_id,
        s.build_version,
        schema_note,
        s.store_dir,
        s.journal_mode,
        s.branch.as_deref().unwrap_or("-"),
        s.latest_seq,
        crate::telemetry::format_compact_tokens(s.telemetry.spend.total_tokens as i64),
        crate::telemetry::format_compact_tokens(
            s.telemetry.impact.brief_compression_saved_tokens as i64
        ),
        crate::telemetry::format_compact_tokens(
            s.telemetry.impact.modeled_avoided_rework_tokens as i64
        ),
        crate::telemetry::format_compact_tokens(s.telemetry.estimated_net_tokens),
    ));
    if let Some(ref warn) = s.mixed_builds_warning {
        out.push_str(&format!("- WARNING: {warn}\n"));
    }
    out.push_str(&format!("\n### Sessions ({})\n", s.sessions.len()));
    for sess in &s.sessions {
        let build_note = sess
            .build_id
            .as_deref()
            .map(|b| format!(" build={b}"))
            .unwrap_or_default();
        let obs_note = if sess.observer { " [observer]" } else { "" };
        let blk_note = sess
            .blocked_reason
            .as_deref()
            .map(|r| format!(" (blocked: {r})"))
            .unwrap_or_default();
        out.push_str(&format!(
            "- `{}` [{}]{} harness={} branch={}{}{}\n",
            sess.agent_id,
            sess.status,
            obs_note,
            sess.harness,
            sess.branch.as_deref().unwrap_or("-"),
            build_note,
            blk_note
        ));
    }
    out.push_str(&format!("\n### Claims ({})\n", s.claims.len()));
    for c in &s.claims {
        let hb = c
            .held_by
            .as_deref()
            .map(|h| format!(" held_by={h}"))
            .unwrap_or_default();
        let cap = c.capacity.map(|n| format!(" cap={n}")).unwrap_or_default();
        out.push_str(&format!(
            "- `{}` [{} {}{cap}{hb}] by `{}`: `{}`\n",
            c.id,
            c.status,
            c.mode,
            c.agent_id,
            c.globs.join(", ")
        ));
    }
    if !s.shared_resources.is_empty() {
        out.push_str(&format!(
            "\n### Shared Resources ({})\n",
            s.shared_resources.len()
        ));
        for sr in &s.shared_resources {
            let holder_list = if sr.holders.is_empty() {
                "none".to_string()
            } else {
                sr.holders
                    .iter()
                    .map(|h| {
                        if h.project_id == s.project_id {
                            h.agent_id.clone()
                        } else {
                            format!("{}@{}", h.agent_id, h.project_id)
                        }
                    })
                    .collect::<Vec<_>>()
                    .join(", ")
            };
            out.push_str(&format!(
                "- `{}` [{}/{} held]: {} (waiting: {})\n",
                sr.resource,
                sr.holders.len(),
                sr.capacity,
                holder_list,
                sr.queue.len()
            ));
        }
    }
    if !s.resource_queues.is_empty() {
        out.push_str(&format!(
            "\n### Resource Queues ({})\n",
            s.resource_queues.len()
        ));
        for q in &s.resource_queues {
            out.push_str(&format!(
                "- `{}` [{} cap={}] `{}`\n",
                q.resource, q.status, q.capacity, q.agent_id
            ));
        }
    }
    out.push_str(&format!("\n### Tasks ({})\n", s.tasks.len()));
    for t in &s.tasks {
        out.push_str(&format!(
            "- `{}` ({}) [{}] {}\n",
            t.id, t.kind, t.status, t.title
        ));
    }
    out.push_str(&format!("\n### Proposals ({})\n", s.proposals.len()));
    for p in &s.proposals {
        out.push_str(&format!(
            "- `{}` [{} round {}/{}] {}\n",
            p.id, p.status, p.round, p.max_rounds, p.title
        ));
    }
    out.push_str(&format!("\n### Active Facts ({})\n", s.facts.len()));
    for f in &s.facts {
        out.push_str(&format!(
            "- {}`{}`: {}\n",
            if f.pinned { "[PIN] " } else { "" },
            f.key,
            f.statement
        ));
    }
    out.push_str(&format!("\n### Handoffs ({})\n", s.handoffs.len()));
    for h in &s.handoffs {
        out.push_str(&format!(
            "- `{}` [{}] from `{}`: {}\n",
            h.id, h.status, h.from, h.summary
        ));
    }
    if !s.recent_actions.is_empty() {
        out.push_str(&format!(
            "\n### Recent External Actions ({})\n",
            s.recent_actions.len()
        ));
        for a in &s.recent_actions {
            let tag = if a.status == "planned" {
                " [planned]"
            } else {
                ""
            };
            let sha = a
                .sha
                .as_deref()
                .map(|v| format!(" sha={v}"))
                .unwrap_or_default();
            let note = a
                .note
                .as_deref()
                .map(|n| format!(" — {n}"))
                .unwrap_or_default();
            out.push_str(&format!(
                "- `#{}` `{}` on `{}` by `{}`{tag}{sha}{note}\n",
                a.seq, a.kind, a.target, a.actor
            ));
        }
    }
    if !s.mcp_servers.is_empty() {
        out.push_str(&format!(
            "\n### MCP Server Processes ({})\n",
            s.mcp_servers.len()
        ));
        for srv in &s.mcp_servers {
            let cur_tag = if srv.up_to_date {
                "current"
            } else {
                "outdated"
            };
            out.push_str(&format!(
                "- pid `{}` ({}, {}, build `{}`): last_agent=`{}`, last_seen=`{}`\n",
                srv.pid,
                srv.transport,
                cur_tag,
                srv.build_id,
                srv.last_agent_id.as_deref().unwrap_or("-"),
                srv.last_seen_at
            ));
        }
    }
    out
}

/// What the next agent needs to read when it takes a handoff over.
fn format_handoff_content(h: &crate::model::Handoff) -> String {
    let mut out = format!("From: `{}`", h.from);
    for (label, value) in [("task", &h.task_id), ("branch", &h.branch)] {
        if let Some(v) = value {
            out.push_str(&format!(", {label} `{v}`"));
        }
    }
    out.push_str(&format!("\nSummary: {}\n", h.summary));
    for (label, items) in [
        ("Still to do", &h.remaining),
        ("Risks", &h.risks),
        ("Changed files", &h.changed_files),
    ] {
        if !items.is_empty() {
            out.push_str(&format!("{label}:\n"));
            for item in items {
                out.push_str(&format!("- {item}\n"));
            }
        }
    }
    if !h.verified.is_empty() {
        out.push_str("Commands the sender reported:\n");
        for v in &h.verified {
            let exit = v.exit_code.map_or("result not reported".to_string(), |c| {
                format!("exit code {c}")
            });
            let commit = v
                .commit
                .as_deref()
                .map(|c| format!(", commit `{c}`"))
                .unwrap_or_default();
            out.push_str(&format!("- `{}` ({exit}{commit})\n", v.command));
        }
    }
    out
}

fn format_doctor_md(d: &DoctorReport) -> String {
    let mut out = format!(
        "## parley doctor\n\
         - Store OK: `{}`\n\
         - Project ID: `{}`\n\
         - Build: `{}`\n\
         - Schema Version: `{}`\n\
         - Sweep Rules Version: compiled `v{}` / store `{}`\n\
         - Store Dir: `{}`\n\
         - DB Path: `{}` ({})\n\
         - Git Detected: `{}`\n\
         - Repo Root: `{}`\n\
         - Git Common Dir: `{}`\n\
         - Branch: `{}`\n\
         - Durable `.parley/`: `{}`\n\
         - `.mcp.json`: `{}`\n\
         - Managed `AGENTS.md`: `{}`\n\
         - Parley Is: `{}` ({})\n\
         - Claim Mode: `{}`\n\
         - Claude Hooks: `{}` (yours: {}, this repository's: {})\n",
        d.ok,
        d.project_id,
        d.build_version,
        d.schema_version.as_deref().unwrap_or("-"),
        d.compiled_sweep_version,
        match d.store_error {
            Some(_) => "-".to_string(),
            None => format!("v{}", d.store_sweep_version),
        },
        d.store_dir,
        d.db_path,
        d.journal_mode,
        d.git_detected,
        d.repo_root.as_deref().unwrap_or("-"),
        d.common_dir.as_deref().unwrap_or("-"),
        d.branch.as_deref().unwrap_or("-"),
        d.durable_dir_exists,
        d.mcp_json_exists,
        d.agents_md_managed,
        if d.enabled { "on" } else { "off" },
        match d.enabled_reason.as_str() {
            "disabled_marker" => "`parley disable`",
            "enabled_marker" => "`parley enable` or `parley init`",
            "durable_config" => "the repository has a `.parley/config.toml`",
            _ => "nobody switched it on",
        },
        d.claim_mode,
        d.claude_hooks_configured,
        d.home_claude_hooks,
        d.repo_claude_hooks,
    );
    match (d.claim_mode.as_str(), d.edit_hook_on_failure.as_str()) {
        ("strict", "block") => {
            out.push_str("- If The Edit Hook Fails: edits are refused\n");
        }
        ("strict", _) => out.push_str(
            "- If The Edit Hook Fails: edits go through when parley is missing or crashes. To \
             refuse them, run `parley init --hooks --on-hook-failure block`\n",
        ),
        (_, "block") => out.push_str(
            "- If The Edit Hook Fails: edits are refused, although claims only warn here. To \
             let them through, run `parley init --hooks --on-hook-failure continue`\n",
        ),
        _ => {}
    }
    if let Some(ref check) = d.git_check {
        out.push_str(&format!("- Git Check: `{check}`\n"));
        match check.as_str() {
            "outdated" => out.push_str(
                "- WARNING: the git pre-commit check is from an earlier version. Run `parley init --hooks`\n",
            ),
            "not used" => out.push_str(&format!(
                "- WARNING: git runs other hooks (core.hooksPath), so the check in `.git/hooks` is \
                 not used. Add this line to the `pre-commit` file there: `{}`\n",
                crate::git_hook::CHECK_LINE
            )),
            _ => {}
        }
    }
    if let Some(ref problem) = d.store_error {
        out.push_str(&format!("- PROBLEM: {problem}\n"));
    }
    if let Some(ref dir) = d.unused_store_dir {
        out.push_str(&format!(
            "- WARNING: another store in `{dir}` is not used here, so the claims and messages \
             in it are not shared. Read it with `parley --store {dir} log`, or delete the folder\n"
        ));
    }
    if !d.session_builds.is_empty() {
        let parts: Vec<String> = d
            .session_builds
            .iter()
            .map(|(b, agents)| format!("`{b}` ({})", agents.join(", ")))
            .collect();
        out.push_str(&format!("- Session Builds: {}\n", parts.join("; ")));
    }
    if let Some(ref warn) = d.mixed_builds_warning {
        out.push_str(&format!("- WARNING: {warn}\n"));
    }
    if let Some(ref warn) = d.hooks_warning {
        out.push_str(&format!("- WARNING: {warn}\n"));
    }
    if !d.orphan_pending_handoffs.is_empty() {
        out.push_str(&format!(
            "- WARNING: {} orphan pending handoff(s) addressed to unknown recipient(s):\n",
            d.orphan_pending_handoffs.len()
        ));
        for h in &d.orphan_pending_handoffs {
            let to_label = h.to.as_deref().unwrap_or("-");
            out.push_str(&format!(
                "  - `{}` -> `{}` (from `{}`): {} — retarget via `parley handoff amend {} --to <agent>` or `parley handoff dismiss {}`\n",
                h.id, to_label, h.from, h.summary, h.id, h.id
            ));
        }
    }
    if !d.outdated_mcp_servers.is_empty() {
        out.push_str(&format!(
            "\n### Outdated MCP Servers ({})\n",
            d.outdated_mcp_servers.len()
        ));
        for srv in &d.outdated_mcp_servers {
            out.push_str(&format!(
                "- pid `{}` ({}, build `{}`, sweep `v{}`): last_agent=`{}`, last_seen=`{}`\n",
                srv.pid,
                srv.transport,
                srv.build_id,
                srv.sweep_version.unwrap_or(0),
                srv.last_agent_id.as_deref().unwrap_or("-"),
                srv.last_seen_at
            ));
        }
    }
    out
}

fn format_upgrade_md(u: &UpgradeReport) -> String {
    let mut out = format!(
        "## parley upgrade\n\
         - Current Build: `{}`\n\
         - Schema Version: `{}`\n\
         - Latest Build Recorded: `{}`\n\
         - Sweep Rules Version: compiled `v{}` / store `v{}`\n\
         - Window: `{}`\n\
         - Notified: `{}`{}\n\
         - Up-to-date Sessions: `{}`\n\
         - Outdated Sessions: `{}`\n",
        u.current_build,
        u.schema_version.as_deref().unwrap_or("-"),
        u.latest_build.as_deref().unwrap_or("-"),
        u.compiled_sweep_version,
        u.store_sweep_version,
        u.since.as_deref().unwrap_or("24h"),
        u.notified,
        if u.notified_agents.is_empty() {
            String::new()
        } else {
            format!(" (direct: {})", u.notified_agents.join(", "))
        },
        u.up_to_date_sessions.len(),
        u.outdated_sessions.len(),
    );
    for s in &u.outdated_sessions {
        out.push_str(&format!(
            "- [OUTDATED] `{}` ({}, {}, status `{}`): build `{}`{}\n",
            s.agent_id,
            s.harness,
            s.state,
            s.status,
            s.build_display,
            s.last_seen_at
                .as_deref()
                .map(|t| format!(", last_seen `{t}`"))
                .unwrap_or_default(),
        ));
    }
    for s in &u.up_to_date_sessions {
        out.push_str(&format!(
            "- [CURRENT] `{}` ({}, {}, status `{}`): build `{}`\n",
            s.agent_id, s.harness, s.state, s.status, s.build_display,
        ));
    }
    if !u.mcp_servers.is_empty() {
        out.push_str(&format!(
            "\n### MCP Server Processes ({})\n",
            u.mcp_servers.len()
        ));
        for srv in &u.mcp_servers {
            let tag = if srv.up_to_date {
                "CURRENT"
            } else {
                "OUTDATED"
            };
            let sweep_note = srv
                .sweep_version
                .map(|v| format!(", sweep `v{v}`"))
                .unwrap_or_else(|| ", sweep `v0 (untracked)`".to_string());
            out.push_str(&format!(
                "- [{tag}] pid `{}` ({}, build `{}`{sweep_note}): last_agent=`{}`, last_seen=`{}`\n",
                srv.pid,
                srv.transport,
                srv.build_id,
                srv.last_agent_id.as_deref().unwrap_or("-"),
                srv.last_seen_at
            ));
        }
    }
    if let Some(ref warn) = u.hooks_warning {
        out.push_str(&format!("\n- WARNING: {warn}\n"));
    }
    if !u.untracked_mcp_servers.is_empty() {
        out.push_str(&format!(
            "\n### Untracked MCP Server Processes ({})\n",
            u.untracked_mcp_servers.len()
        ));
        for p in &u.untracked_mcp_servers {
            out.push_str(&format!(
                "- [{}] pid `{}` (started `{}`): `{}`\n",
                p.status, p.pid, p.started_at, p.command
            ));
        }
    }
    if u.dry_run && !u.planned_notifications.is_empty() {
        out.push_str(&format!(
            "\n- Dry-run `--notify` would warn ({}): {}\n",
            u.planned_notifications.len(),
            u.planned_notifications.join(", ")
        ));
    }
    out
}

fn format_global_doctor_md(d: &GlobalDoctorReport) -> String {
    let mut out = format!(
        "## parley doctor --global\n\
         - Home: `{}`\n\
         - Binary (`{}`): `{}`\n\n### Harnesses\n",
        d.home_dir,
        d.bin_path,
        if d.bin_installed {
            "installed"
        } else {
            "missing"
        }
    );
    for h in &d.harnesses {
        let hooks_part = if h.harness == "claude-code" {
            match h.hooks_status.as_deref() {
                Some("partial") => {
                    format!(", hooks: partial (missing: {})", h.missing_hooks.join(", "))
                }
                Some("configured") => ", hooks: `true`".to_string(),
                Some("outdated") => {
                    ", hooks: outdated (run `parley setup --hooks-only`)".to_string()
                }
                _ => ", hooks: `false`".to_string(),
            }
        } else {
            String::new()
        };
        out.push_str(&format!(
            "- **{}** (detected: `{}`, mcp: `{}`, skill: `{}`, rule: `{}`{}): `{}`\n",
            h.harness,
            h.detected,
            h.mcp_configured,
            h.skill_installed,
            h.global_rule_installed,
            hooks_part,
            h.config_path
        ));
    }
    out
}
