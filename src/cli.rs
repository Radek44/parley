use crate::brief::format_brief_markdown;
use crate::error::AppError;
use crate::init::{run_init, InitOptions};
use crate::mcp::run_mcp_server;
use crate::model::{FactEvidence, VerifiedCommand};
use crate::setup::{run_global_doctor, run_setup, GlobalDoctorReport, SetupOptions};
use crate::{DoctorReport, Engine, StatusReport};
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
    version,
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

    /// End session cleanly and release active claims
    Leave(LeaveArgs),

    /// Full diagnostic view of sessions, claims, tasks, facts, proposals, and messages
    Status,

    /// Live terminal UI (or one-shot snapshot) to monitor peers, decisions, conversations, and tasks
    Watch(WatchArgs),

    /// Run a command while exclusively holding one or more claims, releasing on exit
    WithLock(WithLockArgs),

    /// Check store, SQLite journal mode, git discovery, and harness integration
    Doctor(DoctorArgs),

    /// Show Parley token spend and positive coordination impact (`--all` across repos)
    Stats(StatsArgs),

    /// Discover Parley-coordinated repositories nearby and across the machine registry
    Discover(DiscoverArgs),

    /// List harness capabilities, specializations, active peers, and workers
    Capabilities,

    /// Delegate work to an agent in another harness (or by capability) in a target workspace
    Spawn(SpawnArgs),

    /// Send a follow-up message to re-trigger a cross-harness worker on its existing session
    Send(SendArgs),

    /// List, inspect logs, or stop cross-harness workers
    Workers(WorkersArgs),

    /// Internal detached worker runner
    #[command(name = "_worker-run", hide = true)]
    WorkerRun(WorkerRunArgs),

    /// Run silent-when-solo harness lifecycle hooks
    Hook(HookArgs),

    /// Start synchronous JSON-RPC 2.0 stdio MCP server
    Mcp,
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
    /// Silent-when-solo SessionStart hook (prints brief only when repo is parley-enabled)
    SessionStart,
    /// Silent-when-solo PreToolUse hook checking conflicting active claims
    PreEdit {
        /// Optional file path being edited (otherwise parsed from stdin JSON tool_input)
        #[arg(long)]
        file: Option<String>,
        /// Exit non-zero when blocked by another peer's exclusive claim
        #[arg(long)]
        block: bool,
    },
    /// Silent-when-solo Stop hook checking unread peer messages or pending handoffs
    Stop,
    /// Silent-when-solo SessionEnd hook leaving the session and releasing claims
    SessionEnd,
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
    #[arg(long)]
    pub dry_run: bool,
    #[arg(long)]
    pub durable: bool,
    #[arg(long)]
    pub hooks: bool,
    #[arg(long)]
    pub skill: bool,
    #[arg(long)]
    pub uninstall: bool,
    #[arg(long)]
    pub purge: bool,
}

#[derive(Debug, Args)]
pub struct BriefArgs {
    #[arg(long, default_value = "full")]
    pub mode: String,
    #[arg(long)]
    pub since_seq: Option<i64>,
    #[arg(long)]
    pub max_tokens: Option<usize>,
    #[arg(long)]
    pub scope: Vec<String>,
    #[arg(long)]
    pub model: Option<String>,
    #[arg(long)]
    pub task: Option<String>,
    #[arg(long)]
    pub summary: Option<String>,
    #[arg(long = "parent")]
    pub parent_agent_id: Option<String>,
    /// Declared role for this session (e.g. reviewer, implementer, architect)
    #[arg(long)]
    pub role: Option<String>,
    /// Declared specialization/capability tags (repeatable)
    #[arg(long = "capability")]
    pub capabilities: Vec<String>,
    /// Advance read cursor (default: true)
    #[arg(long, conflicts_with = "no_ack")]
    pub ack: bool,
    /// Do not advance read cursor
    #[arg(long)]
    pub no_ack: bool,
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
    pub role: Option<String>,
    #[arg(long = "capability")]
    pub capabilities: Vec<String>,
    #[arg(long)]
    pub ttl: Option<i64>,
}

