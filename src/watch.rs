use crate::error::AppError;
use crate::model::{
    ActionRecord, BoardEntry, Handoff, Hold, Message, Proposal, Session, SharedResourceSummary,
    Task,
};
use crate::util::{glob_covers, globs_overlap_with_exclusions, path_matches_globs_with_exclusions};
use crate::WatchSnapshot;
use crossterm::event::{self, Event as TermEvent, KeyCode, KeyEvent, KeyModifiers};
use crossterm::execute;
use crossterm::terminal::{
    disable_raw_mode, enable_raw_mode, EnterAlternateScreen, LeaveAlternateScreen,
};
use ratatui::backend::CrosstermBackend;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{
    Block, Borders, Cell, List, ListItem, ListState, Paragraph, Row, Table, TableState, Wrap,
};
use ratatui::{Frame, Terminal};
use std::collections::BTreeMap;
use std::io::{self, Stdout};
use std::path::Path;
use std::time::{Duration, Instant};

const TAB_LABELS: [&str; 7] = [
    "Overview",
    "Board",
    "Actions",
    "Chat",
    "Proposals",
    "Activity",
    "Holds/Pools",
];

const SEL_STYLE: Style = Style::new()
    .bg(Color::Blue)
    .fg(Color::White)
    .add_modifier(Modifier::BOLD);

struct TerminalGuard {
    terminal: Terminal<CrosstermBackend<Stdout>>,
}

impl TerminalGuard {
    fn enter() -> Result<Self, AppError> {
        enable_raw_mode().map_err(|e| AppError::Internal(anyhow::anyhow!("raw mode: {e}")))?;
        let mut stdout = io::stdout();
        execute!(stdout, EnterAlternateScreen)
            .map_err(|e| AppError::Internal(anyhow::anyhow!("enter alt screen: {e}")))?;
        let backend = CrosstermBackend::new(stdout);
        let mut terminal = Terminal::new(backend)
            .map_err(|e| AppError::Internal(anyhow::anyhow!("init terminal: {e}")))?;
        terminal
            .clear()
            .map_err(|e| AppError::Internal(anyhow::anyhow!("clear terminal: {e}")))?;
        Ok(Self { terminal })
    }
}

impl Drop for TerminalGuard {
    fn drop(&mut self) {
        let _ = disable_raw_mode();
        let _ = execute!(self.terminal.backend_mut(), LeaveAlternateScreen);
        let _ = self.terminal.show_cursor();
    }
}

struct ThreadGroup<'a> {
    name: String,
    latest_seq: i64,
    messages: Vec<&'a Message>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum InputMode {
    Normal,
    Filter,
    ComposeMessage {
        target: String,
    },
    AddTaskNote {
        task_id: String,
    },
    /// Waiting for `y` before a decision is carried out.
    Confirm(Decision),
}

/// A decision taken in the TUI for everyone in the store. It names its record by id, because
/// the lists refresh while the question is open.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Decision {
    Ratify(String),
    Accept(String),
    Dismiss(String),
    ReleaseHold { id: String, target: String },
}

impl Decision {
    fn question(&self) -> String {
        match self {
            Decision::Ratify(id) => format!("Ratify proposal {id}?"),
            Decision::Accept(id) => format!("Accept handoff {id}?"),
            Decision::Dismiss(id) => format!("Dismiss handoff {id}?"),
            Decision::ReleaseHold { target, .. } => format!("Clear the hold on {target}?"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum UiAction {
    None,
    Quit,
    SubmitMessage { target: String, body: String },
    SubmitTaskNote { task_id: String, body: String },
    Decide(Decision),
}

struct WatchState {
    tab: usize,
    selected: [usize; 7],
    detail_scroll: u16,
    show_inactive: bool,
    newest_first: bool,
    filter_query: String,
    input_buf: String,
    input_mode: InputMode,
    toast: Option<(String, Instant)>,
    last_refresh: Instant,
}

impl WatchState {
    fn new() -> Self {
        Self {
            tab: 0,
            selected: [0; 7],
            detail_scroll: 0,
            show_inactive: false,
            newest_first: true,
            filter_query: String::new(),
            input_buf: String::new(),
            input_mode: InputMode::Normal,
            toast: None,
            last_refresh: Instant::now(),
        }
    }

    fn set_tab(&mut self, tab: usize) {
        if self.tab != tab {
            self.tab = tab;
            self.detail_scroll = 0;
        }
    }

    fn set_toast(&mut self, msg: impl Into<String>) {
        self.toast = Some((msg.into(), Instant::now()));
    }

    fn active_toast(&self) -> Option<&str> {
        self.toast
            .as_ref()
            .filter(|(_, ts)| ts.elapsed() < Duration::from_secs(4))
            .map(|(s, _)| s.as_str())
    }
}

/// Renders a non-interactive Markdown summary of the current coordination state.
pub fn render_snapshot_md(snap: &WatchSnapshot) -> String {
    let mut out = String::new();
    let active_peers = snap
        .sessions
        .iter()
        .filter(|s| s.status == "active" || s.status == "stale")
        .count();
    let open_props = snap
        .proposals
        .iter()
        .filter(|p| p.status == "open" || p.status == "needs_human")
        .count();
    let open_reqs = snap
        .tasks
        .iter()
        .filter(|t| t.kind == "request" && t.status != "done" && t.status != "cancelled")
        .count();

    out.push_str(&format!(
        "## parley watch (`{}`)\n- Build: `{}` | Branch: `{}` | Latest seq: `{}` | Active/stale peers: `{}` | Open proposals: `{}` | Open requests: `{}`\n- Store: `{}`\n",
        snap.project_id,
        snap.build_version,
        snap.branch.as_deref().unwrap_or("-"),
        snap.latest_seq,
        active_peers,
        open_props,
        open_reqs,
        snap.store_dir
    ));
    if let Some(ref warn) = snap.mixed_builds_warning {
        out.push_str(&format!("- WARNING: {warn}\n"));
    }
    out.push_str(&format!(
        "- Token Impact (`{}`): spend `{}`, brief_saved `+{}`, modeled_saved `+{}`, est_net `{}`\n",
        snap.telemetry.source,
        crate::telemetry::format_compact_tokens(snap.telemetry.spend.total_tokens as i64),
        crate::telemetry::format_compact_tokens(
            snap.telemetry.impact.brief_compression_saved_tokens as i64
        ),
        crate::telemetry::format_compact_tokens(
            snap.telemetry.impact.modeled_avoided_rework_tokens as i64
        ),
        crate::telemetry::format_compact_tokens(snap.telemetry.estimated_net_tokens),
    ));
    let unclaimed = unclaimed_dirty_files(snap);
    if !unclaimed.is_empty() {
        out.push_str(&format!(
            "- Unclaimed dirty worktree files: `{}`\n",
            unclaimed.join("`, `")
        ));
    }

    let blocked_sessions: Vec<&crate::model::Session> = snap
        .sessions
        .iter()
        .filter(|s| s.status == "blocked")
        .collect();
    if !blocked_sessions.is_empty() {
        out.push_str("\n### Blocked on Human\n");
        for s in blocked_sessions {
            let reason = s
                .blocked_reason
                .as_deref()
                .unwrap_or("waiting on human input");
            let since = s
                .blocked_since
                .as_deref()
                .map(|t| format!(" (since {t})"))
                .unwrap_or_default();
            out.push_str(&format!("- **{}**: {reason}{since}\n", s.agent_id));
        }
    }

    out.push_str("\n### Peers & Claims\n");
    if snap.sessions.is_empty() {
        out.push_str("- (none)\n");
    } else {
        for s in sorted_sessions(&snap.sessions) {
            let claims: Vec<String> = snap
                .claims
                .iter()
                .filter(|c| {
                    c.agent_id == s.agent_id && (c.status == "active" || c.status == "stale")
                })
                .map(|c| {
                    let hb = c
                        .held_by
                        .as_deref()
                        .map(|h| format!(" held_by={h}"))
                        .unwrap_or_default();
                    let cap = c.capacity.map(|n| format!(" cap={n}")).unwrap_or_default();
                    let excl = if c.exclusions.is_empty() {
                        String::new()
                    } else {
                        format!(" excl=[{}]", c.exclusions.join(","))
                    };
                    if c.status == "stale" {
                        format!("{} [{} lapsed{cap}{hb}{excl}]", c.globs.join(","), c.mode)
                    } else {
                        format!("{} [{}{cap}{hb}{excl}]", c.globs.join(","), c.mode)
                    }
                })
                .collect();
            let claim_str = if claims.is_empty() {
                "no active claims".to_string()
            } else {
                claims.join("; ")
            };
            let lag = peer_lag_text(snap, &s.agent_id);
            let parent_note = s
                .parent_agent_id
                .as_deref()
                .map(|p| format!(", parent: `{p}`"))
                .unwrap_or_default();
            let build_note = s
                .build_id
                .as_deref()
                .map(|b| format!(", build: `{b}`"))
                .unwrap_or_default();
            let obs_note = if s.observer { ", observer" } else { "" };
            let blk_note = s
                .blocked_reason
                .as_deref()
                .map(|r| {
                    if s.status == "away" {
                        format!(", away: `{r}`")
                    } else {
                        format!(", blocked: `{r}`")
                    }
                })
                .unwrap_or_default();
            out.push_str(&format!(
                "- **{}** ({}, status: `{}`, lag: `{}`, branch: `{}`{}{}{}{}): {}\n",
                s.agent_id,
                s.harness,
                s.status,
                lag,
                s.branch.as_deref().unwrap_or("-"),
                obs_note,
                blk_note,
                parent_note,
                build_note,
                claim_str
            ));
        }
    }

    if !snap.resource_queues.is_empty() {
        out.push_str("\n### Resource Queues\n");
        for q in &snap.resource_queues {
            out.push_str(&format!(
                "- `{}`: **{}** [{} cap={}]\n",
                q.resource, q.agent_id, q.status, q.capacity
            ));
        }
    }

    if !snap.holds.is_empty() {
        out.push_str("\n### Active Holds\n");
        for h in &snap.holds {
            let until = h
                .until_at
                .as_deref()
                .map(|u| format!(" until `{u}`"))
                .unwrap_or_default();
            out.push_str(&format!(
                "- `{}` on `{}` by **{}**{}: {}\n",
                h.id, h.target, h.holder, until, h.reason
            ));
        }
    }

    if !snap.shared_resources.is_empty() {
        out.push_str("\n### Shared Resources\n");
        for sr in &snap.shared_resources {
            let holders = format_shared_pool_holders(sr, &snap.project_id);
            out.push_str(&format!(
                "- `{}` [{}/{} held]: {} (waiting: {})\n",
                sr.resource,
                sr.holders.len(),
                sr.capacity,
                holders,
                sr.queue.len()
            ));
            for (idx, q) in sr.queue.iter().enumerate() {
                out.push_str(&format!(
                    "  - #{}: **{}**{}\n",
                    idx + 1,
                    q.agent_id,
                    q.intent
                        .as_deref()
                        .map(|i| format!(" ({i})"))
                        .unwrap_or_default()
                ));
            }
        }
    }

    out.push_str("\n### Proposals & Decisions\n");
    if snap.proposals.is_empty() {
        out.push_str("- (none)\n");
    } else {
        for p in sorted_proposals(&snap.proposals) {
            out.push_str(&format!(
                "- `{}` [{}] **{}** (round {}/{}, thread `{}`): [{}]\n",
                p.id,
                p.status,
                p.title,
                p.round,
                p.max_rounds,
                p.thread_id,
                votes_summary(p, &snap.project_id)
            ));
        }
    }

    out.push_str("\n### Pinned & Active Facts\n");
    if snap.facts.is_empty() {
        out.push_str("- (none)\n");
    } else {
        for f in sorted_facts(&snap.facts) {
            let pin = if f.pinned { "[PIN] " } else { "" };
            out.push_str(&format!("- {pin}`{}`: {}\n", f.key, f.statement));
        }
    }

    out.push_str("\n### Tasks & Requests\n");
    if snap.tasks.is_empty() {
        out.push_str("- (none)\n");
    } else {
        let now = chrono::Utc::now();
        for t in sorted_tasks(&snap.tasks) {
            let tag = if t.kind == "request" { "[REQ] " } else { "" };
            let owner = t.owner.as_deref().unwrap_or("unassigned");
            let scope = if t.scope.is_empty() {
                String::new()
            } else {
                format!(" scope=[{}]", t.scope.join(", "))
            };
            let meta = format_task_ext_meta(t, now);
            out.push_str(&format!(
                "- `{}` {tag}[{}] **{}** (owner: {}){scope}{meta}\n",
                t.id, t.status, t.title, owner
            ));
        }
        let dep_graph = render_task_dependency_graph(&snap.tasks);
        if !dep_graph.is_empty() {
            out.push_str("\n### Task Dependency Graph\n");
            out.push_str(&dep_graph);
        }
    }

    if !snap.open_questions.is_empty() {
        out.push_str("\n### Open Questions & Requests\n");
        for q in &snap.open_questions {
            let thread = q
                .thread_id
                .as_deref()
                .map(|t| format!(" thread={t}"))
                .unwrap_or_default();
            out.push_str(&format!(
                "- [#{} {}{}] **{}** -> `{}`: {}\n",
                q.seq,
                q.kind,
                thread,
                q.from,
                q.to.join(", "),
                q.body
            ));
        }
    }

    out.push_str("\n### Recent Conversations\n");
    if snap.messages.is_empty() {
        out.push_str("- (none)\n");
    } else {
        let start = snap.messages.len().saturating_sub(15);
        for m in &snap.messages[start..] {
            let thread = m
                .thread_id
                .as_deref()
                .map(|t| format!(" thread={t}"))
                .unwrap_or_default();
            let tags = crate::brief::format_msg_correction_tags(
                &m.corrects,
                &m.retracts,
                m.corrected_by,
                m.retracted_by,
            );
            out.push_str(&format!(
                "- [#{} {}{}] **{}** -> `{}`: {}{tags}\n",
                m.seq,
                m.kind,
                thread,
                m.from,
                m.to.join(", "),
                m.body
            ));
        }
    }

    if !snap.handoffs.is_empty() {
        out.push_str("\n### Handoffs\n");
        for h in sorted_handoffs(&snap.handoffs) {
            out.push_str(&format!(
                "- `{}` [{}] from **{}**: {}\n",
                h.id, h.status, h.from, h.summary
            ));
        }
    }

    if snap.board.total_open > 0 || !snap.board.columns.is_empty() {
        let cols: Vec<String> = snap
            .board
            .counts
            .iter()
            .map(|(k, v)| format!("{k}={v}"))
            .collect();
        let unatt = if snap.board.unattended_count > 0 {
            format!(", {} unattended", snap.board.unattended_count)
        } else {
            String::new()
        };
        out.push_str(&format!(
            "\n### Task Board ({} open{unatt}: {})\n",
            snap.board.total_open,
            if cols.is_empty() {
                "none".to_string()
            } else {
                cols.join(", ")
            }
        ));
        for col in &snap.board.columns {
            for e in &col.entries {
                if col.status == "done" || col.status == "cancelled" {
                    continue;
                }
                let owner = e.task.owner.as_deref().unwrap_or("unassigned");
                let unatt_badge = if e.unattended { " [UNATTENDED]" } else { "" };
                let note = e
                    .latest_note
                    .as_ref()
                    .map(|n| format!(" — {}: {}", n.author, n.body))
                    .unwrap_or_default();
                out.push_str(&format!(
                    "- `{}` [{}] **{}** (owner: {owner}{unatt_badge}){note}\n",
                    e.task.id, col.status, e.task.title
                ));
            }
        }
    }

    if !snap.recent_actions.is_empty() {
        out.push_str(&format!(
            "\n### Recent External Actions ({})\n",
            snap.recent_actions.len()
        ));
        for a in snap.recent_actions.iter().take(15) {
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
                "- `#{}` `{}` on `{}` by **{}**{tag}{sha}{note}\n",
                a.seq, a.kind, a.target, a.actor
            ));
        }
    }

    if !snap.mcp_servers.is_empty() {
        let outdated_cnt = snap.mcp_servers.iter().filter(|s| !s.up_to_date).count();
        out.push_str(&format!(
            "\n### Live MCP Servers ({}, {} outdated)\n",
            snap.mcp_servers.len(),
            outdated_cnt
        ));
        for srv in &snap.mcp_servers {
            let tag = if srv.up_to_date {
                "current"
            } else {
                "OUTDATED"
            };
            out.push_str(&format!(
                "- pid `{}` ({}, {}, build `{}`): last_agent=`{}`\n",
                srv.pid,
                srv.transport,
                tag,
                srv.build_id,
                srv.last_agent_id.as_deref().unwrap_or("-")
            ));
        }
    }

    if !snap.missing_claude_hooks.is_empty() {
        out.push_str(&format!(
            "\n> WARNING: Claude hooks partial (missing: {}). Run `parley setup --hooks-only` or `parley init --hooks`.\n",
            snap.missing_claude_hooks.join(", ")
        ));
    }

    out
}

fn install_panic_guard() {
    let default_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let _ = disable_raw_mode();
        let _ = execute!(io::stdout(), LeaveAlternateScreen);
        default_hook(info);
    }));
}

