use crate::error::AppError;
use crate::model::{Handoff, Message, Proposal, Session, Task};
use crate::util::path_matches_globs_with_exclusions;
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

const TAB_LABELS: [&str; 5] = ["Overview", "Chat", "Proposals", "Tasks", "Activity"];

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

struct WatchState {
    tab: usize,
    selected: [usize; 5],
    detail_scroll: u16,
    show_inactive: bool,
    newest_first: bool,
    toast: Option<(String, Instant)>,
    last_refresh: Instant,
}

impl WatchState {
    fn new() -> Self {
        Self {
            tab: 0,
            selected: [0; 5],
            detail_scroll: 0,
            show_inactive: false,
            newest_first: true,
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
            out.push_str(&format!(
                "- [#{} {}{}] **{}** -> `{}`: {}\n",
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

    Ok(())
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
                        break;
                    }
                }
            }
            if close_repo {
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

fn handle_key(
    key: KeyEvent,
    engine: &crate::Engine,
    snap: &mut WatchSnapshot,
    state: &mut WatchState,
) -> Result<bool, AppError> {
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
        KeyCode::Char('q') | KeyCode::Esc => return Ok(true),
        KeyCode::Char('1') => state.set_tab(0),
        KeyCode::Char('2') => state.set_tab(1),
        KeyCode::Char('3') => state.set_tab(2),
        KeyCode::Char('4') => state.set_tab(3),
        KeyCode::Char('5') => state.set_tab(4),
        KeyCode::Tab | KeyCode::Right => state.set_tab((state.tab + 1) % TAB_LABELS.len()),
        KeyCode::BackTab | KeyCode::Left => {
            state.set_tab((state.tab + TAB_LABELS.len() - 1) % TAB_LABELS.len());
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
            state.set_toast("Snapshot refreshed");
        }
        KeyCode::Char('a') if state.tab == 2 => {
            ratify_selected_proposal(engine, snap, state)?;
        }
        KeyCode::Char('d') if state.tab == 4 => {
            dismiss_selected_handoff(engine, snap, state)?;
        }
        _ => {}
    }
    Ok(false)
}

fn ratify_selected_proposal(
    engine: &crate::Engine,
    snap: &mut WatchSnapshot,
    state: &mut WatchState,
) -> Result<(), AppError> {
    let props = sorted_proposals(&snap.proposals);
    let Some(prop) = props.get(state.selected[2]).copied() else {
        state.set_toast("No proposal selected");
        return Ok(());
    };
    if prop.status != "open" && prop.status != "needs_human" {
        state.set_toast(format!(
            "Proposal `{}` is already `{}`",
            prop.id, prop.status
        ));
        return Ok(());
    }
    let prop_id = prop.id.clone();
    let outcome = engine.vote_proposal(
        Some("human"),
        Some("human"),
        prop_id.clone(),
        "agree".to_string(),
        Some("ratified in parley watch TUI".to_string()),
        false,
        true,
        false,
    )?;
    *snap = engine.watch_snapshot(200, 100)?;
    state.last_refresh = Instant::now();
    if let Some(fact) = outcome.ratified_fact {
        state.set_toast(format!("Ratified `{}` -> fact `{}`", prop_id, fact.key));
    } else {
        state.set_toast(format!("Ratified proposal `{}`", prop_id));
    }
    Ok(())
}

fn dismiss_selected_handoff(
    engine: &crate::Engine,
    snap: &mut WatchSnapshot,
    state: &mut WatchState,
) -> Result<(), AppError> {
    let handoffs = sorted_handoffs(&snap.handoffs);
    let Some(handoff) = handoffs.get(state.selected[4]).copied() else {
        state.set_toast("No handoff selected");
        return Ok(());
    };
    if handoff.status != "pending" {
        state.set_toast(format!(
            "Handoff `{}` is already `{}`",
            handoff.id, handoff.status
        ));
        return Ok(());
    }
    let hid = handoff.id.clone();
    let _ = engine.dismiss_handoff(Some("human"), Some("human"), &hid)?;
    *snap = engine.watch_snapshot(200, 100)?;
    state.last_refresh = Instant::now();
    state.set_toast(format!("Dismissed handoff `{}`", hid));
    Ok(())
}

fn current_list_len(snap: &WatchSnapshot, state: &WatchState) -> usize {
    match state.tab {
        0 => visible_sessions(snap, state.show_inactive).len(),
        1 => build_threads(&snap.messages).len(),
        2 => snap.proposals.len(),
        3 => visible_tasks(snap, state.show_inactive).len(),
        4 => snap.handoffs.len(),
        _ => 0,
    }
}

fn clamp_selection(snap: &WatchSnapshot, state: &mut WatchState) {
    let lens = [
        visible_sessions(snap, state.show_inactive).len(),
        build_threads(&snap.messages).len(),
        snap.proposals.len(),
        visible_tasks(snap, state.show_inactive).len(),
        snap.handoffs.len(),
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
    render_tabs(f, chunks[1], snap, state.tab);

    match state.tab {
        0 => render_overview(f, chunks[2], snap, state),
        1 => render_conversations(f, chunks[2], snap, state),
        2 => render_proposals(f, chunks[2], snap, state),
        3 => render_tasks(f, chunks[2], snap, state),
        4 => render_handoffs_events(f, chunks[2], snap, state),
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
        .filter(|s| s.status == "active" || s.status == "stale")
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

fn render_tabs(f: &mut Frame<'_>, area: Rect, snap: &WatchSnapshot, active_tab: usize) {
    let thread_cnt = build_threads(&snap.messages).len();
    let open_props = snap
        .proposals
        .iter()
        .filter(|p| p.status == "open" || p.status == "needs_human")
        .count();
    let open_tasks = snap
        .tasks
        .iter()
        .filter(|t| t.status != "done" && t.status != "cancelled")
        .count();
    let pending_handoffs = snap
        .handoffs
        .iter()
        .filter(|h| h.status == "pending")
        .count();

    let labels = [
        format!("1 {}", TAB_LABELS[0]),
        format!("2 {} ({})", TAB_LABELS[1], thread_cnt),
        format!(
            "3 {} ({}/{})",
            TAB_LABELS[2],
            open_props,
            snap.proposals.len()
        ),
        format!("4 {} ({}/{})", TAB_LABELS[3], open_tasks, snap.tasks.len()),
        format!("5 {} ({}p)", TAB_LABELS[4], pending_handoffs),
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
    let peers = visible_sessions(snap, state.show_inactive);
    let hidden_cnt = snap.sessions.len().saturating_sub(peers.len());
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
            let claims: Vec<String> = snap
                .claims
                .iter()
                .filter(|c| {
                    c.agent_id == s.agent_id && (c.status == "active" || c.status == "stale")
                })
                .map(|c| {
                    let mode_ch = c.mode.chars().next().unwrap_or('?');
                    if c.status == "stale" {
                        format!("{}[{mode_ch} lapsed]", c.globs.join(","))
                    } else {
                        format!("{}[{mode_ch}]", c.globs.join(","))
                    }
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
                "  +{} more pending handoff(s) in Tab 5",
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

    let threads = build_threads(&snap.messages);
    let selected = state.selected[1];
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
            for body_line in m.body.lines() {
                detail_lines.push(Line::from(format!("  {body_line}")));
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

    let props = sorted_proposals(&snap.proposals);
    let selected = state.selected[2];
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
                "Press [a] to ratify this proposal as human decision.",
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

fn render_tasks(f: &mut Frame<'_>, area: Rect, snap: &WatchSnapshot, state: &WatchState) {
    let cols = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([Constraint::Percentage(48), Constraint::Percentage(52)])
        .split(area);

    let tasks = visible_tasks(snap, state.show_inactive);
    let hidden_cnt = snap.tasks.len().saturating_sub(tasks.len());
    let selected = state.selected[3];
    let now_utc = chrono::Utc::now();
    let items: Vec<ListItem<'_>> = tasks
        .iter()
        .enumerate()
        .map(|(i, t)| {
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
            let kind_label = if t.kind == "request" {
                "[REQ] "
            } else {
                "[TASK] "
            };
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
            ListItem::new(Line::from(vec![
                Span::styled(
                    kind_label,
                    Style::default().fg(kind_color).add_modifier(Modifier::BOLD),
                ),
                Span::styled(format!("[{}] ", t.status), st_style),
                Span::styled(
                    format!("{} ({owner}{ci_tag})", truncate_line(&t.title, 40)),
                    text_style,
                ),
            ]))
        })
        .collect();

    let mut list_state = ListState::default();
    if !tasks.is_empty() {
        list_state.select(Some(selected.min(tasks.len() - 1)));
    }
    let list_title = if hidden_cnt > 0 {
        format!(
            "Tasks & Requests ({} open, {} done [h])",
            tasks.len(),
            hidden_cnt
        )
    } else {
        format!("Tasks & Requests ({})", tasks.len())
    };
    let task_list = List::new(items)
        .highlight_style(SEL_STYLE)
        .block(pane_block(list_title));
    f.render_stateful_widget(task_list, cols[0], &mut list_state);

    let detail_lines = if let Some(t) = tasks.get(selected).copied() {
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
                "Owner: {}   Updated by: {}",
                t.owner.as_deref().unwrap_or("unassigned"),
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
        lines
    } else {
        vec![Line::from(Span::styled(
            "No tasks or cross-lane requests recorded yet.",
            Style::default().fg(Color::Gray),
        ))]
    };

    let detail = Paragraph::new(detail_lines)
        .wrap(Wrap { trim: false })
        .scroll((state.detail_scroll, 0))
        .block(pane_block("Task Detail [J/K scroll]"));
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

    let handoffs = sorted_handoffs(&snap.handoffs);
    let selected = state.selected[4];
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
                "Press [d] to dismiss/supersede this pending handoff.",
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

fn render_footer(f: &mut Frame<'_>, area: Rect, state: &WatchState) {
    let text = if let Some(toast) = state.active_toast() {
        Line::from(vec![
            Span::styled(
                format!(" {toast} "),
                Style::default()
                    .fg(Color::Black)
                    .bg(Color::Green)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                "  [1-5/Tab] view  [↑↓/jk] select  [J/K] scroll  [h] history  [o] order  [r] refresh  [q] quit",
                Style::default().fg(Color::Gray),
            ),
        ])
    } else {
        Line::from(vec![
            Span::styled(" [1-5/Tab]", Style::default().fg(Color::Cyan)),
            Span::raw(" view "),
            Span::styled("[↑↓/jk]", Style::default().fg(Color::Cyan)),
            Span::raw(" select "),
            Span::styled("[J/K]", Style::default().fg(Color::Cyan)),
            Span::raw(" scroll "),
            Span::styled("[h]", Style::default().fg(Color::Cyan)),
            Span::raw(" history "),
            Span::styled("[o]", Style::default().fg(Color::Cyan)),
            Span::raw(" order "),
            Span::styled("[a]", Style::default().fg(Color::Cyan)),
            Span::raw(" ratify "),
            Span::styled("[d]", Style::default().fg(Color::Cyan)),
            Span::raw(" dismiss "),
            Span::styled("[r]", Style::default().fg(Color::Cyan)),
            Span::raw(" refresh "),
            Span::styled("[q]", Style::default().fg(Color::Cyan)),
            Span::raw(" quit"),
        ])
    };
    f.render_widget(Paragraph::new(text), area);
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

fn sorted_sessions(sessions: &[Session]) -> Vec<&Session> {
    let mut list: Vec<&Session> = sessions.iter().collect();
    list.sort_by_key(|s| {
        let rank = match s.status.as_str() {
            "active" => 0,
            "stale" => 1,
            "left" => 2,
            _ => 3,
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
        .filter(|s| s.status == "active" || s.status == "stale")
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

fn visible_tasks(snap: &WatchSnapshot, show_inactive: bool) -> Vec<&Task> {
    let sorted = sorted_tasks(&snap.tasks);
    if show_inactive {
        return sorted;
    }
    let open: Vec<&Task> = sorted
        .iter()
        .copied()
        .filter(|t| t.status != "done" && t.status != "cancelled")
        .collect();
    if open.is_empty() {
        sorted
    } else {
        open
    }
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
                } else {
                    t.clone()
                }
            })
            .collect::<Vec<_>>()
            .join(",");
    Line::from(vec![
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
    ])
}

fn status_style(status: &str) -> Style {
    match status {
        "active" | "done" | "ratified" | "accepted" => Style::default().fg(Color::Green),
        "stale" | "needs_human" | "in_progress" | "pending" => Style::default().fg(Color::Yellow),
        "blocked" | "expired" => Style::default().fg(Color::Red),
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
                    return format!("{short_h}·{hash}");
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
                "claude-code-corsairs-gambi-e381",
                "corsairs-gambit-604e3f0c"
            ),
            "claude·e381"
        );
        assert_eq!(
            short_agent_name(
                "antigravity-corsairs-gambi-bf28",
                "corsairs-gambit-604e3f0c"
            ),
            "antigravity·bf28"
        );
        assert_eq!(
            short_agent_name("claude-code-agent-sync-90b0", "parley-38d968cb"),
            "claude·90b0"
        );
        assert_eq!(
            short_agent_name("codex-bridge-layout", "corsairs-gambit-604e3f0c"),
            "codex-bridge-layout"
        );
        assert_eq!(
            short_agent_name("antigravity-parley", "parley-38d968cb"),
            "antigravity-parley"
        );
    }

    #[test]
    fn test_truncate_line() {
        assert_eq!(truncate_line("line1\n  line2  \n", 20), "line1 line2");
        assert_eq!(truncate_line("abcdefghij", 6), "abcde…");
        assert_eq!(truncate_line("abc", 10), "abc");
    }
}