#[derive(Debug, Args)]
pub struct SpawnArgs {
    /// Target harness (`claude-code`, `codex`, `antigravity`, `cursor`, or custom profile)
    #[arg(long = "to", alias = "target-harness")]
    pub to_harness: Option<String>,
    /// Auto-select harness matching this capability (e.g. `debugging`, `tests`, `browser-qa`)
    #[arg(long)]
    pub capability: Option<String>,
    /// Target directory or worktree where the worker executes
    #[arg(long)]
    pub workspace: Option<PathBuf>,
    /// Custom agent_id for the spawned worker
    #[arg(long = "id")]
    pub worker_agent_id: Option<String>,
    /// Role label for the worker
    #[arg(long)]
    pub role: Option<String>,
    /// Declared capability tags for the worker (repeatable)
    #[arg(long = "worker-capability")]
    pub worker_capabilities: Vec<String>,
    /// Model override for the target harness
    #[arg(long)]
    pub model: Option<String>,
    /// Link worker to an existing task ID
    #[arg(long)]
    pub task: Option<String>,
    /// Create/reuse an isolated sibling git worktree on this branch
    #[arg(long)]
    pub worktree_branch: Option<String>,
    /// Permission/sandbox mode passed to the harness driver
    #[arg(long)]
    pub permission_mode: Option<String>,
    /// Force queued task+message mode instead of spawning a subprocess
    #[arg(long)]
    pub queue: bool,
    /// Block until turn 1 finishes and print worker output
    #[arg(long)]
    pub wait: bool,
    /// Prompt instructing the delegated worker
    #[arg(required = true)]
    pub prompt: Vec<String>,
}

#[derive(Debug, Args)]
pub struct SendArgs {
    /// Worker ID or worker agent_id
    pub worker: String,
    /// Block until the re-triggered turn finishes
    #[arg(long)]
    pub wait: bool,
    /// Follow-up message/instruction sent to the worker
    #[arg(required = true)]
    pub message: Vec<String>,
}

#[derive(Debug, Args)]
pub struct WorkersArgs {
    /// Include stopped workers
    #[arg(long)]
    pub all: bool,
    /// Terminate and release a running/idle worker by ID or agent_id
    #[arg(long)]
    pub stop: Option<String>,
    /// Print recent runner log output for a worker ID or agent_id
    #[arg(long)]
    pub logs: Option<String>,
}

#[derive(Debug, Args)]
pub struct WorkerRunArgs {
    #[arg(long)]
    pub worker_id: String,
    #[arg(long)]
    pub prompt_file: PathBuf,
    #[arg(long)]
    pub config_dir: Option<PathBuf>,
    #[arg(long)]
    pub resume: bool,
}

#[derive(Debug, Args)]
pub struct ClaimArgs {
    #[arg(required = true)]
    pub globs: Vec<String>,
    #[arg(long, default_value = "exclusive")]
    pub mode: String,
    #[arg(long)]
    pub intent: Option<String>,
    #[arg(long)]
    pub ttl: Option<i64>,
    #[arg(long)]
    pub force: bool,
    #[arg(long)]
    pub strict: bool,
    #[arg(long)]
    pub check_only: bool,
}

#[derive(Debug, Args)]
pub struct ReleaseArgs {
    pub globs: Vec<String>,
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
        #[arg(long)]
        id: Option<String>,
        #[arg(long, default_value = "task")]
        kind: String,
        #[arg(long)]
        title: String,
        #[arg(long, default_value = "open")]
        status: String,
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
        allow_secret_like: bool,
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
        allow_secret_like: bool,
    },
    List {
        #[arg(long)]
        all: bool,
    },
}

#[derive(Debug, Args)]
pub struct FactArgs {
    pub key: String,
    pub statement: String,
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
    #[arg(long)]
    pub pinned: bool,
    #[arg(long)]
    pub durable: bool,
    #[arg(long)]
    pub allow_secret_like: bool,
}