/// Runs the interactive terminal UI until the user exits with `q`, `Esc`, or `Ctrl+C`.
pub fn run_watch_tui(engine: &crate::Engine, interval_ms: u64) -> Result<(), AppError> {
    install_panic_guard();

    let mut guard = TerminalGuard::enter()?;
    let refresh_every = Duration::from_millis(interval_ms.max(100));
    let mut state = WatchState::new();
    let mut snap = engine.watch_snapshot(200, 100)?;

    loop {
        clamp_selection(&snap, &mut state);
        guard
            .terminal
            .draw(|f| draw_ui(f, &snap, &state, refresh_every))
            .map_err(|e| AppError::Internal(anyhow::anyhow!("draw tui: {e}")))?;

        let timeout = refresh_every.saturating_sub(state.last_refresh.elapsed());
        if event::poll(timeout).map_err(|e| AppError::Internal(anyhow::anyhow!("poll: {e}")))? {
            if let TermEvent::Key(key) =
                event::read().map_err(|e| AppError::Internal(anyhow::anyhow!("read key: {e}")))?
            {
                if handle_key(key, engine, &mut snap, &mut state)? {
                    break;
                }
            }
        }

        if state.last_refresh.elapsed() >= refresh_every {
            snap = engine.watch_snapshot(200, 100)?;
            state.last_refresh = Instant::now();
        }
    }

    leave_human(engine);
    Ok(())
}

/// Acting in the TUI joins a `human` session; closing the TUI ends it.
fn leave_human(engine: &crate::Engine) {
    let joined = engine
        .store
        .get_session("human")
        .ok()
        .flatten()
        .is_some_and(|s| !matches!(s.status.as_str(), "left" | "stopped"));
    if joined {
        let _ = engine.leave(Some("human"), Some("human"), None);
    }
}

/// Runs the multi-repository discovery lobby UI (`parley watch --all`), allowing drilling into any repo.
pub fn run_watch_all_tui(cwd: &Path, interval_ms: u64) -> Result<(), AppError> {
    install_panic_guard();

    let mut guard = TerminalGuard::enter()?;
    let refresh_every = Duration::from_millis(interval_ms.max(100));
    let mut projects = crate::registry::discover_projects(cwd, None, true);
    let mut lobby_sel = 0usize;
    let mut lobby_last_refresh = Instant::now();
    let mut lobby_toast: Option<(String, Instant)> = None;
    let mut active_repo: Option<(crate::Engine, WatchSnapshot, WatchState)> = None;

    loop {
        if let Some((ref engine, ref mut snap, ref mut state)) = active_repo {
            clamp_selection(snap, state);
            guard
                .terminal
                .draw(|f| draw_ui(f, snap, state, refresh_every))
                .map_err(|e| AppError::Internal(anyhow::anyhow!("draw tui: {e}")))?;

            let timeout = refresh_every.saturating_sub(state.last_refresh.elapsed());
            let mut close_repo = false;
            if event::poll(timeout).map_err(|e| AppError::Internal(anyhow::anyhow!("poll: {e}")))? {
                if let TermEvent::Key(key) = event::read()
                    .map_err(|e| AppError::Internal(anyhow::anyhow!("read key: {e}")))?
                {
                    if matches!(key.code, KeyCode::Backspace) {
                        close_repo = true;
                    } else if handle_key(key, engine, snap, state)? {
                        leave_human(engine);
                        break;
                    }
                }
            }
            if close_repo {
                leave_human(engine);
                active_repo = None;
                projects = crate::registry::discover_projects(cwd, None, true);
                lobby_last_refresh = Instant::now();
                continue;
            }
            if state.last_refresh.elapsed() >= refresh_every {
                *snap = engine.watch_snapshot(200, 100)?;
                state.last_refresh = Instant::now();
            }
            continue;
        }

        if !projects.is_empty() && lobby_sel >= projects.len() {
            lobby_sel = projects.len() - 1;
        }
        let toast_msg = lobby_toast
            .as_ref()
            .filter(|(_, ts)| ts.elapsed() < Duration::from_secs(4))
            .map(|(s, _)| s.as_str());
        guard
            .terminal
            .draw(|f| draw_lobby_ui(f, cwd, &projects, lobby_sel, toast_msg, refresh_every))
            .map_err(|e| AppError::Internal(anyhow::anyhow!("draw tui: {e}")))?;

        let timeout = refresh_every.saturating_sub(lobby_last_refresh.elapsed());
        if event::poll(timeout).map_err(|e| AppError::Internal(anyhow::anyhow!("poll: {e}")))? {
            if let TermEvent::Key(key) =
                event::read().map_err(|e| AppError::Internal(anyhow::anyhow!("read key: {e}")))?
            {
                if key.modifiers.contains(KeyModifiers::CONTROL)
                    && matches!(key.code, KeyCode::Char('c'))
                {
                    break;
                }
                match key.code {
                    KeyCode::Char('q') | KeyCode::Esc => break,
                    KeyCode::Down | KeyCode::Char('j') => {
                        if !projects.is_empty() && lobby_sel + 1 < projects.len() {
                            lobby_sel += 1;
                        }
                    }
                    KeyCode::Up | KeyCode::Char('k') => {
                        lobby_sel = lobby_sel.saturating_sub(1);
                    }
                    KeyCode::Char('r') => {
                        projects = crate::registry::discover_projects(cwd, None, true);
                        lobby_last_refresh = Instant::now();
                        lobby_toast = Some(("Refreshed repository list".into(), Instant::now()));
                    }
                    KeyCode::Enter => {
                        if let Some(proj) = projects.get(lobby_sel) {
                            match crate::Engine::open(Path::new(&proj.repo_root), None).and_then(
                                |eng| {
                                    let snap = eng.watch_snapshot(200, 100)?;
                                    Ok((eng, snap))
                                },
                            ) {
                                Ok((eng, snap)) => {
                                    active_repo = Some((eng, snap, WatchState::new()));
                                }
                                Err(e) => {
                                    lobby_toast =
                                        Some((format!("Open failed: {e}"), Instant::now()));
                                }
                            }
                        }
                    }
                    _ => {}
                }
            }
        }

        if lobby_last_refresh.elapsed() >= refresh_every {
            projects = crate::registry::discover_projects(cwd, None, true);
            lobby_last_refresh = Instant::now();
        }
    }

    Ok(())
}

fn draw_lobby_ui(
    f: &mut Frame<'_>,
    cwd: &Path,
    projects: &[crate::registry::DiscoveredProject],
    selected: usize,
    toast: Option<&str>,
    refresh_every: Duration,
) {
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(2),
            Constraint::Min(8),
            Constraint::Length(1),
        ])
        .split(f.area());

    let banner = Paragraph::new(vec![
        Line::from(vec![
            Span::styled(
                " parley watch --all ",
                Style::default()
                    .bg(Color::Blue)
                    .fg(Color::White)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::raw(format!(
                "  cwd: {}  |  {} repo(s) discovered  |  poll: {}ms",
                cwd.display(),
                projects.len(),
                refresh_every.as_millis()
            )),
        ]),
        Line::from(toast.map(|t| format!("  ! {t}")).unwrap_or_else(|| {
            "  Select a coordinated repository and press Enter to inspect.".to_string()
        })),
    ]);
    f.render_widget(banner, chunks[0]);

    let rows: Vec<Row> = projects
        .iter()
        .map(|p| {
            Row::new(vec![
                Cell::from(p.repo_root.clone()),
                Cell::from(p.relation.clone()),
                Cell::from(p.branch.as_deref().unwrap_or("-").to_string()),
                Cell::from(p.active_peers.to_string()),
                Cell::from(p.open_proposals.to_string()),
                Cell::from(p.open_tasks.to_string()),
                Cell::from(p.latest_seq.to_string()),
            ])
        })
        .collect();

    let table = Table::new(
        rows,
        [
            Constraint::Min(24),
            Constraint::Length(9),
            Constraint::Length(16),
            Constraint::Length(6),
            Constraint::Length(9),
            Constraint::Length(6),
            Constraint::Length(6),
        ],
    )
    .header(
        Row::new(vec![
            "Repo",
            "Relation",
            "Branch",
            "Peers",
            "Proposals",
            "Tasks",
            "Seq",
        ])
        .style(
            Style::default()
                .add_modifier(Modifier::BOLD)
                .fg(Color::Cyan),
        ),
    )
    .block(
        Block::default()
            .borders(Borders::ALL)
            .title("Discovered Parley Repositories"),
    )
    .row_highlight_style(SEL_STYLE);

    let mut table_state = TableState::default();
    if !projects.is_empty() {
        table_state.select(Some(selected.min(projects.len() - 1)));
    }
    f.render_stateful_widget(table, chunks[1], &mut table_state);

    let footer = Paragraph::new(
        " ↑/↓ Select  Enter Open repo  Backspace Return to lobby  r Refresh  q/Esc Quit ",
    )
    .style(Style::default().fg(Color::DarkGray));
    f.render_widget(footer, chunks[2]);
}

fn apply_input_key(state: &mut WatchState, key: KeyEvent) -> UiAction {
    if key.modifiers.contains(KeyModifiers::CONTROL) && matches!(key.code, KeyCode::Char('c')) {
        return UiAction::Quit;
    }
    if let InputMode::Confirm(decision) = &state.input_mode {
        let decision = decision.clone();
        state.input_mode = InputMode::Normal;
        if matches!(key.code, KeyCode::Char('y' | 'Y')) {
            return UiAction::Decide(decision);
        }
        state.set_toast("Nothing changed");
        return UiAction::None;
    }
    if key.modifiers.contains(KeyModifiers::CONTROL) && matches!(key.code, KeyCode::Char('u')) {
        state.input_buf.clear();
        if state.input_mode == InputMode::Filter {
            state.filter_query.clear();
        }
        return UiAction::None;
    }
    match key.code {
        KeyCode::Esc => {
            if state.input_mode == InputMode::Filter {
                state.filter_query.clear();
            }
            state.input_mode = InputMode::Normal;
            state.input_buf.clear();
            UiAction::None
        }
        KeyCode::Enter => {
            let text = state.input_buf.trim().to_string();
            let mode = std::mem::replace(&mut state.input_mode, InputMode::Normal);
            state.input_buf.clear();
            match mode {
                InputMode::Filter => {
                    state.filter_query = text;
                    UiAction::None
                }
                InputMode::ComposeMessage { target } => {
                    if text.is_empty() {
                        UiAction::None
                    } else {
                        UiAction::SubmitMessage { target, body: text }
                    }
                }
                InputMode::AddTaskNote { task_id } => {
                    if text.is_empty() {
                        UiAction::None
                    } else {
                        UiAction::SubmitTaskNote {
                            task_id,
                            body: text,
                        }
                    }
                }
                InputMode::Normal | InputMode::Confirm(_) => UiAction::None,
            }
        }
        KeyCode::Backspace => {
            state.input_buf.pop();
            if state.input_mode == InputMode::Filter {
                state.filter_query = state.input_buf.trim().to_string();
            }
            UiAction::None
        }
        KeyCode::Char(c)
            if !key
                .modifiers
                .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) =>
        {
            state.input_buf.push(c);
            if state.input_mode == InputMode::Filter {
                state.filter_query = state.input_buf.trim().to_string();
            }
            UiAction::None
        }
        _ => UiAction::None,
    }
}

fn default_message_target(snap: &WatchSnapshot, state: &WatchState) -> String {
    match state.tab {
        0 => {
            let peers = filtered_sessions(snap, state);
            peers
                .get(state.selected[0])
                .map(|s| format!("@{}", s.agent_id))
                .unwrap_or_else(|| "#all".to_string())
        }
        1 => {
            let entries = filtered_board_entries(snap, state);
            entries
                .get(state.selected[1])
                .and_then(|e| e.task.owner.as_deref())
                .map(|o| format!("@{}", o.trim_start_matches('@')))
                .unwrap_or_else(|| "#all".to_string())
        }
        3 => {
            let threads = filtered_threads(snap, state);
            threads
                .get(state.selected[3])
                .filter(|t| t.name != "(general)")
                .map(|t| format!("thread:{}", t.name))
                .unwrap_or_else(|| "#all".to_string())
        }
        _ => "#all".to_string(),
    }
}

fn handle_key(
    key: KeyEvent,
    engine: &crate::Engine,
    snap: &mut WatchSnapshot,
    state: &mut WatchState,
) -> Result<bool, AppError> {
    if state.input_mode != InputMode::Normal {
        match apply_input_key(state, key) {
            UiAction::Quit => return Ok(true),
            UiAction::None => {
                clamp_selection(snap, state);
                return Ok(false);
            }
            UiAction::SubmitMessage { target, body } => {
                let (to, thread_id) = if let Some(tid) = target.strip_prefix("thread:") {
                    (vec!["#all".to_string()], Some(tid.to_string()))
                } else {
                    (vec![target.clone()], None)
                };
                engine.send_message(
                    Some("human"),
                    Some("human"),
                    to,
                    "info".to_string(),
                    body,
                    Vec::new(),
                    thread_id,
                    None,
                    false,
                )?;
                *snap = engine.watch_snapshot(200, 100)?;
                state.last_refresh = Instant::now();
                clamp_selection(snap, state);
                state.set_toast(format!("Sent message to {target}"));
                return Ok(false);
            }
            UiAction::SubmitTaskNote { task_id, body } => {
                engine.add_task_note(Some("human"), Some("human"), &task_id, &body, false)?;
                *snap = engine.watch_snapshot(200, 100)?;
                state.last_refresh = Instant::now();
                clamp_selection(snap, state);
                state.set_toast(format!("Added note to `{task_id}`"));
                return Ok(false);
            }
            UiAction::Decide(decision) => {
                match carry_out(engine, &decision) {
                    Ok(done) => state.set_toast(done),
                    // An agent may have settled the same record in the meantime.
                    Err(e) => state.set_toast(format!("Not done: {e}")),
                }
                *snap = engine.watch_snapshot(200, 100)?;
                state.last_refresh = Instant::now();
                clamp_selection(snap, state);
                return Ok(false);
            }
        }
    }

    if key.modifiers.contains(KeyModifiers::CONTROL) && matches!(key.code, KeyCode::Char('c')) {
        return Ok(true);
    }
    if key.modifiers.contains(KeyModifiers::CONTROL) && matches!(key.code, KeyCode::Char('d')) {
        state.detail_scroll = state.detail_scroll.saturating_add(8);
        return Ok(false);
    }
    if key.modifiers.contains(KeyModifiers::CONTROL) && matches!(key.code, KeyCode::Char('u')) {
        state.detail_scroll = state.detail_scroll.saturating_sub(8);
        return Ok(false);
    }

    match key.code {
        KeyCode::Char('q') => return Ok(true),
        KeyCode::Esc => {
            if !state.filter_query.is_empty() {
                state.filter_query.clear();
                clamp_selection(snap, state);
                state.set_toast("Cleared filter");
            } else {
                return Ok(true);
            }
        }
        KeyCode::Char('1') => state.set_tab(0),
        KeyCode::Char('2') => state.set_tab(1),
        KeyCode::Char('3') => state.set_tab(2),
        KeyCode::Char('4') => state.set_tab(3),
        KeyCode::Char('5') => state.set_tab(4),
        KeyCode::Char('6') => state.set_tab(5),
        KeyCode::Char('7') => state.set_tab(6),
        KeyCode::Tab | KeyCode::Right => state.set_tab((state.tab + 1) % TAB_LABELS.len()),
        KeyCode::BackTab | KeyCode::Left => {
            state.set_tab((state.tab + TAB_LABELS.len() - 1) % TAB_LABELS.len());
        }
        KeyCode::Char('/') => {
            state.input_buf = state.filter_query.clone();
            state.input_mode = InputMode::Filter;
        }
        KeyCode::Char('m') => {
            let target = default_message_target(snap, state);
            state.input_buf.clear();
            state.input_mode = InputMode::ComposeMessage { target };
        }
        KeyCode::Char('n') => {
            if state.tab == 1 {
                let entries = filtered_board_entries(snap, state);
                if let Some(entry) = entries.get(state.selected[1]) {
                    state.input_buf.clear();
                    state.input_mode = InputMode::AddTaskNote {
                        task_id: entry.task.id.clone(),
                    };
                } else {
                    state.set_toast("No task selected");
                }
            } else {
                state.set_toast("Switch to Board [2] and select a task to add a note");
            }
        }
        KeyCode::Down | KeyCode::Char('j') => {
            let max_len = current_list_len(snap, state);
            if max_len > 0 && state.selected[state.tab] + 1 < max_len {
                state.selected[state.tab] += 1;
                state.detail_scroll = 0;
            }
        }
        KeyCode::Up | KeyCode::Char('k') => {
            if state.selected[state.tab] > 0 {
                state.selected[state.tab] -= 1;
                state.detail_scroll = 0;
            }
        }
        KeyCode::Char('J') | KeyCode::PageDown => {
            state.detail_scroll = state.detail_scroll.saturating_add(5);
        }
        KeyCode::Char('K') | KeyCode::PageUp => {
            state.detail_scroll = state.detail_scroll.saturating_sub(5);
        }
        KeyCode::Char('g') | KeyCode::Home => {
            state.detail_scroll = 0;
        }
        KeyCode::Char('h') => {
            state.show_inactive = !state.show_inactive;
            clamp_selection(snap, state);
            state.detail_scroll = 0;
            state.set_toast(if state.show_inactive {
                "Showing all historical peers & completed tasks"
            } else {
                "Hiding left/done history (press h to toggle)"
            });
        }
        KeyCode::Char('o') => {
            state.newest_first = !state.newest_first;
            state.detail_scroll = 0;
            state.set_toast(if state.newest_first {
                "Messages ordered newest first"
            } else {
                "Messages ordered oldest first"
            });
        }
        KeyCode::Char('r') => {
            *snap = engine.watch_snapshot(200, 100)?;
            state.last_refresh = Instant::now();
            clamp_selection(snap, state);
            state.set_toast("Snapshot refreshed");
        }
        KeyCode::Char('a') if state.tab == 4 => {
            ask_to_ratify(snap, state);
        }
        KeyCode::Char('A') if state.tab == 5 => {
            ask_about_handoff(snap, state, Decision::Accept);
        }
        KeyCode::Char('d') if state.tab == 5 => {
            ask_about_handoff(snap, state, Decision::Dismiss);
        }
        KeyCode::Char('x') if state.tab == 6 => {
            ask_to_release_hold(snap, state);
        }
        _ => {}
    }
    Ok(false)
}

fn ask_to_ratify(snap: &WatchSnapshot, state: &mut WatchState) {
    let props = filtered_proposals(snap, state);
    let Some(prop) = props.get(state.selected[4]).copied() else {
        state.set_toast("No proposal selected");
        return;
    };
    if prop.status != "open" && prop.status != "needs_human" {
        state.set_toast(format!(
            "Proposal `{}` is already `{}`",
            prop.id, prop.status
        ));
        return;
    }
    state.input_mode = InputMode::Confirm(Decision::Ratify(prop.id.clone()));
}

fn ask_about_handoff(
    snap: &WatchSnapshot,
    state: &mut WatchState,
    decision: fn(String) -> Decision,
) {
    let handoffs = filtered_handoffs(snap, state);
    let Some(handoff) = handoffs.get(state.selected[5]).copied() else {
        state.set_toast("No handoff selected");
        return;
    };
    if handoff.status != "pending" {
        state.set_toast(format!(
            "Handoff `{}` is already `{}`",
            handoff.id, handoff.status
        ));
        return;
    }
    state.input_mode = InputMode::Confirm(decision(handoff.id.clone()));
}

fn ask_to_release_hold(snap: &WatchSnapshot, state: &mut WatchState) {
    let holds = filtered_holds(snap, state);
    let Some(hold) = holds.get(state.selected[6]).copied() else {
        state.set_toast("No hold selected");
        return;
    };
    state.input_mode = InputMode::Confirm(Decision::ReleaseHold {
        id: hold.id.clone(),
        target: hold.target.clone(),
    });
}

/// Carries out a confirmed decision as `human` and says what was done.
fn carry_out(engine: &crate::Engine, decision: &Decision) -> Result<String, AppError> {
    let human = Some("human");
    match decision {
        Decision::Ratify(id) => {
            let outcome = engine.vote_proposal(
                human,
                human,
                id.clone(),
                "agree".to_string(),
                Some("ratified in parley watch TUI".to_string()),
                false,
                true,
                false,
            )?;
            record_human_action(engine, "watch.ratify", "proposals_ratified");
            Ok(match outcome.ratified_fact {
                Some(fact) => format!("Ratified `{id}` -> fact `{}`", fact.key),
                None => format!("Ratified proposal `{id}`"),
            })
        }
        Decision::Accept(id) => {
            engine.accept_handoff(human, human, id, false, None)?;
            record_human_action(engine, "watch.accept_handoff", "handoffs_accepted");
            Ok(format!("Accepted handoff `{id}`"))
        }
        Decision::Dismiss(id) => {
            engine.dismiss_handoff(human, human, id)?;
            Ok(format!("Dismissed handoff `{id}`"))
        }
        Decision::ReleaseHold { id, target } => {
            engine.release_hold(human, human, id)?;
            Ok(format!("Released hold `{id}` ({target})"))
        }
    }
}

/// Decisions taken in the TUI count in `parley stats` like the same decisions taken by an agent.
fn record_human_action(engine: &crate::Engine, op: &str, signal: &str) {
    engine.record_telemetry(
        crate::telemetry::TelemetryRecord::simple(
            "watch",
            op,
            Some("human"),
            Some("human"),
            0,
            0,
            "ok",
        )
        .with_signal(signal, 1),
    );
}

fn current_list_len(snap: &WatchSnapshot, state: &WatchState) -> usize {
    match state.tab {
        0 => filtered_sessions(snap, state).len(),
        1 => filtered_board_entries(snap, state).len(),
        2 => filtered_actions(snap, state).len(),
        3 => filtered_threads(snap, state).len(),
        4 => filtered_proposals(snap, state).len(),
        5 => filtered_handoffs(snap, state).len(),
        6 => filtered_holds(snap, state).len(),
        _ => 0,
    }
}

fn clamp_selection(snap: &WatchSnapshot, state: &mut WatchState) {
    let lens = [
        filtered_sessions(snap, state).len(),
        filtered_board_entries(snap, state).len(),
        filtered_actions(snap, state).len(),
        filtered_threads(snap, state).len(),
        filtered_proposals(snap, state).len(),
        filtered_handoffs(snap, state).len(),
        filtered_holds(snap, state).len(),
    ];
    for (selected, len) in state.selected.iter_mut().zip(lens) {
        if len == 0 {
            *selected = 0;
        } else if *selected >= len {
            *selected = len - 1;
        }
    }
}

fn draw_ui(f: &mut Frame<'_>, snap: &WatchSnapshot, state: &WatchState, refresh_every: Duration) {
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(1),
            Constraint::Length(1),
            Constraint::Min(8),
            Constraint::Length(1),
        ])
        .split(f.area());

    render_header(f, chunks[0], snap, state, refresh_every);
    render_tabs(f, chunks[1], snap, state);

    match state.tab {
        0 => render_overview(f, chunks[2], snap, state),
        1 => render_board(f, chunks[2], snap, state),
        2 => render_actions(f, chunks[2], snap, state),
        3 => render_conversations(f, chunks[2], snap, state),
        4 => render_proposals(f, chunks[2], snap, state),
        5 => render_handoffs_events(f, chunks[2], snap, state),
        6 => render_holds_and_pools(f, chunks[2], snap, state),
        _ => {}
    }

    render_footer(f, chunks[3], state);
}

fn pane_block<'a>(title: impl Into<String>) -> Block<'a> {
    Block::default()
        .borders(Borders::ALL)
        .border_style(Style::default().fg(Color::Gray))
        .title(Span::styled(
            format!(" {} ", title.into()),
            Style::default()
                .fg(Color::Cyan)
                .add_modifier(Modifier::BOLD),
        ))
}