#[derive(Debug, Args)]
pub struct MsgArgs {
    #[arg(required = true)]
    pub body: Vec<String>,
    #[arg(long = "to")]
    pub to: Vec<String>,
    #[arg(long, default_value = "info")]
    pub kind: String,
    #[arg(long = "ref")]
    pub refs: Vec<String>,
    #[arg(long)]
    pub thread: Option<String>,
    #[arg(long)]
    pub reply_to: Option<String>,
    #[arg(long)]
    pub allow_secret_like: bool,
}

#[derive(Debug, Args)]
pub struct ProposeArgs {
    #[command(subcommand)]
    pub sub: ProposeSubcommand,
}

#[derive(Debug, Subcommand)]
pub enum ProposeSubcommand {
    Create {
        #[arg(long)]
        key: Option<String>,
        #[arg(long)]
        title: String,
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
        #[arg(long)]
        stance: String,
        #[arg(long)]
        note: Option<String>,
        #[arg(long)]
        escalate: bool,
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
    #[arg(long)]
    pub thread: Option<String>,
    #[arg(long)]
    pub since_seq: Option<i64>,
    #[arg(long, default_value_t = 30)]
    pub timeout: u64,
    #[arg(long = "watch-glob")]
    pub watch_globs: Vec<String>,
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
        #[arg(long)]
        to: Option<String>,
        #[arg(long)]
        task: Option<String>,
        #[arg(long)]
        summary: String,
        #[arg(long = "changed-file")]
        changed_files: Vec<String>,
        #[arg(long = "verified-cmd")]
        verified_cmds: Vec<String>,
        #[arg(long, default_value_t = 0)]
        verified_exit: i32,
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
    },
    Accept {
        id: String,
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
    /// Optional intent recorded on the temporary lock
    #[arg(long)]
    pub intent: Option<String>,
    /// Command and arguments to run after `--`
    #[arg(last = true, required = true)]
    pub command: Vec<String>,
}

#[derive(Debug, Args)]
pub struct PromoteArgs {
    pub id: String,
}

#[derive(Debug, Args)]
pub struct LeaveArgs {
    #[arg(long)]
    pub summary: Option<String>,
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
            let cfg = crate::config::Config::load(Some(cwd)).unwrap_or_default();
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
            let out = match args.sub {
                HookSubcommand::SessionStart => {
                    crate::hook::run_hook_session_start(cwd, store, agent, harness)?
                }
                HookSubcommand::PreEdit { file, block } => crate::hook::run_hook_pre_edit(
                    cwd,
                    store,
                    agent,
                    harness,
                    file.as_deref(),
                    block,
                )?,
                HookSubcommand::Stop => crate::hook::run_hook_stop(cwd, store, agent, harness)?,
                HookSubcommand::SessionEnd => {
                    crate::hook::run_hook_session_end(cwd, store, agent, harness)?
                }
            };
            return Ok(out);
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
        Commands::Mcp => {
            run_mcp_server(
                cwd,
                cli.store.as_deref(),
                cli.agent.as_deref(),
                cli.harness.as_deref(),
            )?;
            return Ok(String::new());
        }
        _ => {}
    }