fn render_header(
    f: &mut Frame<'_>,
    area: Rect,
    snap: &WatchSnapshot,
    state: &WatchState,
    refresh_every: Duration,
) {
    let active_peers = snap
        .sessions
        .iter()
        .filter(|s| is_agent(s) && (s.status == "active" || s.status == "stale"))
        .count();
    let needs_human = snap
        .proposals
        .iter()
        .filter(|p| p.status == "needs_human")
        .count();
    let open_props = snap.proposals.iter().filter(|p| p.status == "open").count();
    let open_reqs = snap
        .tasks
        .iter()
        .filter(|t| t.kind == "request" && t.status != "done" && t.status != "cancelled")
        .count();
    let unclaimed_cnt = unclaimed_dirty_files(snap).len();

    let mut spans = vec![
        Span::styled(
            " PARLEY ",
            Style::default()
                .fg(Color::Black)
                .bg(Color::Cyan)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(
            format!(
                " {} · {} · seq #{}  ",
                snap.project_id,
                snap.branch.as_deref().unwrap_or("-"),
                snap.latest_seq
            ),
            Style::default().add_modifier(Modifier::BOLD),
        ),
        Span::styled(
            format!("● {active_peers} active  "),
            Style::default().fg(if active_peers > 0 {
                Color::Green
            } else {
                Color::Gray
            }),
        ),
        Span::styled(
            format!("▲ {open_props} prop  "),
            Style::default().fg(if open_props > 0 {
                Color::Cyan
            } else {
                Color::Gray
            }),
        ),
        Span::styled(
            format!("◆ {open_reqs} req  "),
            Style::default().fg(if open_reqs > 0 {
                Color::Magenta
            } else {
                Color::Gray
            }),
        ),
        Span::styled(
            format!(
                "tok:{} / +{} (net {})  ",
                crate::telemetry::format_compact_tokens(snap.telemetry.spend.total_tokens as i64),
                crate::telemetry::format_compact_tokens(
                    snap.telemetry.impact.estimated_total_saved_tokens as i64
                ),
                crate::telemetry::format_compact_tokens(snap.telemetry.estimated_net_tokens),
            ),
            Style::default().fg(if snap.telemetry.estimated_net_tokens >= 0 {
                Color::Green
            } else {
                Color::Yellow
            }),
        ),
    ];
    if needs_human > 0 {
        spans.push(Span::styled(
            format!(" NEEDS_HUMAN:{needs_human} "),
            Style::default()
                .fg(Color::Black)
                .bg(Color::Yellow)
                .add_modifier(Modifier::BOLD),
        ));
        spans.push(Span::raw(" "));
    }
    if unclaimed_cnt > 0 {
        spans.push(Span::styled(
            format!(" UNCLAIMED:{unclaimed_cnt} "),
            Style::default()
                .fg(Color::White)
                .bg(Color::Red)
                .add_modifier(Modifier::BOLD),
        ));
        spans.push(Span::raw(" "));
    }
    if snap.mixed_builds_warning.is_some() {
        spans.push(Span::styled(
            " MIXED_BUILDS ",
            Style::default()
                .fg(Color::Black)
                .bg(Color::Yellow)
                .add_modifier(Modifier::BOLD),
        ));
        spans.push(Span::raw(" "));
    }
    let blocked_cnt = snap
        .sessions
        .iter()
        .filter(|s| s.status == "blocked")
        .count();
    if blocked_cnt > 0 {
        spans.push(Span::styled(
            format!(" BLOCKED:{blocked_cnt} "),
            Style::default()
                .fg(Color::White)
                .bg(Color::Red)
                .add_modifier(Modifier::BOLD),
        ));
        spans.push(Span::raw(" "));
    }
    if snap.board.unattended_count > 0 {
        spans.push(Span::styled(
            format!(" UNATTENDED:{} ", snap.board.unattended_count),
            Style::default()
                .fg(Color::Black)
                .bg(Color::Yellow)
                .add_modifier(Modifier::BOLD),
        ));
        spans.push(Span::raw(" "));
    }
    let outdated_mcp = snap.mcp_servers.iter().filter(|s| !s.up_to_date).count();
    if outdated_mcp > 0 {
        spans.push(Span::styled(
            format!(" OUTDATED_MCP:{outdated_mcp} "),
            Style::default()
                .fg(Color::Black)
                .bg(Color::Yellow)
                .add_modifier(Modifier::BOLD),
        ));
        spans.push(Span::raw(" "));
    }
    if !snap.missing_claude_hooks.is_empty() {
        spans.push(Span::styled(
            " HOOKS_PARTIAL ",
            Style::default()
                .fg(Color::Black)
                .bg(Color::Yellow)
                .add_modifier(Modifier::BOLD),
        ));
        spans.push(Span::raw(" "));
    }
    if !state.filter_query.trim().is_empty() {
        spans.push(Span::styled(
            format!(" filter:`{}` ", state.filter_query),
            Style::default()
                .fg(Color::Black)
                .bg(Color::Magenta)
                .add_modifier(Modifier::BOLD),
        ));
        spans.push(Span::raw(" "));
    }
    spans.push(Span::styled(
        format!(
            "[{}] {}ms",
            if state.show_inactive { "all" } else { "active" },
            refresh_every.as_millis()
        ),
        Style::default().fg(Color::Gray),
    ));

    f.render_widget(Paragraph::new(Line::from(spans)), area);
}

fn render_tabs(f: &mut Frame<'_>, area: Rect, snap: &WatchSnapshot, state: &WatchState) {
    let active_tab = state.tab;
    let thread_cnt = build_threads(&snap.messages).len();
    let open_props = snap
        .proposals
        .iter()
        .filter(|p| p.status == "open" || p.status == "needs_human")
        .count();
    let pending_handoffs = snap
        .handoffs
        .iter()
        .filter(|h| h.status == "pending")
        .count();

    let labels = [
        format!("1 {}", TAB_LABELS[0]),
        format!("2 {} ({})", TAB_LABELS[1], snap.board.total_open),
        format!("3 {} ({})", TAB_LABELS[2], snap.recent_actions.len()),
        format!("4 {} ({})", TAB_LABELS[3], thread_cnt),
        format!(
            "5 {} ({}/{})",
            TAB_LABELS[4],
            open_props,
            snap.proposals.len()
        ),
        format!("6 {} ({}p)", TAB_LABELS[5], pending_handoffs),
        format!(
            "7 {} ({}h/{}p)",
            TAB_LABELS[6],
            snap.holds.len(),
            snap.shared_resources.len()
        ),
    ];

    let mut spans = Vec::new();
    for (i, label) in labels.iter().enumerate() {
        if i > 0 {
            spans.push(Span::styled(" │ ", Style::default().fg(Color::Gray)));
        }
        if i == active_tab {
            spans.push(Span::styled(
                format!(" {label} "),
                Style::default()
                    .fg(Color::Black)
                    .bg(Color::Cyan)
                    .add_modifier(Modifier::BOLD),
            ));
        } else {
            spans.push(Span::styled(
                format!(" {label} "),
                Style::default().fg(Color::Gray),
            ));
        }
    }
    f.render_widget(Paragraph::new(Line::from(spans)), area);
}

fn render_overview(f: &mut Frame<'_>, area: Rect, snap: &WatchSnapshot, state: &WatchState) {
    let rows = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Percentage(48), Constraint::Percentage(52)])
        .split(area);
    let top_cols = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([Constraint::Percentage(55), Constraint::Percentage(45)])
        .split(rows[0]);
    let bot_cols = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([Constraint::Percentage(45), Constraint::Percentage(55)])
        .split(rows[1]);

    // Top-left: Peers & Claims
    let peers = filtered_sessions(snap, state);
    let hidden_cnt = snap
        .sessions
        .iter()
        .filter(|s| is_agent(s))
        .count()
        .saturating_sub(peers.len());
    let peer_title = if hidden_cnt > 0 {
        format!(
            "Peers & Claims ({} shown, {} hidden [h])",
            peers.len(),
            hidden_cnt
        )
    } else {
        format!("Peers & Claims ({})", peers.len())
    };
    let peer_rows: Vec<Row<'_>> = peers
        .iter()
        .enumerate()
        .map(|(i, s)| {
            // A path held through two claims of the same agent is listed once.
            let mut seen_globs: Vec<&str> = Vec::new();
            let claims: Vec<String> = snap
                .claims
                .iter()
                .filter(|c| {
                    c.agent_id == s.agent_id && (c.status == "active" || c.status == "stale")
                })
                .filter_map(|c| {
                    let fresh: Vec<&str> = c
                        .globs
                        .iter()
                        .map(String::as_str)
                        .filter(|g| !seen_globs.contains(g))
                        .collect();
                    if fresh.is_empty() {
                        return None;
                    }
                    seen_globs.extend(fresh.iter().copied());
                    let mode_ch = c.mode.chars().next().unwrap_or('?');
                    Some(if c.status == "stale" {
                        format!("{}[{mode_ch} lapsed]", fresh.join(","))
                    } else {
                        format!("{}[{mode_ch}]", fresh.join(","))
                    })
                })
                .collect();
            let claim_text = if claims.is_empty() {
                "-".to_string()
            } else {
                claims.join(", ")
            };
            let short = short_agent_name(&s.agent_id, &snap.project_id);
            let agent_label = match s.parent_agent_id.as_deref() {
                Some(p) => format!("{short} ↳{}", short_agent_name(p, &snap.project_id)),
                None => short,
            };
            let lag = peer_lag_text(snap, &s.agent_id);
            let row = Row::new(vec![
                Cell::from(truncate_line(&agent_label, 22)),
                Cell::from(s.status.clone()),
                Cell::from(lag),
                Cell::from(claim_text),
            ]);
            if i == state.selected[0] {
                row.style(SEL_STYLE)
            } else {
                row.style(status_style(&s.status))
            }
        })
        .collect();
    let peers_table = Table::new(
        peer_rows,
        [
            Constraint::Length(23),
            Constraint::Length(8),
            Constraint::Length(8),
            Constraint::Min(12),
        ],
    )
    .header(
        Row::new(["Agent", "Status", "Lag", "Active Claims"]).style(
            Style::default()
                .fg(Color::Cyan)
                .add_modifier(Modifier::BOLD),
        ),
    )
    .block(pane_block(peer_title));
    f.render_widget(peers_table, top_cols[0]);

    // Top-right: Needs Attention (Proposals, Incoming Requests, Unclaimed Dirty Files, Top 3 Pending Handoffs)
    let mut urgent_lines: Vec<Line<'_>> = Vec::new();
    // An agent waiting on a permission prompt or on input can only be unblocked by the
    // person reading this panel, so it is the first thing they see.
    for sess in snap
        .sessions
        .iter()
        .filter(|s| is_agent(s) && s.status == "blocked")
    {
        urgent_lines.push(Line::from(vec![
            Span::styled(
                "[BLOCKED] ",
                Style::default().fg(Color::Red).add_modifier(Modifier::BOLD),
            ),
            Span::raw(short_agent_name(&sess.agent_id, &snap.project_id)),
            Span::styled(
                format!(
                    ": {}",
                    truncate_line(
                        sess.blocked_reason.as_deref().unwrap_or("waiting on you"),
                        48
                    )
                ),
                Style::default().fg(Color::Gray),
            ),
        ]));
    }
    // Two agents holding the same path exclusively will overwrite each other unless one
    // of them yields; they were told, and so is the person watching.
    for (paths, owners) in contested_claims(&snap.claims) {
        urgent_lines.push(Line::from(vec![
            Span::styled(
                "[CONTESTED] ",
                Style::default()
                    .fg(Color::LightRed)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::raw(truncate_line(&paths.join(","), 34)),
            Span::styled(
                format!(
                    ": {}",
                    owners
                        .iter()
                        .map(|o| short_agent_name(o, &snap.project_id))
                        .collect::<Vec<_>>()
                        .join(" + ")
                ),
                Style::default().fg(Color::Gray),
            ),
        ]));
    }
    for h in snap.holds.iter().take(4) {
        urgent_lines.push(Line::from(vec![
            Span::styled(
                "[HOLD] ",
                Style::default()
                    .fg(Color::Magenta)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::raw(truncate_line(&h.target, 28)),
            Span::styled(
                format!(
                    " by {}: {}",
                    short_agent_name(&h.holder, &snap.project_id),
                    truncate_line(&h.reason, 36)
                ),
                Style::default().fg(Color::Gray),
            ),
        ]));
    }
    if snap.holds.len() > 4 {
        urgent_lines.push(Line::from(Span::styled(
            format!("  +{} more hold(s) in Tab 7", snap.holds.len() - 4),
            Style::default().fg(Color::Gray),
        )));
    }
    for sr in snap
        .shared_resources
        .iter()
        .filter(|sr| !sr.holders.is_empty() || !sr.queue.is_empty())
    {
        urgent_lines.push(Line::from(vec![
            Span::styled(
                "[POOL] ",
                Style::default()
                    .fg(Color::Cyan)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::raw(format!(
                "{} ({}/{}): ",
                sr.resource,
                sr.holders.len(),
                sr.capacity
            )),
            Span::styled(
                format!(
                    "{} [q={}]",
                    format_shared_pool_holders(sr, &snap.project_id),
                    sr.queue.len()
                ),
                Style::default().fg(Color::Gray),
            ),
        ]));
    }
    for p in sorted_proposals(&snap.proposals)
        .into_iter()
        .filter(|p| p.status == "needs_human" || p.status == "open")
    {
        let badge_color = if p.status == "needs_human" {
            Color::Yellow
        } else {
            Color::Cyan
        };
        urgent_lines.push(Line::from(vec![
            Span::styled(
                format!("[{}] ", p.status.to_uppercase()),
                Style::default()
                    .fg(badge_color)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::raw(truncate_line(&p.title, 48)),
            Span::styled(
                format!(
                    " (r{}/{}, {})",
                    p.round,
                    p.max_rounds,
                    votes_summary(p, &snap.project_id)
                ),
                Style::default().fg(Color::Gray),
            ),
        ]));
    }
    for t in sorted_tasks(&snap.tasks)
        .into_iter()
        .filter(|t| t.kind == "request" && t.status != "done" && t.status != "cancelled")
    {
        urgent_lines.push(Line::from(vec![
            Span::styled(
                "[REQ] ",
                Style::default()
                    .fg(Color::Magenta)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::raw(truncate_line(&t.title, 44)),
            Span::styled(
                format!(" [{}]", t.scope.join(",")),
                Style::default().fg(Color::Gray),
            ),
        ]));
    }
    let unclaimed = unclaimed_dirty_files(snap);
    if !unclaimed.is_empty() {
        urgent_lines.push(Line::from(vec![
            Span::styled(
                "[UNCLAIMED] ",
                Style::default().fg(Color::Red).add_modifier(Modifier::BOLD),
            ),
            Span::raw(truncate_line(&unclaimed.join(", "), 54)),
        ]));
    }
    if snap.board.unattended_count > 0 {
        urgent_lines.push(Line::from(vec![
            Span::styled(
                "[UNATTENDED] ",
                Style::default()
                    .fg(Color::Yellow)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::raw(format!(
                "{} open task(s) need attention (see Board [2])",
                snap.board.unattended_count
            )),
        ]));
    }
    if !snap.missing_claude_hooks.is_empty() {
        urgent_lines.push(Line::from(vec![
            Span::styled(
                "[HOOKS] ",
                Style::default()
                    .fg(Color::Yellow)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::raw(format!(
                "Claude hooks partial (missing: {})",
                snap.missing_claude_hooks.join(", ")
            )),
        ]));
    }
    if !snap.mcp_servers.is_empty() {
        let outdated = snap.mcp_servers.iter().filter(|s| !s.up_to_date).count();
        urgent_lines.push(Line::from(vec![
            Span::styled(
                "[MCP] ",
                Style::default()
                    .fg(if outdated > 0 {
                        Color::Yellow
                    } else {
                        Color::Green
                    })
                    .add_modifier(Modifier::BOLD),
            ),
            Span::raw(format!(
                "{} live server(s), {} outdated",
                snap.mcp_servers.len(),
                outdated
            )),
        ]));
    }
    let pending_handoffs: Vec<&Handoff> = snap
        .handoffs
        .iter()
        .filter(|h| h.status == "pending")
        .collect();
    for h in pending_handoffs.iter().take(3) {
        urgent_lines.push(Line::from(vec![
            Span::styled(
                "[HANDOFF] ",
                Style::default()
                    .fg(Color::Green)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                format!("{}: ", short_agent_name(&h.from, &snap.project_id)),
                Style::default().add_modifier(Modifier::BOLD),
            ),
            Span::raw(truncate_line(&h.summary, 46)),
        ]));
    }
    if pending_handoffs.len() > 3 {
        urgent_lines.push(Line::from(Span::styled(
            format!(
                "  +{} more pending handoff(s) in Tab 6",
                pending_handoffs.len() - 3
            ),
            Style::default().fg(Color::Gray),
        )));
    }
    if urgent_lines.is_empty() {
        urgent_lines.push(Line::from(Span::styled(
            "All clear — no open proposals, requests, or unclaimed files.",
            Style::default().fg(Color::Gray),
        )));
    }
    let urgent = Paragraph::new(urgent_lines)
        .wrap(Wrap { trim: false })
        .block(pane_block("Needs Attention"));
    f.render_widget(urgent, top_cols[1]);

    // Bottom-left: Agreements & Facts (capped 1-line previews, pinned first)
    let facts = sorted_facts(&snap.facts);
    let mut fact_lines: Vec<Line<'_>> = facts
        .iter()
        .map(|fact| {
            let tag = if fact.pinned {
                Span::styled(
                    "[PIN] ",
                    Style::default()
                        .fg(Color::Yellow)
                        .add_modifier(Modifier::BOLD),
                )
            } else {
                Span::styled("[FACT] ", Style::default().fg(Color::Green))
            };
            Line::from(vec![
                tag,
                Span::styled(
                    format!("{}: ", fact.key),
                    Style::default().add_modifier(Modifier::BOLD),
                ),
                Span::raw(truncate_line(&fact.statement, 88)),
            ])
        })
        .collect();
    if fact_lines.is_empty() {
        fact_lines.push(Line::from(Span::styled(
            "No active facts yet.",
            Style::default().fg(Color::Gray),
        )));
    }
    let facts_widget = Paragraph::new(fact_lines)
        .wrap(Wrap { trim: false })
        .block(pane_block(format!("Agreements & Facts ({})", facts.len())));
    f.render_widget(facts_widget, bot_cols[0]);

    // Bottom-right: Latest Conversations (compact 2-line preview, newest first or toggled)
    let recent_start = snap.messages.len().saturating_sub(10);
    let recent_slice: Vec<&Message> = if state.newest_first {
        snap.messages[recent_start..].iter().rev().collect()
    } else {
        snap.messages[recent_start..].iter().collect()
    };
    let mut msg_lines: Vec<Line<'_>> = Vec::new();
    for m in recent_slice {
        msg_lines.push(format_message_header_line(m, &snap.project_id));
        msg_lines.push(Line::from(format!("  {}", truncate_line(&m.body, 110))));
        msg_lines.push(Line::from(""));
    }
    if msg_lines.is_empty() {
        msg_lines.push(Line::from(Span::styled(
            "No messages recorded yet.",
            Style::default().fg(Color::Gray),
        )));
    }
    let msgs_widget = Paragraph::new(msg_lines)
        .wrap(Wrap { trim: false })
        .block(pane_block(format!(
            "Latest Messages ({}, {})",
            snap.messages.len(),
            if state.newest_first {
                "newest first"
            } else {
                "oldest first"
            }
        )));
    f.render_widget(msgs_widget, bot_cols[1]);
}

fn render_conversations(f: &mut Frame<'_>, area: Rect, snap: &WatchSnapshot, state: &WatchState) {
    let cols = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([Constraint::Percentage(30), Constraint::Percentage(70)])
        .split(area);

    let threads = filtered_threads(snap, state);
    let selected = state.selected[3];
    let items: Vec<ListItem<'_>> = threads
        .iter()
        .enumerate()
        .map(|(i, t)| {
            let last_actor = t
                .messages
                .last()
                .map(|m| short_agent_name(&m.from, &snap.project_id))
                .unwrap_or_else(|| "-".to_string());
            let line = Line::from(vec![
                Span::styled(
                    format!("{} ", truncate_line(&t.name, 22)),
                    Style::default().add_modifier(Modifier::BOLD),
                ),
                Span::styled(
                    format!("({} · {})", t.messages.len(), last_actor),
                    Style::default().fg(if i == selected {
                        Color::White
                    } else {
                        Color::Gray
                    }),
                ),
            ]);
            ListItem::new(line)
        })
        .collect();

    let mut list_state = ListState::default();
    if !threads.is_empty() {
        list_state.select(Some(selected.min(threads.len() - 1)));
    }
    let thread_list = List::new(items)
        .highlight_style(SEL_STYLE)
        .block(pane_block(format!("Threads ({})", threads.len())));
    f.render_stateful_widget(thread_list, cols[0], &mut list_state);

    let mut detail_lines: Vec<Line<'_>> = Vec::new();
    if let Some(thread) = threads.get(selected) {
        let msgs: Vec<&Message> = if state.newest_first {
            thread.messages.iter().copied().rev().collect()
        } else {
            thread.messages.clone()
        };
        for m in msgs {
            detail_lines.push(format_message_header_line(m, &snap.project_id));
            let superseded = m.corrected_by.is_some() || m.retracted_by.is_some();
            for body_line in m.body.lines() {
                if superseded {
                    detail_lines.push(Line::from(Span::styled(
                        format!("  {body_line}"),
                        Style::default().fg(Color::DarkGray),
                    )));
                } else {
                    detail_lines.push(Line::from(format!("  {body_line}")));
                }
            }
            detail_lines.push(Line::from(""));
        }
    } else {
        detail_lines.push(Line::from(Span::styled(
            "No messages recorded yet.",
            Style::default().fg(Color::Gray),
        )));
    }
    let order_label = if state.newest_first {
        "newest first [o]"
    } else {
        "oldest first [o]"
    };
    let title = threads
        .get(selected)
        .map(|t| format!("Thread `{}` ({order_label})", t.name))
        .unwrap_or_else(|| "Messages".to_string());
    let detail = Paragraph::new(detail_lines)
        .wrap(Wrap { trim: false })
        .scroll((state.detail_scroll, 0))
        .block(pane_block(title));
    f.render_widget(detail, cols[1]);
}

fn render_proposals(f: &mut Frame<'_>, area: Rect, snap: &WatchSnapshot, state: &WatchState) {
    let cols = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([Constraint::Percentage(42), Constraint::Percentage(58)])
        .split(area);

    let props = filtered_proposals(snap, state);
    let selected = state.selected[4];
    let items: Vec<ListItem<'_>> = props
        .iter()
        .enumerate()
        .map(|(i, p)| {
            let color = if i == selected {
                Color::White
            } else {
                match p.status.as_str() {
                    "needs_human" => Color::Yellow,
                    "open" => Color::Cyan,
                    "ratified" => Color::Green,
                    _ => Color::Gray,
                }
            };
            ListItem::new(Line::from(vec![
                Span::styled(
                    format!("[{}] ", p.status),
                    Style::default().fg(color).add_modifier(Modifier::BOLD),
                ),
                Span::raw(format!(
                    "{} (r{}/{})",
                    truncate_line(&p.title, 44),
                    p.round,
                    p.max_rounds
                )),
            ]))
        })
        .collect();

    let mut list_state = ListState::default();
    if !props.is_empty() {
        list_state.select(Some(selected.min(props.len() - 1)));
    }
    let prop_list = List::new(items)
        .highlight_style(SEL_STYLE)
        .block(pane_block(format!("Proposals ({})", props.len())));
    f.render_stateful_widget(prop_list, cols[0], &mut list_state);

    let detail_lines = if let Some(p) = props.get(selected).copied() {
        let mut lines = vec![
            Line::from(vec![
                Span::styled(
                    "Title: ",
                    Style::default()
                        .fg(Color::Cyan)
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled(
                    p.title.clone(),
                    Style::default().add_modifier(Modifier::BOLD),
                ),
            ]),
            Line::from(vec![
                Span::styled("ID: ", Style::default().fg(Color::Gray)),
                Span::raw(format!("{}   ", p.id)),
                Span::styled("Status: ", Style::default().fg(Color::Gray)),
                Span::styled(
                    p.status.clone(),
                    status_style(&p.status).add_modifier(Modifier::BOLD),
                ),
            ]),
            Line::from(Span::styled(
                format!(
                    "Author: {}   Key: {}   Thread: {}   Round: {}/{}",
                    p.author,
                    p.key.as_deref().unwrap_or("-"),
                    p.thread_id,
                    p.round,
                    p.max_rounds
                ),
                Style::default().fg(Color::Gray),
            )),
            Line::from(Span::styled(
                format!(
                    "Scope: {}",
                    if p.scope.is_empty() {
                        "-".to_string()
                    } else {
                        p.scope.join(", ")
                    }
                ),
                Style::default().fg(Color::Gray),
            )),
            Line::from(""),
            Line::from(Span::styled(
                "Specification:",
                Style::default()
                    .fg(Color::Cyan)
                    .add_modifier(Modifier::BOLD),
            )),
        ];
        for body_line in p.body.lines() {
            lines.push(Line::from(body_line.to_string()));
        }
        lines.push(Line::from(""));
        lines.push(Line::from(Span::styled(
            format!("Votes ({}):", p.votes.len()),
            Style::default()
                .fg(Color::Cyan)
                .add_modifier(Modifier::BOLD),
        )));
        for v in &p.votes {
            let stance_color = match v.stance.as_str() {
                "agree" => Color::Green,
                "counter" => Color::Yellow,
                _ => Color::Red,
            };
            lines.push(Line::from(vec![
                Span::styled(
                    format!("  [{}] ", v.stance),
                    Style::default()
                        .fg(stance_color)
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled(
                    v.agent_id.clone(),
                    Style::default().add_modifier(Modifier::BOLD),
                ),
                Span::raw(
                    v.note
                        .as_deref()
                        .map(|n| format!(" — {n}"))
                        .unwrap_or_default(),
                ),
            ]));
        }
        if let Some(ref key) = p.key {
            if let Some(fact) = snap.facts.iter().find(|fact| &fact.key == key) {
                lines.push(Line::from(""));
                lines.push(Line::from(Span::styled(
                    format!("Active Fact `{}`: {}", fact.key, fact.statement),
                    Style::default().fg(Color::Green),
                )));
            }
        }
        if p.status == "open" || p.status == "needs_human" {
            lines.push(Line::from(""));
            lines.push(Line::from(Span::styled(
                "Press [a], then [y], to ratify this proposal as human decision.",
                Style::default()
                    .fg(Color::Yellow)
                    .add_modifier(Modifier::BOLD),
            )));
        }
        lines
    } else {
        vec![Line::from(Span::styled(
            "No proposals recorded yet.",
            Style::default().fg(Color::Gray),
        ))]
    };

    let detail = Paragraph::new(detail_lines)
        .wrap(Wrap { trim: false })
        .scroll((state.detail_scroll, 0))
        .block(pane_block("Proposal & Decision Detail [J/K scroll]"));
    f.render_widget(detail, cols[1]);
}

fn render_board(f: &mut Frame<'_>, area: Rect, snap: &WatchSnapshot, state: &WatchState) {
    let cols = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([Constraint::Percentage(48), Constraint::Percentage(52)])
        .split(area);

    let entries = filtered_board_entries(snap, state);
    let selected = state.selected[1];
    let now_utc = chrono::Utc::now();
    let items: Vec<ListItem<'_>> = entries
        .iter()
        .enumerate()
        .map(|(i, e)| {
            let t = &e.task;
            let stale_obs = is_observation_stale(t.observed_at.as_deref(), now_utc);
            let kind_color = if i == selected {
                Color::White
            } else if stale_obs {
                Color::DarkGray
            } else if t.kind == "request" {
                Color::Magenta
            } else {
                Color::Cyan
            };
            let kind_label = if t.kind == "request" { "[REQ] " } else { "" };
            let st_style = if i == selected {
                Style::default().fg(Color::White)
            } else if stale_obs {
                Style::default().fg(Color::DarkGray)
            } else {
                status_style(&t.status)
            };
            let text_style = if stale_obs && i != selected {
                Style::default().fg(Color::DarkGray)
            } else {
                Style::default()
            };
            let owner = t
                .owner
                .as_deref()
                .map(|o| short_agent_name(o, &snap.project_id))
                .unwrap_or_else(|| "unassigned".to_string());
            let ci_tag =
                t.ci.as_deref()
                    .map(|c| format!(" ci={c}"))
                    .unwrap_or_default();
            let note_hint = e
                .latest_note
                .as_ref()
                .map(|n| format!(" — {}", truncate_line(&n.body, 24)))
                .unwrap_or_default();
            let mut row_spans = vec![
                Span::styled(
                    kind_label,
                    Style::default().fg(kind_color).add_modifier(Modifier::BOLD),
                ),
                Span::styled(format!("[{}] ", t.status), st_style),
            ];
            if e.unattended {
                row_spans.push(Span::styled(
                    "[UNATTENDED] ",
                    Style::default()
                        .fg(Color::Yellow)
                        .add_modifier(Modifier::BOLD),
                ));
            }
            if !e.active_holds.is_empty() {
                row_spans.push(Span::styled(
                    "[HELD] ",
                    Style::default().fg(Color::Red).add_modifier(Modifier::BOLD),
                ));
            }
            row_spans.push(Span::styled(
                format!(
                    "{} ({owner}{ci_tag}){note_hint}",
                    truncate_line(&t.title, 34)
                ),
                text_style,
            ));
            ListItem::new(Line::from(row_spans))
        })
        .collect();

    let mut list_state = ListState::default();
    if !entries.is_empty() {
        list_state.select(Some(selected.min(entries.len() - 1)));
    }
    let cols_summary: Vec<String> = snap
        .board
        .counts
        .iter()
        .map(|(k, v)| format!("{k}:{v}"))
        .collect();
    let list_title = if cols_summary.is_empty() {
        format!("Board ({})", entries.len())
    } else {
        format!("Board ({} | {})", entries.len(), cols_summary.join(" "))
    };
    let board_list = List::new(items)
        .highlight_style(SEL_STYLE)
        .block(pane_block(list_title));
    f.render_stateful_widget(board_list, cols[0], &mut list_state);

    let detail_lines = if let Some(e) = entries.get(selected).copied() {
        let t = &e.task;
        let mut lines = vec![
            Line::from(Span::styled(
                t.title.clone(),
                Style::default().add_modifier(Modifier::BOLD),
            )),
            Line::from(""),
            Line::from(vec![
                Span::styled("ID: ", Style::default().fg(Color::Cyan)),
                Span::raw(format!("{}   Kind: {}   Status: ", t.id, t.kind)),
                Span::styled(t.status.clone(), status_style(&t.status)),
            ]),
            Line::from(format!(
                "Owner: {} ({})   Updated by: {}",
                t.owner.as_deref().unwrap_or("unassigned"),
                e.owner_status
                    .as_deref()
                    .unwrap_or(if e.unattended { "unattended" } else { "-" }),
                t.updated_by
            )),
            Line::from(format!(
                "Scope: {}",
                if t.scope.is_empty() {
                    "-".to_string()
                } else {
                    t.scope.join(", ")
                }
            )),
        ];
        if e.unattended {
            lines.push(Line::from(Span::styled(
                "ALERT: Owner session left or expired — task is unattended",
                Style::default()
                    .fg(Color::Yellow)
                    .add_modifier(Modifier::BOLD),
            )));
        }
        for h in &e.active_holds {
            lines.push(Line::from(Span::styled(
                format!(
                    "HOLD `{}` on `{}` by @{} ({}): {}",
                    h.id, h.target, h.holder, h.age, h.reason
                ),
                Style::default().fg(Color::Red).add_modifier(Modifier::BOLD),
            )));
        }
        if let Some(ref cmd) = t.repro_cmd {
            lines.push(Line::from(vec![
                Span::styled("Repro cmd: ", Style::default().fg(Color::Yellow)),
                Span::raw(cmd.clone()),
            ]));
        }
        if let Some(ref acc) = t.acceptance {
            lines.push(Line::from(format!("Acceptance: {acc}")));
        }
        if !t.depends_on.is_empty() {
            lines.push(Line::from(format!(
                "Depends on: {}",
                t.depends_on.join(", ")
            )));
        }
        if let Some(ref url) = t.url {
            lines.push(Line::from(format!("URL: {url}")));
        }
        if t.head.is_some() || t.base.is_some() {
            lines.push(Line::from(format!(
                "Branch: {} -> {}",
                t.head.as_deref().unwrap_or("-"),
                t.base.as_deref().unwrap_or("-"),
            )));
        }
        if t.ci.is_some() || t.review.is_some() || !t.reviewers.is_empty() {
            lines.push(Line::from(format!(
                "CI: {}   Review: {}   Reviewers: {}",
                t.ci.as_deref().unwrap_or("-"),
                t.review.as_deref().unwrap_or("-"),
                if t.reviewers.is_empty() {
                    "-".to_string()
                } else {
                    t.reviewers.join(", ")
                }
            )));
        }
        if t.writer.is_some() || t.owner_only || t.observed_at.is_some() {
            let obs_str = t.observed_at.as_deref().unwrap_or("-");
            let obs_style = if is_observation_stale(t.observed_at.as_deref(), now_utc) {
                Style::default().fg(Color::DarkGray)
            } else {
                Style::default()
            };
            lines.push(Line::from(vec![
                Span::raw(format!(
                    "Writer: {}   Owner-only: {}   Observed: ",
                    t.writer.as_deref().unwrap_or("-"),
                    t.owner_only
                )),
                Span::styled(obs_str.to_string(), obs_style),
            ]));
        }
        if !t.doc_refs.is_empty() {
            lines.push(Line::from(format!("Docs: {}", t.doc_refs.join(", "))));
        }

        lines.push(Line::from(""));
        lines.push(Line::from(Span::styled(
            "Task Notes [n to add]:",
            Style::default()
                .fg(Color::Cyan)
                .add_modifier(Modifier::BOLD),
        )));
        if let Some(notes) = snap.task_notes.get(&t.id) {
            for note in notes {
                lines.push(Line::from(vec![
                    Span::styled(
                        format!(
                            "#{} {} [{}]: ",
                            note.seq,
                            short_ts(&note.created_at),
                            note.author
                        ),
                        Style::default().fg(Color::Gray),
                    ),
                    Span::raw(note.body.clone()),
                ]));
            }
        } else {
            lines.push(Line::from(Span::styled(
                "  (no notes yet — press [n] to add one)",
                Style::default().fg(Color::Gray),
            )));
        }
        lines
    } else {
        vec![Line::from(Span::styled(
            "No tasks match the current filter.",
            Style::default().fg(Color::Gray),
        ))]
    };

    let detail = Paragraph::new(detail_lines)
        .wrap(Wrap { trim: false })
        .scroll((state.detail_scroll, 0))
        .block(pane_block("Task Detail & Notes [J/K scroll, n add note]"));
    f.render_widget(detail, cols[1]);
}

fn render_actions(f: &mut Frame<'_>, area: Rect, snap: &WatchSnapshot, state: &WatchState) {
    let cols = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([Constraint::Percentage(48), Constraint::Percentage(52)])
        .split(area);

    let actions = filtered_actions(snap, state);
    let selected = state.selected[2];
    let items: Vec<ListItem<'_>> = actions
        .iter()
        .enumerate()
        .map(|(i, a)| {
            let st_style = if i == selected {
                Style::default().fg(Color::White)
            } else if a.status == "planned" {
                Style::default().fg(Color::Yellow)
            } else if a.status == "completed" {
                Style::default().fg(Color::DarkGray)
            } else {
                Style::default().fg(Color::Green)
            };
            let sha_str = a
                .sha
                .as_deref()
                .map(|s| format!(" @{}", truncate_line(s, 8)))
                .unwrap_or_default();
            ListItem::new(Line::from(vec![
                Span::styled(format!("#{} [{}] ", a.seq, a.status), st_style),
                Span::raw(format!(
                    "{} -> {} ({}{})",
                    a.kind,
                    truncate_line(&a.target, 28),
                    short_agent_name(&a.actor, &snap.project_id),
                    sha_str
                )),
            ]))
        })
        .collect();

    let mut list_state = ListState::default();
    if !actions.is_empty() {
        list_state.select(Some(selected.min(actions.len() - 1)));
    }
    let list = List::new(items)
        .highlight_style(SEL_STYLE)
        .block(pane_block(format!("External Actions ({})", actions.len())));
    f.render_stateful_widget(list, cols[0], &mut list_state);

    let detail_lines = if let Some(a) = actions.get(selected).copied() {
        let mut lines = vec![
            Line::from(vec![
                Span::styled(
                    format!("{} ", a.kind),
                    Style::default()
                        .fg(Color::Cyan)
                        .add_modifier(Modifier::BOLD),
                ),
                Span::raw(format!("on {}", a.target)),
            ]),
            Line::from(""),
            Line::from(format!("ID: {}   Seq: #{}", a.id, a.seq)),
            Line::from(format!("Status: {}   Actor: {}", a.status, a.actor)),
            Line::from(format!("SHA: {}", a.sha.as_deref().unwrap_or("-"))),
            Line::from(format!(
                "Claim: {}   By request: {}",
                a.claim_id.as_deref().unwrap_or("-"),
                a.by_request.as_deref().unwrap_or("-")
            )),
            Line::from(format!(
                "Planned: {}   Completed: {}",
                a.planned_at.as_deref().unwrap_or("-"),
                a.completed_at.as_deref().unwrap_or("-")
            )),
        ];
        if let Some(ref note) = a.note {
            lines.push(Line::from(""));
            lines.push(Line::from(vec![
                Span::styled("Note: ", Style::default().fg(Color::Cyan)),
                Span::raw(note.clone()),
            ]));
        }
        lines
    } else {
        vec![Line::from(Span::styled(
            "No external action receipts recorded yet (`parley act <kind> <target>`).",
            Style::default().fg(Color::Gray),
        ))]
    };
    let detail = Paragraph::new(detail_lines)
        .wrap(Wrap { trim: false })
        .scroll((state.detail_scroll, 0))
        .block(pane_block("Action Receipt Detail [J/K scroll]"));
    f.render_widget(detail, cols[1]);
}

fn render_handoffs_events(f: &mut Frame<'_>, area: Rect, snap: &WatchSnapshot, state: &WatchState) {
    let rows = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Percentage(48), Constraint::Percentage(52)])
        .split(area);
    let top_cols = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([Constraint::Percentage(44), Constraint::Percentage(56)])
        .split(rows[0]);

    let handoffs = filtered_handoffs(snap, state);
    let selected = state.selected[5];
    let items: Vec<ListItem<'_>> = handoffs
        .iter()
        .enumerate()
        .map(|(i, h)| {
            let from = short_agent_name(&h.from, &snap.project_id);
            let to =
                h.to.as_deref()
                    .map(|t| short_agent_name(t, &snap.project_id))
                    .unwrap_or_else(|| "all".to_string());
            let st_style = if i == selected {
                Style::default().fg(Color::White)
            } else {
                status_style(&h.status)
            };
            ListItem::new(Line::from(vec![
                Span::styled(format!("[{}] ", h.status), st_style),
                Span::raw(format!("{from}->{to}: {}", truncate_line(&h.summary, 38))),
            ]))
        })
        .collect();

    let mut list_state = ListState::default();
    if !handoffs.is_empty() {
        list_state.select(Some(selected.min(handoffs.len() - 1)));
    }
    let handoff_list = List::new(items)
        .highlight_style(SEL_STYLE)
        .block(pane_block(format!("Handoffs ({})", handoffs.len())));
    f.render_stateful_widget(handoff_list, top_cols[0], &mut list_state);

    let handoff_detail = if let Some(h) = handoffs.get(selected).copied() {
        let mut lines = vec![
            Line::from(vec![
                Span::styled("ID: ", Style::default().fg(Color::Cyan)),
                Span::raw(format!("{}   Status: ", h.id)),
                Span::styled(h.status.clone(), status_style(&h.status)),
            ]),
            Line::from(format!(
                "From: {}  ->  To: {}",
                h.from,
                h.to.as_deref().unwrap_or("anyone")
            )),
            Line::from(Span::styled(
                format!(
                    "Task: {}   Branch: {}   Accepted by: {}",
                    h.task_id.as_deref().unwrap_or("-"),
                    h.branch.as_deref().unwrap_or("-"),
                    h.accepted_by.as_deref().unwrap_or("-")
                ),
                Style::default().fg(Color::Gray),
            )),
            Line::from(""),
            Line::from(h.summary.clone()),
        ];
        if !h.changed_files.is_empty() {
            lines.push(Line::from(format!(
                "Changed files: {}",
                h.changed_files.join(", ")
            )));
        }
        if !h.remaining.is_empty() {
            lines.push(Line::from(format!("Remaining: {}", h.remaining.join("; "))));
        }
        if h.status == "pending" {
            lines.push(Line::from(""));
            lines.push(Line::from(Span::styled(
                "Press [d], then [y], to dismiss/supersede this pending handoff.",
                Style::default()
                    .fg(Color::Yellow)
                    .add_modifier(Modifier::BOLD),
            )));
        }
        lines
    } else {
        vec![Line::from(Span::styled(
            "No handoffs recorded yet.",
            Style::default().fg(Color::Gray),
        ))]
    };
    let detail_widget = Paragraph::new(handoff_detail)
        .wrap(Wrap { trim: false })
        .scroll((state.detail_scroll, 0))
        .block(pane_block("Handoff Detail [J/K scroll]"));
    f.render_widget(detail_widget, top_cols[1]);

    // Bottom: Raw events stream
    let event_rows: Vec<Row<'_>> = snap
        .recent_events
        .iter()
        .map(|ev| {
            Row::new(vec![
                Cell::from(format!("#{}", ev.seq)),
                Cell::from(short_ts(&ev.ts).to_string()),
                Cell::from(short_agent_name(&ev.actor, &snap.project_id)),
                Cell::from(ev.event_type.clone()),
                Cell::from(ev.entity_id.clone().unwrap_or_else(|| "-".to_string())),
            ])
        })
        .collect();
    let event_table = Table::new(
        event_rows,
        [
            Constraint::Length(6),
            Constraint::Length(9),
            Constraint::Length(18),
            Constraint::Length(20),
            Constraint::Min(16),
        ],
    )
    .header(
        Row::new(["Seq", "Time", "Actor", "Event", "Entity"]).style(
            Style::default()
                .fg(Color::Cyan)
                .add_modifier(Modifier::BOLD),
        ),
    )
    .block(pane_block(format!(
        "Event Log ({})",
        snap.recent_events.len()
    )));
    f.render_widget(event_table, rows[1]);
}

fn format_shared_pool_holders(sr: &SharedResourceSummary, viewer_project_id: &str) -> String {
    if sr.holders.is_empty() {
        return "none".to_string();
    }
    sr.holders
        .iter()
        .map(|h| {
            let base = if h.project_id == viewer_project_id {
                h.agent_id.clone()
            } else {
                format!("{}@{}", h.agent_id, h.project_id)
            };
            match h.intent.as_deref() {
                Some(i) if !i.is_empty() => format!("{base} ({})", truncate_line(i, 28)),
                _ => base,
            }
        })
        .collect::<Vec<_>>()
        .join(", ")
}

fn filtered_holds<'a>(snap: &'a WatchSnapshot, state: &WatchState) -> Vec<&'a Hold> {
    snap.holds
        .iter()
        .filter(|h| {
            matches_filter(
                &state.filter_query,
                &[&h.id, &h.target, &h.holder, &h.reason],
            )
        })
        .collect()
}

fn render_holds_and_pools(f: &mut Frame<'_>, area: Rect, snap: &WatchSnapshot, state: &WatchState) {
    let cols = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([Constraint::Percentage(55), Constraint::Percentage(45)])
        .split(area);

    // Left pane: selectable Active Holds table.
    let holds = filtered_holds(snap, state);
    let hold_rows: Vec<Row> = holds
        .iter()
        .map(|h| {
            let short_id: String = h.id.chars().take(10).collect();
            let until = h.until_at.as_deref().unwrap_or("-");
            Row::new(vec![
                Cell::from(short_id),
                Cell::from(truncate_line(&h.target, 26)),
                Cell::from(short_agent_name(&h.holder, &snap.project_id)),
                Cell::from(truncate_line(until, 16)),
                Cell::from(truncate_line(&h.reason, 48)),
            ])
        })
        .collect();
    let mut table_state = TableState::default();
    if !holds.is_empty() {
        table_state.select(Some(state.selected[6].min(holds.len() - 1)));
    }
    let holds_table = Table::new(
        hold_rows,
        [
            Constraint::Length(11),
            Constraint::Length(27),
            Constraint::Length(16),
            Constraint::Length(17),
            Constraint::Min(20),
        ],
    )
    .header(
        Row::new(vec!["ID", "Target", "Holder", "Until", "Reason"]).style(
            Style::default()
                .fg(Color::Cyan)
                .add_modifier(Modifier::BOLD),
        ),
    )
    .row_highlight_style(SEL_STYLE)
    .block(pane_block(format!(
        "Active Holds ({}) — [x] release",
        holds.len()
    )));
    f.render_stateful_widget(holds_table, cols[0], &mut table_state);

    // Right pane: Shared Resource Pools & Local Resource Queues.
    let mut pool_lines: Vec<Line<'_>> = Vec::new();
    for sr in &snap.shared_resources {
        pool_lines.push(Line::from(vec![
            Span::styled(
                format!("{} ", sr.resource),
                Style::default()
                    .fg(Color::Cyan)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                format!(
                    "[{}/{} held, {} waiting]",
                    sr.holders.len(),
                    sr.capacity,
                    sr.queue.len()
                ),
                Style::default().fg(Color::Yellow),
            ),
        ]));
        if sr.holders.is_empty() {
            pool_lines.push(Line::from(Span::styled(
                "  holders: none",
                Style::default().fg(Color::Gray),
            )));
        } else {
            for h in &sr.holders {
                let owner = if h.project_id == snap.project_id {
                    h.agent_id.clone()
                } else {
                    format!("{}@{}", h.agent_id, h.project_id)
                };
                let intent = h
                    .intent
                    .as_deref()
                    .filter(|s| !s.is_empty())
                    .map(|i| format!(" — {}", truncate_line(i, 40)))
                    .unwrap_or_default();
                pool_lines.push(Line::from(format!(
                    "  holder: {owner} (exp {}){intent}",
                    h.lease_expires_at
                )));
            }
        }
        for (idx, q) in sr.queue.iter().enumerate() {
            let intent = q
                .intent
                .as_deref()
                .filter(|s| !s.is_empty())
                .map(|i| format!(" ({})", truncate_line(i, 36)))
                .unwrap_or_default();
            pool_lines.push(Line::from(Span::styled(
                format!("  queue #{}: {}{intent}", idx + 1, q.agent_id),
                Style::default().fg(Color::Gray),
            )));
        }
        pool_lines.push(Line::from(""));
    }
    if !snap.resource_queues.is_empty() {
        pool_lines.push(Line::from(Span::styled(
            "Local Resource Queues",
            Style::default()
                .fg(Color::Cyan)
                .add_modifier(Modifier::BOLD),
        )));
        for q in &snap.resource_queues {
            pool_lines.push(Line::from(format!(
                "  {} — {} [{} cap={}]",
                q.resource, q.agent_id, q.status, q.capacity
            )));
        }
    }
    if pool_lines.is_empty() {
        pool_lines.push(Line::from(Span::styled(
            "No shared resource pools or waiting queues.",
            Style::default().fg(Color::Gray),
        )));
    }
    let pools_widget = Paragraph::new(pool_lines)
        .wrap(Wrap { trim: false })
        .block(pane_block(format!(
            "Shared Pools ({}) & Queues ({})",
            snap.shared_resources.len(),
            snap.resource_queues.len()
        )));
    f.render_widget(pools_widget, cols[1]);
}

fn render_footer(f: &mut Frame<'_>, area: Rect, state: &WatchState) {
    let text = match &state.input_mode {
        InputMode::Filter => Line::from(vec![
            Span::styled(
                " /filter: ",
                Style::default()
                    .fg(Color::Black)
                    .bg(Color::Magenta)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::raw(format!("{}█  ", state.input_buf)),
            Span::styled(
                "[Enter] apply  [Esc] clear",
                Style::default().fg(Color::Gray),
            ),
        ]),
        InputMode::ComposeMessage { target } => Line::from(vec![
            Span::styled(
                format!(" msg->{target}: "),
                Style::default()
                    .fg(Color::Black)
                    .bg(Color::Cyan)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::raw(format!("{}█  ", state.input_buf)),
            Span::styled(
                "[Enter] send  [Esc] cancel",
                Style::default().fg(Color::Gray),
            ),
        ]),
        InputMode::AddTaskNote { task_id } => Line::from(vec![
            Span::styled(
                format!(" note({task_id}): "),
                Style::default()
                    .fg(Color::Black)
                    .bg(Color::Yellow)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::raw(format!("{}█  ", state.input_buf)),
            Span::styled(
                "[Enter] save  [Esc] cancel",
                Style::default().fg(Color::Gray),
            ),
        ]),
        InputMode::Confirm(decision) => Line::from(vec![
            Span::styled(
                format!(" {} ", decision.question()),
                Style::default()
                    .fg(Color::Black)
                    .bg(Color::Yellow)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                "  [y] yes  [any other key] no",
                Style::default().fg(Color::Gray),
            ),
        ]),
        InputMode::Normal => {
            if let Some(toast) = state.active_toast() {
                Line::from(vec![
                    Span::styled(
                        format!(" {toast} "),
                        Style::default()
                            .fg(Color::Black)
                            .bg(Color::Green)
                            .add_modifier(Modifier::BOLD),
                    ),
                    Span::styled(
                        "  [1-7/Tab] view  [/] filter  [m] msg  [n] note  [r] refresh  [q] quit",
                        Style::default().fg(Color::Gray),
                    ),
                ])
            } else {
                Line::from(vec![
                    Span::styled(" [1-7/Tab]", Style::default().fg(Color::Cyan)),
                    Span::raw(" view "),
                    Span::styled("[↑↓/jk]", Style::default().fg(Color::Cyan)),
                    Span::raw(" sel "),
                    Span::styled("[/]", Style::default().fg(Color::Cyan)),
                    Span::raw(" filter "),
                    Span::styled("[m]", Style::default().fg(Color::Cyan)),
                    Span::raw(" msg "),
                    Span::styled("[n]", Style::default().fg(Color::Cyan)),
                    Span::raw(" note "),
                    Span::styled("[a]", Style::default().fg(Color::Cyan)),
                    Span::raw(" ratify "),
                    Span::styled("[A]", Style::default().fg(Color::Cyan)),
                    Span::raw(" accept "),
                    Span::styled("[d]", Style::default().fg(Color::Cyan)),
                    Span::raw(" dismiss "),
                    Span::styled("[x]", Style::default().fg(Color::Cyan)),
                    Span::raw(" rel hold "),
                    Span::styled("[h]", Style::default().fg(Color::Cyan)),
                    Span::raw(" hist "),
                    Span::styled("[q]", Style::default().fg(Color::Cyan)),
                    Span::raw(" quit"),
                ])
            }
        }
    };
    f.render_widget(Paragraph::new(text), area);
}

fn matches_filter(query: &str, fields: &[&str]) -> bool {
    let q = query.trim().to_ascii_lowercase();
    if q.is_empty() {
        return true;
    }
    fields
        .iter()
        .any(|f| !f.is_empty() && f.to_ascii_lowercase().contains(&q))
}

fn filtered_sessions<'a>(snap: &'a WatchSnapshot, state: &WatchState) -> Vec<&'a Session> {
    visible_sessions(snap, state.show_inactive)
        .into_iter()
        .filter(|s| {
            matches_filter(
                &state.filter_query,
                &[
                    &s.agent_id,
                    &s.harness,
                    &s.status,
                    s.branch.as_deref().unwrap_or(""),
                    s.blocked_reason.as_deref().unwrap_or(""),
                ],
            )
        })
        .collect()
}

fn filtered_board_entries<'a>(snap: &'a WatchSnapshot, state: &WatchState) -> Vec<&'a BoardEntry> {
    let mut out = Vec::new();
    for col in &snap.board.columns {
        if !state.show_inactive && (col.status == "done" || col.status == "cancelled") {
            continue;
        }
        for e in &col.entries {
            let note_body = e
                .latest_note
                .as_ref()
                .map(|n| n.body.as_str())
                .unwrap_or("");
            if matches_filter(
                &state.filter_query,
                &[
                    &e.task.id,
                    &e.task.title,
                    &e.task.status,
                    e.task.owner.as_deref().unwrap_or(""),
                    e.task.url.as_deref().unwrap_or(""),
                    note_body,
                ],
            ) {
                out.push(e);
            }
        }
    }
    out
}

fn filtered_actions<'a>(snap: &'a WatchSnapshot, state: &WatchState) -> Vec<&'a ActionRecord> {
    snap.recent_actions
        .iter()
        .filter(|a| {
            matches_filter(
                &state.filter_query,
                &[
                    &a.kind,
                    &a.target,
                    &a.actor,
                    &a.status,
                    a.sha.as_deref().unwrap_or(""),
                    a.note.as_deref().unwrap_or(""),
                ],
            )
        })
        .collect()
}

fn filtered_threads<'a>(snap: &'a WatchSnapshot, state: &WatchState) -> Vec<ThreadGroup<'a>> {
    build_threads(&snap.messages)
        .into_iter()
        .filter(|t| {
            if state.filter_query.trim().is_empty() {
                return true;
            }
            matches_filter(&state.filter_query, &[&t.name])
                || t.messages
                    .iter()
                    .any(|m| matches_filter(&state.filter_query, &[&m.from, &m.body]))
        })
        .collect()
}

fn filtered_proposals<'a>(snap: &'a WatchSnapshot, state: &WatchState) -> Vec<&'a Proposal> {
    sorted_proposals(&snap.proposals)
        .into_iter()
        .filter(|p| {
            matches_filter(
                &state.filter_query,
                &[
                    &p.id,
                    p.key.as_deref().unwrap_or(""),
                    &p.title,
                    &p.status,
                    &p.author,
                    &p.body,
                ],
            )
        })
        .collect()
}

fn filtered_handoffs<'a>(snap: &'a WatchSnapshot, state: &WatchState) -> Vec<&'a Handoff> {
    sorted_handoffs(&snap.handoffs)
        .into_iter()
        .filter(|h| {
            matches_filter(
                &state.filter_query,
                &[
                    &h.id,
                    &h.from,
                    h.to.as_deref().unwrap_or(""),
                    h.task_id.as_deref().unwrap_or(""),
                    &h.summary,
                    &h.status,
                ],
            )
        })
        .collect()
}

fn build_threads(messages: &[Message]) -> Vec<ThreadGroup<'_>> {
    let mut map: BTreeMap<String, Vec<&Message>> = BTreeMap::new();
    for m in messages {
        let key = m
            .thread_id
            .clone()
            .unwrap_or_else(|| "(general)".to_string());
        map.entry(key).or_default().push(m);
    }
    let mut groups: Vec<ThreadGroup<'_>> = map
        .into_iter()
        .map(|(name, mut msgs)| {
            msgs.sort_by_key(|m| m.seq);
            let latest_seq = msgs.last().map(|m| m.seq).unwrap_or(0);
            ThreadGroup {
                name,
                latest_seq,
                messages: msgs,
            }
        })
        .collect();
    groups.sort_by_key(|g| std::cmp::Reverse(g.latest_seq));
    groups
}