    let engine = Engine::open_for_cli(cwd, cli.store.as_deref())?;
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
            )?;
            let _ = engine.set_profile(agent, harness, args.role.as_deref(), &args.capabilities);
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
            )?;
            if args.role.is_some() || !args.capabilities.is_empty() {
                engine.set_profile(agent, harness, args.role.as_deref(), &args.capabilities)?;
                if args.role.is_some() {
                    sess.role = args.role;
                }
                if !args.capabilities.is_empty() {
                    sess.capabilities = args.capabilities;
                }
            }
            let rendered = format_output(cli.format, &sess, || {
                format!(
                    "Joined session `{}` (harness: {}, branch: {}, lease_expires_at: {})\n",
                    sess.agent_id,
                    sess.harness,
                    sess.branch.as_deref().unwrap_or("-"),
                    sess.lease_expires_at
                )
            })?;
            record_cli_simple(&engine, agent, harness, "cli.join", &rendered, "ok", &[]);
            Ok(rendered)
        }
        Commands::Claim(args) => {
            let res = match engine.claim(
                agent,
                harness,
                args.globs,
                args.mode,
                args.intent,
                args.ttl,
                args.force,
                args.strict,
                args.check_only,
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
                    out.push_str(&format!(
                        "Claim `{}` [{}] acquired for `{}`\n",
                        c.id,
                        c.mode,
                        c.globs.join(", ")
                    ));
                } else {
                    out.push_str("Claim check completed.\n");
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
            Ok(rendered)
        }
        Commands::Release(args) => {
            if !args.all && args.globs.is_empty() {
                return Err(AppError::InvalidInput(
                    "pass one or more globs or `--all` to release claims".into(),
                ));
            }
            let globs = if args.globs.is_empty() {
                None
            } else {
                Some(args.globs)
            };
            let released = engine.release(agent, harness, globs, args.all)?;
            let payload = serde_json::json!({ "released_ids": released });
            let rendered = format_output(cli.format, &payload, || {
                format!("Released {} claim(s).\n", released.len())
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
                allow_secret_like,
            } => {
                let task = engine.upsert_task(
                    agent,
                    harness,
                    id,
                    Some(kind),
                    Some(title),
                    Some(status),
                    owner,
                    if scope.is_empty() { None } else { Some(scope) },
                    repro_cmd,
                    if depends_on.is_empty() {
                        None
                    } else {
                        Some(depends_on)
                    },
                    acceptance,
                    if doc_ref.is_empty() {
                        None
                    } else {
                        Some(doc_ref)
                    },
                    Some(durable),
                    allow_secret_like,
                )?;
                let rendered = format_output(cli.format, &task, || {
                    format!(
                        "Task `{}` ({}) [{}]: {}\n",
                        task.id, task.kind, task.status, task.title
                    )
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
                allow_secret_like,
            } => {
                let task = engine.upsert_task(
                    agent,
                    harness,
                    Some(id),
                    kind,
                    title,
                    status,
                    owner,
                    if scope.is_empty() { None } else { Some(scope) },
                    repro_cmd,
                    if depends_on.is_empty() {
                        None
                    } else {
                        Some(depends_on)
                    },
                    acceptance,
                    if doc_ref.is_empty() {
                        None
                    } else {
                        Some(doc_ref)
                    },
                    if durable { Some(true) } else { None },
                    allow_secret_like,
                )?;
                let rendered = format_output(cli.format, &task, || {
                    format!(
                        "Task `{}` ({}) [{}]: {}\n",
                        task.id, task.kind, task.status, task.title
                    )
                })?;
                record_cli_simple(&engine, agent, harness, "cli.task", &rendered, "ok", &[]);
                Ok(rendered)
            }
            TaskSubcommand::List { all } => {
                let tasks = engine.store.list_tasks(all)?;
                format_output(cli.format, &tasks, || {
                    if tasks.is_empty() {
                        return "No tasks.\n".to_string();
                    }
                    let mut out = String::new();
                    for t in &tasks {
                        let tag = if t.kind == "request" { "[REQ] " } else { "" };
                        out.push_str(&format!(
                            "- `{}` {tag}[{}] {} (owner: {})\n",
                            t.id,
                            t.status,
                            t.title,
                            t.owner.as_deref().unwrap_or("-")
                        ));
                    }
                    out
                })
            }
        },
        Commands::Fact(args) => {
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
                args.key,
                args.statement,
                args.scope,
                evidence,
                args.doc_refs,
                args.pinned,
                args.durable,
                args.allow_secret_like,
            )?;
            let rendered = format_output(cli.format, &fact, || {
                format!(
                    "Recorded{} fact `{}` (`{}`){}\n",
                    if fact.pinned { " pinned" } else { "" },
                    fact.key,
                    fact.id,
                    fact.supersedes_id
                        .as_deref()
                        .map(|s| format!(" superseding `{s}`"))
                        .unwrap_or_default()
                )
            })?;
            record_cli_simple(&engine, agent, harness, "cli.fact", &rendered, "ok", &[]);
            Ok(rendered)
        }
        Commands::Msg(args) => {
            let body = args.body.join(" ");
            let msg = engine.send_message(
                agent,
                harness,
                args.to,
                args.kind,
                body,
                args.refs,
                args.thread,
                args.reply_to,
                args.allow_secret_like,
            )?;
            let rendered = format_output(cli.format, &msg, || {
                format!(
                    "Sent message #{} [{}] to `{}`{}\n",
                    msg.seq,
                    msg.kind,
                    msg.to.join(", "),
                    msg.thread_id
                        .as_deref()
                        .map(|t| format!(" (thread `{t}`)"))
                        .unwrap_or_default()
                )
            })?;
            record_cli_simple(&engine, agent, harness, "cli.msg", &rendered, "ok", &[]);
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
                        "Proposal `{}` [{}] opened (thread `{}`): {}\n",
                        p.id, p.status, p.thread_id, p.title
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
                allow_secret_like,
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
                    allow_secret_like,
                )?;
                let rendered = format_output(cli.format, &h, || {
                    format!(
                        "Created handoff `{}` (durable: {}): {}\n",
                        h.id, h.durable, h.summary
                    )
                })?;
                record_cli_simple(&engine, agent, harness, "cli.handoff", &rendered, "ok", &[]);
                Ok(rendered)
            }
            HandoffSubcommand::Accept { id } => {
                let caller = engine.identity(agent, harness).ok().map(|(a, _)| a);
                let h = engine.accept_handoff(agent, harness, &id)?;
                let cross_peer = usize::from(caller.as_deref().is_some_and(|a| h.from != a));
                let rendered = format_output(cli.format, &h, || {
                    format!(
                        "Accepted handoff `{}` by `{}`\n",
                        h.id,
                        h.accepted_by.as_deref().unwrap_or("-")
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
        Commands::Leave(args) => {
            let (agent_id, released) = engine.leave(agent, harness, args.summary.as_deref())?;
            let payload = serde_json::json!({
                "agent_id": agent_id,
                "released_claims": released,
                "status": "left"
            });
            let rendered = format_output(cli.format, &payload, || {
                format!("Session `{agent_id}` left ({released} claim(s) released).\n")
            })?;
            record_cli_simple(&engine, agent, harness, "cli.leave", &rendered, "ok", &[]);
            Ok(rendered)
        }
        Commands::Status => {
            let report = engine.status()?;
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
            let intent = args
                .intent
                .unwrap_or_else(|| format!("with-lock: {}", args.command.join(" ")));
            if let Err(err) = engine.claim(
                agent,
                harness,
                args.targets.clone(),
                "exclusive".to_string(),
                Some(intent),
                None,
                false,
                true,
                false,
            ) {
                if let AppError::StrictConflict { ref conflicts, .. } = err {
                    record_cli_simple(
                        &engine,
                        agent,
                        harness,
                        "cli.with_lock",
                        &err.to_string(),
                        "blocked",
                        &[("conflicts_detected", conflicts.len().max(1))],
                    );
                }
                return Err(err);
            }

            let status_res = std::process::Command::new(&args.command[0])
                .args(&args.command[1..])
                .current_dir(cwd)
                .status();

            let _ = engine.release(agent, harness, Some(args.targets), false);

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
        Commands::Capabilities => {
            let report = engine.capabilities()?;
            let rendered = format_output(cli.format, &report, || format_capabilities_md(&report))?;
            record_cli_simple(
                &engine,
                agent,
                harness,
                "cli.capabilities",
                &rendered,
                "ok",
                &[],
            );
            Ok(rendered)
        }
        Commands::Spawn(args) => {
            let worker = engine.spawn_worker(crate::SpawnWorkerRequest {
                agent_override: agent.map(str::to_string),
                harness_override: harness.map(str::to_string),
                target_harness: args.to_harness,
                capability: args.capability,
                workspace: args.workspace.map(|p| p.to_string_lossy().into_owned()),
                agent_id: args.worker_agent_id,
                role: args.role,
                capabilities: args.worker_capabilities,
                model: args.model,
                task_id: args.task,
                worktree_branch: args.worktree_branch,
                permission_mode: args.permission_mode,
                prompt: args.prompt.join(" "),
                queue: args.queue,
                wait: args.wait,
            })?;
            let rendered = format_output(cli.format, &worker, || format_worker_md(&worker))?;
            record_cli_simple(&engine, agent, harness, "cli.spawn", &rendered, "ok", &[]);
            Ok(rendered)
        }
        Commands::Send(args) => {
            let worker = engine.send_worker(
                agent,
                harness,
                &args.worker,
                &args.message.join(" "),
                args.wait,
            )?;
            let rendered = format_output(cli.format, &worker, || format_worker_md(&worker))?;
            record_cli_simple(&engine, agent, harness, "cli.send", &rendered, "ok", &[]);
            Ok(rendered)
        }
        Commands::Workers(args) => {
            if let Some(ref target) = args.stop {
                let stopped = engine.stop_worker(agent, harness, target)?;
                let rendered = format_output(cli.format, &stopped, || format_worker_md(&stopped))?;
                record_cli_simple(&engine, agent, harness, "cli.workers", &rendered, "ok", &[]);
                return Ok(rendered);
            }
            if let Some(ref target) = args.logs {
                let worker = engine.get_worker(target)?.ok_or_else(|| {
                    AppError::InvalidInput(format!("worker `{target}` not found"))
                })?;
                let log_contents = worker
                    .log_path
                    .as_deref()
                    .and_then(|p| std::fs::read_to_string(p).ok())
                    .unwrap_or_else(|| "(no log output yet)\n".to_string());
                let payload = serde_json::json!({ "worker": worker, "log": log_contents });
                return format_output(cli.format, &payload, || log_contents.clone());
            }
            let workers = engine.list_workers(args.all)?;
            let rendered = format_output(cli.format, &workers, || format_workers_md(&workers))?;
            record_cli_simple(&engine, agent, harness, "cli.workers", &rendered, "ok", &[]);
            Ok(rendered)
        }
        Commands::WorkerRun(args) => {
            let prompt = std::fs::read_to_string(&args.prompt_file)?;
            let _ = std::fs::remove_file(&args.prompt_file);
            let _ = engine.run_worker_turn_blocking(
                &args.worker_id,
                &prompt,
                args.resume,
                args.config_dir.as_deref(),
            )?;
            Ok(String::new())
        }
        Commands::Setup(_)
        | Commands::Init(_)
        | Commands::Enable
        | Commands::Disable
        | Commands::Discover(_)
        | Commands::Hook(_)
        | Commands::Mcp => unreachable!(),
    }
}

fn format_capabilities_md(c: &crate::model::CapabilitiesReport) -> String {
    let mut out = String::from("## parley capabilities\n\n### Harness Drivers\n");
    for h in &c.harnesses {
        let bin = h.bin_path.as_deref().unwrap_or("-");
        let caps = if h.capabilities.is_empty() {
            "-".to_string()
        } else {
            h.capabilities.join(", ")
        };
        let notes = h
            .notes
            .as_deref()
            .map(|n| format!(" — {n}"))
            .unwrap_or_default();
        out.push_str(&format!(
            "- **{}** (`{}`, available: `{}`, bin: `{}`) | skills: [{}]{notes}\n",
            h.harness, h.mode, h.available, bin, caps
        ));
    }
    if !c.active_peers.is_empty() {
        out.push_str("\n### Active Peers\n");
        for p in &c.active_peers {
            let role = p.role.as_deref().unwrap_or("-");
            let caps = if p.capabilities.is_empty() {
                "-".to_string()
            } else {
                p.capabilities.join(", ")
            };
            out.push_str(&format!(
                "- `{}` ({}, role: `{}`, skills: [{}], branch: `{}`)\n",
                p.agent_id,
                p.harness,
                role,
                caps,
                p.branch.as_deref().unwrap_or("-")
            ));
        }
    }
    if !c.workers.is_empty() {
        out.push('\n');
        out.push_str(&format_workers_md(&c.workers));
    }
    out
}

fn format_worker_md(w: &crate::model::Worker) -> String {
    let mut out = format!(
        "## Worker `{}` (`{}` | harness: `{}` | status: `{}` | turns: `{}`)\n\
         - Parent: `{}` | Thread: `{}` | Workspace: `{}`\n",
        w.agent_id, w.id, w.harness, w.status, w.turns, w.parent_agent_id, w.thread_id, w.workspace
    );
    if let Some(ref sid) = w.native_session_id {
        out.push_str(&format!("- Native session: `{sid}`\n"));
    }
    if let Some(ref tid) = w.task_id {
        out.push_str(&format!("- Task: `{tid}`\n"));
    }
    if let Some(ref output) = w.last_output {
        out.push_str(&format!("- Last output:\n{}\n", output));
    }
    if let Some(ref err) = w.last_error {
        out.push_str(&format!("- Last error: {err}\n"));
    }
    out
}

fn format_workers_md(workers: &[crate::model::Worker]) -> String {
    if workers.is_empty() {
        return "No managed workers.\n".to_string();
    }
    let mut out = String::from("### Managed Workers\n");
    for w in workers {
        out.push_str(&format!(
            "- `{}` ({}) [{}] turns={} parent=`{}` thread=`{}` ws=`{}`{}\n",
            w.agent_id,
            w.harness,
            w.status,
            w.turns,
            w.parent_agent_id,
            w.thread_id,
            w.workspace,
            w.native_session_id
                .as_deref()
                .map(|s| format!(" session=`{s}`"))
                .unwrap_or_default()
        ));
    }
    out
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
    out.push_str(&format!(
        "## parley status\n- Project ID: `{}`\n- Store: `{}` ({})\n- Branch: `{}`\n- Latest seq: `{}`\n- Token Impact: spend `-{}`, brief_saved `+{}`, modeled_saved `+{}`, est_net `{}`\n",
        s.project_id,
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
    out.push_str(&format!("\n### Sessions ({})\n", s.sessions.len()));
    for sess in &s.sessions {
        out.push_str(&format!(
            "- `{}` [{}] harness={} branch={}\n",
            sess.agent_id,
            sess.status,
            sess.harness,
            sess.branch.as_deref().unwrap_or("-")
        ));
    }
    out.push_str(&format!("\n### Claims ({})\n", s.claims.len()));
    for c in &s.claims {
        out.push_str(&format!(
            "- `{}` [{} {}] by `{}`: `{}`\n",
            c.id,
            c.status,
            c.mode,
            c.agent_id,
            c.globs.join(", ")
        ));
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
    out
}

fn format_doctor_md(d: &DoctorReport) -> String {
    format!(
        "## parley doctor\n\
         - Store OK: `{}`\n\
         - Project ID: `{}`\n\
         - Store Dir: `{}`\n\
         - DB Path: `{}` ({})\n\
         - Git Detected: `{}`\n\
         - Repo Root: `{}`\n\
         - Git Common Dir: `{}`\n\
         - Branch: `{}`\n\
         - Durable `.parley/`: `{}`\n\
         - `.mcp.json`: `{}`\n\
         - Managed `AGENTS.md`: `{}`\n\
         - Claude Hooks: `{}`\n",
        d.ok,
        d.project_id,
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
        d.claude_hooks_configured,
    )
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
            format!(", hooks: `{}`", h.global_hooks_configured)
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