/// The person at the TUI gets a `human` session when they act (ratify, message). They are
/// not a peer of the agents they are watching, so they stay out of the peer table.
fn is_agent(s: &Session) -> bool {
    s.harness != "human"
}

fn sorted_sessions(sessions: &[Session]) -> Vec<&Session> {
    let mut list: Vec<&Session> = sessions.iter().filter(|s| is_agent(s)).collect();
    list.sort_by_key(|s| {
        // Blocked agents wait on the person watching, so they lead the table.
        let rank = match s.status.as_str() {
            "blocked" => 0,
            "active" => 1,
            "stale" => 2,
            "away" => 3,
            "left" | "stopped" => 5,
            _ => 4,
        };
        (rank, std::cmp::Reverse(s.last_seen_at.as_str()))
    });
    list
}

fn visible_sessions(snap: &WatchSnapshot, show_inactive: bool) -> Vec<&Session> {
    let sorted = sorted_sessions(&snap.sessions);
    if show_inactive {
        return sorted;
    }
    let live: Vec<&Session> = sorted
        .iter()
        .copied()
        .filter(|s| matches!(s.status.as_str(), "active" | "stale" | "blocked" | "away"))
        .collect();
    if live.is_empty() {
        sorted
    } else {
        live
    }
}

fn sorted_proposals(proposals: &[Proposal]) -> Vec<&Proposal> {
    let mut list: Vec<&Proposal> = proposals.iter().collect();
    list.sort_by_key(|p| {
        let rank = match p.status.as_str() {
            "needs_human" => 0,
            "open" => 1,
            "ratified" => 2,
            _ => 3,
        };
        (rank, std::cmp::Reverse(p.updated_at.as_str()))
    });
    list
}

fn sorted_tasks(tasks: &[Task]) -> Vec<&Task> {
    let mut list: Vec<&Task> = tasks.iter().collect();
    list.sort_by_key(|t| {
        let done_rank = if t.status == "done" || t.status == "cancelled" {
            1
        } else {
            0
        };
        let kind_rank = if t.kind == "request" { 0 } else { 1 };
        (
            done_rank,
            kind_rank,
            std::cmp::Reverse(t.updated_at.as_str()),
        )
    });
    list
}

fn sorted_facts(facts: &[crate::model::Fact]) -> Vec<&crate::model::Fact> {
    let mut list: Vec<&crate::model::Fact> = facts.iter().collect();
    list.sort_by_key(|f| (!f.pinned, std::cmp::Reverse(f.created_at.as_str())));
    list
}

fn sorted_handoffs(handoffs: &[Handoff]) -> Vec<&Handoff> {
    let mut list: Vec<&Handoff> = handoffs.iter().collect();
    list.sort_by_key(|h| {
        let rank = match h.status.as_str() {
            "pending" => 0,
            "accepted" => 1,
            _ => 2,
        };
        (rank, std::cmp::Reverse(h.created_at.as_str()))
    });
    list
}

fn votes_summary(p: &Proposal, project_id: &str) -> String {
    p.votes
        .iter()
        .map(|v| format!("{}:{}", short_agent_name(&v.agent_id, project_id), v.stance))
        .collect::<Vec<_>>()
        .join(", ")
}

fn format_message_header_line(m: &Message, project_id: &str) -> Line<'static> {
    let kind_color = match m.kind.as_str() {
        "blocker" => Color::Red,
        "request" => Color::Magenta,
        "question" => Color::Yellow,
        "warning" => Color::LightYellow,
        _ => Color::Green,
    };
    let from = short_agent_name(&m.from, project_id);
    let to =
        m.to.iter()
            .map(|t| {
                if let Some(rest) = t.strip_prefix('@') {
                    format!("@{}", short_agent_name(rest, project_id))
                } else if t.starts_with('#') {
                    t.clone()
                } else {
                    // A recipient given as a bare agent id reads like the sender does.
                    short_agent_name(t, project_id)
                }
            })
            .collect::<Vec<_>>()
            .join(",");
    let mut spans = vec![
        Span::styled(
            format!("#{} ", m.seq),
            Style::default()
                .fg(Color::Cyan)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(
            format!("[{}] ", m.kind),
            Style::default().fg(kind_color).add_modifier(Modifier::BOLD),
        ),
        Span::styled(
            format!("{} ", short_ts(&m.created_at)),
            Style::default().fg(Color::Gray),
        ),
        Span::styled(
            format!("{from} -> {to}"),
            Style::default().add_modifier(Modifier::BOLD),
        ),
    ];
    if !m.corrects.is_empty() {
        let seqs: Vec<String> = m.corrects.iter().map(|s| format!("#{s}")).collect();
        spans.push(Span::styled(
            format!(" [corrects {}]", seqs.join(",")),
            Style::default().fg(Color::Cyan),
        ));
    }
    if !m.retracts.is_empty() {
        let seqs: Vec<String> = m.retracts.iter().map(|s| format!("#{s}")).collect();
        spans.push(Span::styled(
            format!(" [retracts {}]", seqs.join(",")),
            Style::default().fg(Color::Yellow),
        ));
    }
    if let Some(c) = m.corrected_by {
        spans.push(Span::styled(
            format!(" [corrected by #{c}]"),
            Style::default().fg(Color::Yellow),
        ));
    }
    if let Some(r) = m.retracted_by {
        spans.push(Span::styled(
            format!(" [retracted by #{r}]"),
            Style::default().fg(Color::Red),
        ));
    }
    Line::from(spans)
}

fn status_style(status: &str) -> Style {
    match status {
        "active" | "done" | "ratified" | "accepted" => Style::default().fg(Color::Green),
        "stale" | "needs_human" | "in_progress" | "pending" => Style::default().fg(Color::Yellow),
        "blocked" | "expired" => Style::default().fg(Color::Red),
        "stopped" => Style::default().fg(Color::Magenta),
        _ => Style::default().fg(Color::Gray),
    }
}

fn peer_lag_text(snap: &WatchSnapshot, agent_id: &str) -> String {
    let unread = snap.unread_counts.get(agent_id).copied().unwrap_or(0);
    if unread > 0 {
        format!("{unread} msg")
    } else if snap.cursors.contains_key(agent_id) {
        "ok".to_string()
    } else {
        "new".to_string()
    }
}

fn is_observation_stale(observed_at: Option<&str>, now: chrono::DateTime<chrono::Utc>) -> bool {
    let Some(raw) = observed_at else {
        return false;
    };
    let Ok(ts) = crate::util::parse_ts(raw) else {
        return false;
    };
    (now - ts).num_seconds() > 1800
}

fn format_task_ext_meta(t: &Task, now: chrono::DateTime<chrono::Utc>) -> String {
    let mut parts = Vec::new();
    if let (Some(h), Some(b)) = (t.head.as_deref(), t.base.as_deref()) {
        parts.push(format!("{h}->{b}"));
    } else if let Some(h) = t.head.as_deref() {
        parts.push(format!("head={h}"));
    }
    if let Some(ci) = t.ci.as_deref() {
        parts.push(format!("ci={ci}"));
    }
    if let Some(rev) = t.review.as_deref() {
        parts.push(format!("review={rev}"));
    }
    if let Some(w) = t.writer.as_deref() {
        parts.push(format!("writer={w}"));
    }
    if let Some(url) = t.url.as_deref() {
        parts.push(url.to_string());
    }
    if t.owner_only {
        parts.push("[owner-only]".to_string());
    }
    if let Some(obs) = t.observed_at.as_deref() {
        if is_observation_stale(Some(obs), now) {
            parts.push(format!("[stale obs: {obs}]"));
        } else {
            parts.push(format!("obs={obs}"));
        }
    }
    if parts.is_empty() {
        String::new()
    } else {
        format!(" [{}]", parts.join(" | "))
    }
}

fn render_task_dependency_graph(tasks: &[Task]) -> String {
    if !tasks.iter().any(|t| !t.depends_on.is_empty()) {
        return String::new();
    }
    let by_id: BTreeMap<&str, &Task> = tasks.iter().map(|t| (t.id.as_str(), t)).collect();
    let depended_on: std::collections::BTreeSet<&str> = tasks
        .iter()
        .flat_map(|t| t.depends_on.iter().map(String::as_str))
        .collect();
    let mut roots: Vec<&Task> = tasks
        .iter()
        .filter(|t| !t.depends_on.is_empty() && !depended_on.contains(t.id.as_str()))
        .collect();
    if roots.is_empty() {
        roots = tasks.iter().filter(|t| !t.depends_on.is_empty()).collect();
    }
    roots.sort_by(|a, b| a.id.cmp(&b.id));

    fn walk(
        id: &str,
        prefix: &str,
        by_id: &BTreeMap<&str, &Task>,
        visiting: &mut std::collections::BTreeSet<String>,
        out: &mut String,
    ) {
        let Some(t) = by_id.get(id).copied() else {
            return;
        };
        let len = t.depends_on.len();
        for (idx, dep) in t.depends_on.iter().enumerate() {
            let is_last = idx + 1 == len;
            let branch = if is_last { "└─" } else { "├─" };
            let child_prefix = format!("{prefix}{}", if is_last { "   " } else { "│  " });
            let dep_status = by_id
                .get(dep.as_str())
                .map(|d| d.status.as_str())
                .unwrap_or("missing");
            if visiting.contains(dep) {
                out.push_str(&format!(
                    "{prefix}{branch} depends on `{dep}` [{dep_status}] (cycle)\n"
                ));
                continue;
            }
            out.push_str(&format!(
                "{prefix}{branch} depends on `{dep}` [{dep_status}]\n"
            ));
            visiting.insert(dep.clone());
            walk(dep, &child_prefix, by_id, visiting, out);
            visiting.remove(dep);
        }
    }

    let mut out = String::new();
    for root in roots {
        out.push_str(&format!("- `{}` [{}]\n", root.id, root.status));
        let mut visiting = std::collections::BTreeSet::new();
        visiting.insert(root.id.clone());
        walk(&root.id, "  ", &by_id, &mut visiting, &mut out);
    }
    out
}

fn unclaimed_dirty_files(snap: &WatchSnapshot) -> Vec<String> {
    if snap.dirty_files.is_empty() {
        return Vec::new();
    }
    let active_claims: Vec<&crate::model::Claim> = snap
        .claims
        .iter()
        .filter(|c| c.status == "active")
        .collect();
    snap.dirty_files
        .iter()
        .filter(|p| {
            !p.starts_with(".parley/")
                && !active_claims
                    .iter()
                    .any(|c| path_matches_globs_with_exclusions(p, &c.globs, &c.exclusions))
        })
        .cloned()
        .collect()
}

/// Shortens generated `<harness>-<repo_slug>-<4hex>` agent IDs into readable table labels.
/// Paths that two or more agents hold exclusively at the same time, with their owners.
/// Resource pools are left out: sharing a pool up to its capacity is what it is for.
fn contested_claims(claims: &[crate::model::Claim]) -> Vec<(Vec<String>, Vec<String>)> {
    let live: Vec<&crate::model::Claim> = claims
        .iter()
        .filter(|c| c.status == "active" && c.mode == "exclusive")
        .collect();
    let mut out: Vec<(Vec<String>, Vec<String>)> = Vec::new();
    for (i, a) in live.iter().enumerate() {
        for b in live.iter().skip(i + 1) {
            if a.agent_id == b.agent_id {
                continue;
            }
            // Of a folder and a file in it, the file is what both of them hold.
            let mut overlap = Vec::new();
            for ga in a.globs.iter().filter(|g| !g.starts_with("resource:")) {
                for gb in &b.globs {
                    let (one, other) = (std::slice::from_ref(ga), std::slice::from_ref(gb));
                    if !globs_overlap_with_exclusions(one, &a.exclusions, other, &b.exclusions)
                        .is_empty()
                    {
                        overlap.push(if glob_covers(ga, gb) { gb } else { ga }.clone());
                    }
                }
            }
            if overlap.is_empty() {
                continue;
            }
            overlap.sort();
            overlap.dedup();
            match out.iter_mut().find(|(paths, _)| *paths == overlap) {
                Some((_, owners)) => {
                    for o in [&a.agent_id, &b.agent_id] {
                        if !owners.contains(o) {
                            owners.push(o.clone());
                        }
                    }
                }
                None => out.push((overlap, vec![a.agent_id.clone(), b.agent_id.clone()])),
            }
        }
    }
    out
}

fn short_agent_name(agent_id: &str, project_id: &str) -> String {
    let known = [
        ("claude-code-", "claude"),
        ("antigravity-", "antigravity"),
        ("codex-", "codex"),
        ("cursor-", "cursor"),
        ("other-", "other"),
    ];
    let project_stem = project_id
        .rsplit_once('-')
        .map(|(p, _)| p)
        .unwrap_or(project_id);

    for (prefix, short_h) in known {
        if let Some(rest) = agent_id.strip_prefix(prefix) {
            if let Some((mid, hash)) = rest.rsplit_once('-') {
                let is_4hex = hash.len() == 4 && hash.chars().all(|c| c.is_ascii_hexdigit());
                if is_4hex && (!mid.is_empty() || project_stem.starts_with(mid)) {
                    // The middle part is the worktree directory. In the project's main
                    // checkout it says nothing, so the hash tells sessions apart; in a
                    // named worktree it is what the human knows the agent by.
                    if mid.is_empty() || project_stem.starts_with(mid) {
                        return format!("{short_h}·{hash}");
                    }
                    let label = mid
                        .strip_prefix(project_stem)
                        .and_then(|rest| rest.strip_prefix('-'))
                        .filter(|rest| !rest.is_empty())
                        .unwrap_or(mid);
                    return format!("{short_h}·{label}");
                }
            }
        }
    }
    agent_id.to_string()
}

fn truncate_line(text: &str, max_chars: usize) -> String {
    let single: String = text
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    let count = single.chars().count();
    if count <= max_chars || max_chars < 2 {
        single
    } else {
        let mut out: String = single.chars().take(max_chars - 1).collect();
        out.push('…');
        out
    }
}

fn short_ts(ts: &str) -> &str {
    ts.split('T')
        .nth(1)
        .and_then(|rest| rest.get(..8))
        .unwrap_or(ts)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_short_agent_name() {
        assert_eq!(
            short_agent_name(
                "claude-code-lantern-harbou-e381",
                "lantern-harbour-604e3f0c"
            ),
            "claude·e381"
        );
        assert_eq!(
            short_agent_name(
                "antigravity-lantern-harbou-bf28",
                "lantern-harbour-604e3f0c"
            ),
            "antigravity·bf28"
        );
        // A named worktree is shown by its name, without the project prefix.
        assert_eq!(
            short_agent_name("claude-code-agent-sync-90b0", "parley-38d968cb"),
            "claude·agent-sync"
        );
        assert_eq!(
            short_agent_name("claude-code-meadows-tools-fd4a", "meadows-1c5d5e28"),
            "claude·tools"
        );
        assert_eq!(
            short_agent_name("claude-code-meadows-1a90", "meadows-1c5d5e28"),
            "claude·1a90"
        );
        assert_eq!(
            short_agent_name("codex-bridge-layout", "lantern-harbour-604e3f0c"),
            "codex-bridge-layout"
        );
        assert_eq!(
            short_agent_name("antigravity-parley", "parley-38d968cb"),
            "antigravity-parley"
        );
    }

    #[test]
    fn test_contested_claims_pairs_overlapping_exclusive_owners() {
        let claim = |id: &str, agent: &str, globs: &[&str], mode: &str| crate::model::Claim {
            id: id.to_string(),
            agent_id: agent.to_string(),
            worktree: "/w".to_string(),
            globs: globs.iter().map(|g| g.to_string()).collect(),
            exclusions: Vec::new(),
            mode: mode.to_string(),
            capacity: None,
            intent: None,
            status: "active".to_string(),
            ttl_seconds: None,
            created_at: "2026-01-01T00:00:00Z".to_string(),
            lease_expires_at: "2026-01-01T01:00:00Z".to_string(),
            held_by: None,
        };
        let claims = vec![
            claim("c1", "a", &["docs/API.md", "src/**"], "exclusive"),
            claim("c2", "b", &["docs/API.md"], "exclusive"),
            claim("c3", "c", &["web/**"], "exclusive"),
            claim("c4", "a", &["resource:gpu"], "exclusive"),
            claim("c5", "b", &["resource:gpu"], "exclusive"),
            claim("c6", "c", &["docs/API.md"], "shared"),
        ];
        assert_eq!(
            contested_claims(&claims),
            vec![(
                vec!["docs/API.md".to_string()],
                vec!["a".to_string(), "b".to_string()]
            )]
        );

        // A file inside a claimed folder: the file is contested, whoever came first.
        for globs in [
            ["src/auth/**", "src/auth/jwt.rs"],
            ["src/auth/jwt.rs", "src/auth/**"],
        ] {
            let claims = vec![
                claim("c1", "a", &[globs[0]], "exclusive"),
                claim("c2", "b", &[globs[1]], "exclusive"),
            ];
            assert_eq!(
                contested_claims(&claims),
                vec![(
                    vec!["src/auth/jwt.rs".to_string()],
                    vec!["a".to_string(), "b".to_string()]
                )]
            );
        }
    }

    #[test]
    fn test_truncate_line() {
        assert_eq!(truncate_line("line1\n  line2  \n", 20), "line1 line2");
        assert_eq!(truncate_line("abcdefghij", 6), "abcde…");
        assert_eq!(truncate_line("abc", 10), "abc");
    }

    #[test]
    fn test_input_mode_filter_message_and_note_state_transitions() {
        let mut st = WatchState::new();
        st.input_mode = InputMode::Filter;
        assert_eq!(
            apply_input_key(&mut st, KeyEvent::from(KeyCode::Char('a'))),
            UiAction::None
        );
        assert_eq!(
            apply_input_key(&mut st, KeyEvent::from(KeyCode::Char('u'))),
            UiAction::None
        );
        assert_eq!(st.filter_query, "au");
        assert_eq!(
            apply_input_key(&mut st, KeyEvent::from(KeyCode::Enter)),
            UiAction::None
        );
        assert_eq!(st.input_mode, InputMode::Normal);
        assert_eq!(st.filter_query, "au");

        // Escape during Filter clears active filter.
        st.input_mode = InputMode::Filter;
        st.input_buf = st.filter_query.clone();
        assert_eq!(
            apply_input_key(&mut st, KeyEvent::from(KeyCode::Esc)),
            UiAction::None
        );
        assert_eq!(st.filter_query, "");

        // ComposeMessage emits SubmitMessage.
        st.input_mode = InputMode::ComposeMessage {
            target: "@worker-1".to_string(),
        };
        for c in "recheck".chars() {
            assert_eq!(
                apply_input_key(&mut st, KeyEvent::from(KeyCode::Char(c))),
                UiAction::None
            );
        }
        assert_eq!(
            apply_input_key(&mut st, KeyEvent::from(KeyCode::Enter)),
            UiAction::SubmitMessage {
                target: "@worker-1".to_string(),
                body: "recheck".to_string(),
            }
        );

        // AddTaskNote emits SubmitTaskNote.
        st.input_mode = InputMode::AddTaskNote {
            task_id: "T-1".to_string(),
        };
        for c in "lgtm".chars() {
            let _ = apply_input_key(&mut st, KeyEvent::from(KeyCode::Char(c)));
        }
        assert_eq!(
            apply_input_key(&mut st, KeyEvent::from(KeyCode::Enter)),
            UiAction::SubmitTaskNote {
                task_id: "T-1".to_string(),
                body: "lgtm".to_string(),
            }
        );
    }

    /// Decisions that count for every agent are asked back first, and only `y` carries them out.
    #[test]
    fn test_decisions_wait_for_a_yes() {
        let mut st = WatchState::new();
        for no in [KeyCode::Char('n'), KeyCode::Enter, KeyCode::Esc] {
            st.input_mode = InputMode::Confirm(Decision::Accept("H-1".into()));
            assert_eq!(apply_input_key(&mut st, KeyEvent::from(no)), UiAction::None);
            assert_eq!(st.input_mode, InputMode::Normal);
        }
        st.input_mode = InputMode::Confirm(Decision::Accept("H-1".into()));
        assert_eq!(
            apply_input_key(&mut st, KeyEvent::from(KeyCode::Char('y'))),
            UiAction::Decide(Decision::Accept("H-1".into()))
        );
        assert_eq!(st.input_mode, InputMode::Normal);
    }

    #[test]
    fn test_matches_filter() {
        assert!(matches_filter("", &["alpha"]));
        assert!(matches_filter("PR38", &["T-1", "Fix pr38 ci"]));
        assert!(!matches_filter("missing", &["T-1", "Fix pr38 ci"]));
    }

    #[test]
    fn test_render_snapshot_and_filter_holds_and_shared_pools() {
        use crate::model::{BoardReport, ResourceQueueEntry, SharedResourceHolder};
        let hold = Hold {
            id: "01HOLDTEST0001".to_string(),
            target: "src/lib.rs".to_string(),
            holder: "alice".to_string(),
            reason: "freeze before tag".to_string(),
            until_at: Some("2026-12-30T00:00:00Z".to_string()),
            status: "active".to_string(),
            created_at: "2026-12-24T00:00:00Z".to_string(),
            cleared_at: None,
            cleared_by: None,
            age: "1m".to_string(),
        };
        let pool = SharedResourceSummary {
            resource: "resource:watch-gpu".to_string(),
            capacity: 1,
            holders: vec![SharedResourceHolder {
                claim_id: "01CLM1".to_string(),
                project_id: "proj-remote".to_string(),
                agent_id: "bob".to_string(),
                intent: Some("eval shard".to_string()),
                lease_expires_at: "2026-12-24T01:00:00Z".to_string(),
            }],
            queue: vec![ResourceQueueEntry {
                id: "01Q1".to_string(),
                resource: "resource:watch-gpu".to_string(),
                agent_id: "carol".to_string(),
                capacity: 1,
                intent: Some("next run".to_string()),
                status: "waiting".to_string(),
                created_at: "2026-12-24T00:05:00Z".to_string(),
            }],
        };
        let snap = WatchSnapshot {
            project_id: "proj-local".to_string(),
            build_version: "0.7.0".to_string(),
            mixed_builds_warning: None,
            store_dir: "/tmp/store".to_string(),
            repo_root: None,
            branch: Some("main".to_string()),
            latest_seq: 1,
            sessions: Vec::new(),
            claims: Vec::new(),
            resource_queues: Vec::new(),
            shared_resources: vec![pool],
            holds: vec![hold],
            tasks: Vec::new(),
            board: BoardReport {
                project_id: "proj-local".to_string(),
                next_cursor: Some(1),
                has_more: false,
                total_matched: None,
                total_open: 0,
                unattended_count: 0,
                counts: BTreeMap::new(),
                columns: Vec::new(),
            },
            task_notes: BTreeMap::new(),
            recent_actions: Vec::new(),
            mcp_servers: Vec::new(),
            missing_claude_hooks: Vec::new(),
            facts: Vec::new(),
            proposals: Vec::new(),
            handoffs: Vec::new(),
            messages: Vec::new(),
            open_questions: Vec::new(),
            recent_events: Vec::new(),
            cursors: BTreeMap::new(),
            unread_counts: BTreeMap::new(),
            dirty_files: Vec::new(),
            telemetry: crate::telemetry::TelemetrySummary::default(),
        };

        let md = render_snapshot_md(&snap);
        assert!(md.contains("### Active Holds"), "{md}");
        assert!(md.contains("freeze before tag"), "{md}");
        assert!(md.contains("### Shared Resources"), "{md}");
        assert!(md.contains("resource:watch-gpu"), "{md}");
        assert!(md.contains("bob@proj-remote"), "{md}");

        let mut st = WatchState::new();
        st.filter_query = "freeze".to_string();
        assert_eq!(filtered_holds(&snap, &st).len(), 1);
        st.filter_query = "src/lib.rs".to_string();
        assert_eq!(filtered_holds(&snap, &st).len(), 1);
        st.filter_query = "unrelated".to_string();
        assert!(filtered_holds(&snap, &st).is_empty());
    }
}
