use crate::error::AppError;
use crate::model::{Message, Proposal, Session, Task};
use crate::util::path_matches_any_glob;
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
    Block, Borders, Cell, List, ListItem, ListState, Paragraph, Row, Table, Tabs, Wrap,
};
use ratatui::{Frame, Terminal};
use std::collections::BTreeMap;
use std::io::{self, Stdout};
use std::time::{Duration, Instant};

const TAB_TITLES: [&str; 5] = [
    "1 Overview",
    "2 Conversations",
    "3 Proposals & Decisions",
    "4 Tasks & Requests",
    "5 Handoffs & Events",
];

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
    toast: Option<(String, Instant)>,
    last_refresh: Instant,
}

impl WatchState {
    fn new() -> Self {
        Self {
            tab: 0,
            selected: [0; 5],
            toast: None,
            last_refresh: Instant::now(),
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
        "## parley watch (`{}`)\n- Branch: `{}` | Latest seq: `{}` | Active/stale peers: `{}` | Open proposals: `{}` | Open requests: `{}`\n- Store: `{}`\n",
        snap.project_id,
        snap.branch.as_deref().unwrap_or("-"),
        snap.latest_seq,
        active_peers,
        open_props,
        open_reqs,
        snap.store_dir
    ));
    let unclaimed = unclaimed_dirty_files(snap);
    if !unclaimed.is_empty() {
        out.push_str(&format!(
            "- Unclaimed dirty worktree files: `{}`\n",
            unclaimed.join("`, `")
        ));
    }

    out.push_str("\n### Peers & Claims\n");
    if snap.sessions.is_empty() {
        out.push_str("- (none)\n");
    } else {
        for s in &snap.sessions {
            let claims: Vec<String> = snap
                .claims
                .iter()
                .filter(|c| {
                    c.agent_id == s.agent_id && (c.status == "active" || c.status == "stale")
                })
                .map(|c| format!("{} [{}]", c.globs.join(","), c.mode))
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
            out.push_str(&format!(
                "- **{}** ({}, status: `{}`, lag: `{}`, branch: `{}`{}): {}\n",
                s.agent_id,
                s.harness,
                s.status,
                lag,
                s.branch.as_deref().unwrap_or("-"),
                parent_note,
                claim_str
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
                votes_summary(p)
            ));
        }
    }

    out.push_str("\n### Pinned & Active Facts\n");
    if snap.facts.is_empty() {
        out.push_str("- (none)\n");
    } else {
        for f in &snap.facts {
            let pin = if f.pinned { "[PIN] " } else { "" };
            out.push_str(&format!("- {pin}`{}`: {}\n", f.key, f.statement));
        }
    }

    out.push_str("\n### Tasks & Requests\n");
    if snap.tasks.is_empty() {
        out.push_str("- (none)\n");
    } else {
        for t in sorted_tasks(&snap.tasks) {
            let tag = if t.kind == "request" { "[REQ] " } else { "" };
            let owner = t.owner.as_deref().unwrap_or("unassigned");
            let scope = if t.scope.is_empty() {
                String::new()
            } else {
                format!(" scope=[{}]", t.scope.join(", "))
            };
            out.push_str(&format!(
                "- `{}` {tag}[{}] **{}** (owner: {}){}\n",
                t.id, t.status, t.title, owner, scope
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
        for h in &snap.handoffs {
            out.push_str(&format!(
                "- `{}` [{}] from **{}**: {}\n",
                h.id, h.status, h.from, h.summary
            ));
        }
    }

    out
}

/// Runs the interactive terminal UI until the user exits with `q`, `Esc`, or `Ctrl+C`.
pub fn run_watch_tui(engine: &crate::Engine, interval_ms: u64) -> Result<(), AppError> {
    let default_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let _ = disable_raw_mode();
        let _ = execute!(io::stdout(), LeaveAlternateScreen);
        default_hook(info);
    }));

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

fn handle_key(
    key: KeyEvent,
    engine: &crate::Engine,
    snap: &mut WatchSnapshot,
    state: &mut WatchState,
) -> Result<bool, AppError> {
    if key.modifiers.contains(KeyModifiers::CONTROL) && matches!(key.code, KeyCode::Char('c')) {
        return Ok(true);
    }

    match key.code {
        KeyCode::Char('q') | KeyCode::Esc => return Ok(true),
        KeyCode::Char('1') => state.tab = 0,
        KeyCode::Char('2') => state.tab = 1,
        KeyCode::Char('3') => state.tab = 2,
        KeyCode::Char('4') => state.tab = 3,
        KeyCode::Char('5') => state.tab = 4,
        KeyCode::Tab | KeyCode::Right => state.tab = (state.tab + 1) % TAB_TITLES.len(),
        KeyCode::BackTab | KeyCode::Left => {
            state.tab = (state.tab + TAB_TITLES.len() - 1) % TAB_TITLES.len();
        }
        KeyCode::Down | KeyCode::Char('j') => {
            let max_len = current_list_len(snap, state.tab);
            if max_len > 0 && state.selected[state.tab] + 1 < max_len {
                state.selected[state.tab] += 1;
            }
        }
        KeyCode::Up | KeyCode::Char('k') => {
            state.selected[state.tab] = state.selected[state.tab].saturating_sub(1);
        }
        KeyCode::Char('r') => {
            *snap = engine.watch_snapshot(200, 100)?;
            state.last_refresh = Instant::now();
            state.set_toast("Snapshot refreshed");
        }
        KeyCode::Char('a') if state.tab == 2 => {
            ratify_selected_proposal(engine, snap, state)?;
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
        state.set_toast(format!(
            "Ratified `{}` -> active fact `{}`",
            prop_id, fact.key
        ));
    } else {
        state.set_toast(format!("Ratified proposal `{}`", prop_id));
    }
    Ok(())
}

fn current_list_len(snap: &WatchSnapshot, tab: usize) -> usize {
    match tab {
        0 => snap.sessions.len(),
        1 => build_threads(&snap.messages).len(),
        2 => snap.proposals.len(),
        3 => snap.tasks.len(),
        4 => snap.handoffs.len(),
        _ => 0,
    }
}

fn clamp_selection(snap: &WatchSnapshot, state: &mut WatchState) {
    for (tab, selected) in state.selected.iter_mut().enumerate().take(TAB_TITLES.len()) {
        let len = current_list_len(snap, tab);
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
            Constraint::Length(3),
            Constraint::Length(3),
            Constraint::Min(8),
            Constraint::Length(2),
        ])
        .split(f.area());

    render_header(f, chunks[0], snap, refresh_every);
    render_tabs(f, chunks[1], state.tab);

    match state.tab {
        0 => render_overview(f, chunks[2], snap, state.selected[0]),
        1 => render_conversations(f, chunks[2], snap, state.selected[1]),
        2 => render_proposals(f, chunks[2], snap, state.selected[2]),
        3 => render_tasks(f, chunks[2], snap, state.selected[3]),
        4 => render_handoffs_events(f, chunks[2], snap, state.selected[4]),
        _ => {}
    }

    render_footer(f, chunks[3], state);
}

fn render_header(f: &mut Frame<'_>, area: Rect, snap: &WatchSnapshot, refresh_every: Duration) {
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

    let mut spans = vec![
        Span::styled(
            " PARLEY WATCH ",
            Style::default()
                .fg(Color::Black)
                .bg(Color::Cyan)
                .add_modifier(Modifier::BOLD),
        ),
        Span::raw(format!(
            " project: {}  branch: {}  seq: {}  peers: {}  open-props: {}  open-reqs: {}  poll: {}ms",
            snap.project_id,
            snap.branch.as_deref().unwrap_or("-"),
            snap.latest_seq,
            active_peers,
            open_props,
            open_reqs,
            refresh_every.as_millis()
        )),
    ];
    if needs_human > 0 {
        spans.push(Span::raw("  "));
        spans.push(Span::styled(
            format!(" NEEDS_HUMAN: {needs_human} "),
            Style::default()
                .fg(Color::Black)
                .bg(Color::Yellow)
                .add_modifier(Modifier::BOLD),
        ));
    }

    let header = Paragraph::new(Line::from(spans))
        .block(Block::default().borders(Borders::ALL).title("Status"));
    f.render_widget(header, area);
}

fn render_tabs(f: &mut Frame<'_>, area: Rect, active_tab: usize) {
    let titles: Vec<Line<'_>> = TAB_TITLES.iter().map(|t| Line::from(*t)).collect();
    let tabs = Tabs::new(titles)
        .select(active_tab)
        .block(Block::default().borders(Borders::ALL).title("Views"))
        .highlight_style(
            Style::default()
                .fg(Color::Cyan)
                .add_modifier(Modifier::BOLD),
        );
    f.render_widget(tabs, area);
}

fn render_overview(f: &mut Frame<'_>, area: Rect, snap: &WatchSnapshot, selected_peer: usize) {
    let rows = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Percentage(52), Constraint::Percentage(48)])
        .split(area);
    let top_cols = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([Constraint::Percentage(58), Constraint::Percentage(42)])
        .split(rows[0]);
    let bot_cols = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([Constraint::Percentage(50), Constraint::Percentage(50)])
        .split(rows[1]);

    // Top-left: Peers & Claims
    let sessions = sorted_sessions(&snap.sessions);
    let peer_rows: Vec<Row<'_>> = sessions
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
                    format!(
                        "{}[{}]",
                        c.globs.join(","),
                        c.mode.chars().next().unwrap_or('?')
                    )
                })
                .collect();
            let claim_text = if claims.is_empty() {
                "-".to_string()
            } else {
                claims.join(", ")
            };
            let style = if i == selected_peer {
                Style::default()
                    .bg(Color::DarkGray)
                    .add_modifier(Modifier::BOLD)
            } else {
                status_style(&s.status)
            };
            let agent_label = match s.parent_agent_id.as_deref() {
                Some(p) => format!("{} ↳{}", s.agent_id, p),
                None => s.agent_id.clone(),
            };
            let lag = peer_lag_text(snap, &s.agent_id);
            Row::new(vec![
                Cell::from(agent_label),
                Cell::from(s.harness.clone()),
                Cell::from(s.status.clone()),
                Cell::from(lag),
                Cell::from(s.branch.clone().unwrap_or_else(|| "-".to_string())),
                Cell::from(claim_text),
            ])
            .style(style)
        })
        .collect();
    let peers_table = Table::new(
        peer_rows,
        [
            Constraint::Length(20),
            Constraint::Length(11),
            Constraint::Length(8),
            Constraint::Length(6),
            Constraint::Length(11),
            Constraint::Min(12),
        ],
    )
    .header(
        Row::new([
            "Agent",
            "Harness",
            "Status",
            "Lag",
            "Branch",
            "Active Claims",
        ])
        .style(
            Style::default()
                .fg(Color::Cyan)
                .add_modifier(Modifier::BOLD),
        ),
    )
    .block(
        Block::default()
            .borders(Borders::ALL)
            .title(format!("Peers & Claims ({})", sessions.len())),
    );
    f.render_widget(peers_table, top_cols[0]);

    // Top-right: Urgent Queue (Proposals needing review/open, open requests, pending handoffs)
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
            Span::raw(format!("{} (r{}/{}) ", p.title, p.round, p.max_rounds)),
            Span::styled(votes_summary(p), Style::default().fg(Color::DarkGray)),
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
            Span::raw(format!("{} ({})", t.title, t.scope.join(","))),
        ]));
    }
    for h in snap.handoffs.iter().filter(|h| h.status == "pending") {
        urgent_lines.push(Line::from(vec![
            Span::styled(
                "[HANDOFF] ",
                Style::default()
                    .fg(Color::Green)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::raw(format!("{}: {}", h.from, h.summary)),
        ]));
    }
    let unclaimed = unclaimed_dirty_files(snap);
    if !unclaimed.is_empty() {
        urgent_lines.push(Line::from(vec![
            Span::styled(
                "[UNCLAIMED] ",
                Style::default().fg(Color::Red).add_modifier(Modifier::BOLD),
            ),
            Span::raw(unclaimed.join(", ")),
        ]));
    }
    if urgent_lines.is_empty() {
        urgent_lines.push(Line::from(Span::styled(
            "No open proposals, incoming requests, or pending handoffs.",
            Style::default().fg(Color::DarkGray),
        )));
    }
    let urgent = Paragraph::new(urgent_lines)
        .wrap(Wrap { trim: false })
        .block(Block::default().borders(Borders::ALL).title("Action Queue"));
    f.render_widget(urgent, top_cols[1]);

    // Bottom-left: Pinned Invariants & Active Facts
    let mut fact_lines: Vec<Line<'_>> = snap
        .facts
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
                Span::raw(fact.statement.clone()),
            ])
        })
        .collect();
    if fact_lines.is_empty() {
        fact_lines.push(Line::from("No active facts yet."));
    }
    let facts_widget = Paragraph::new(fact_lines).wrap(Wrap { trim: false }).block(
        Block::default()
            .borders(Borders::ALL)
            .title(format!("Agreements & Facts ({})", snap.facts.len())),
    );
    f.render_widget(facts_widget, bot_cols[0]);

    // Bottom-right: Latest Conversations
    let recent_start = snap.messages.len().saturating_sub(12);
    let mut msg_lines: Vec<Line<'_>> = snap.messages[recent_start..]
        .iter()
        .rev()
        .map(format_message_line)
        .collect();
    if msg_lines.is_empty() {
        msg_lines.push(Line::from("No messages recorded yet."));
    }
    let msgs_widget = Paragraph::new(msg_lines).wrap(Wrap { trim: false }).block(
        Block::default()
            .borders(Borders::ALL)
            .title(format!("Latest Messages ({})", snap.messages.len())),
    );
    f.render_widget(msgs_widget, bot_cols[1]);
}

fn render_conversations(f: &mut Frame<'_>, area: Rect, snap: &WatchSnapshot, selected: usize) {
    let cols = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([Constraint::Percentage(32), Constraint::Percentage(68)])
        .split(area);

    let threads = build_threads(&snap.messages);
    let items: Vec<ListItem<'_>> = threads
        .iter()
        .map(|t| {
            let last_actor = t.messages.last().map(|m| m.from.as_str()).unwrap_or("-");
            ListItem::new(Line::from(vec![
                Span::styled(
                    format!("{} ", t.name),
                    Style::default().add_modifier(Modifier::BOLD),
                ),
                Span::styled(
                    format!("({} msgs, last: {})", t.messages.len(), last_actor),
                    Style::default().fg(Color::DarkGray),
                ),
            ]))
        })
        .collect();

    let mut list_state = ListState::default();
    if !threads.is_empty() {
        list_state.select(Some(selected.min(threads.len() - 1)));
    }
    let thread_list = List::new(items)
        .highlight_style(
            Style::default()
                .bg(Color::DarkGray)
                .fg(Color::Cyan)
                .add_modifier(Modifier::BOLD),
        )
        .block(
            Block::default()
                .borders(Borders::ALL)
                .title(format!("Threads ({})", threads.len())),
        );
    f.render_stateful_widget(thread_list, cols[0], &mut list_state);

    let detail_lines: Vec<Line<'_>> = if let Some(thread) = threads.get(selected) {
        thread
            .messages
            .iter()
            .map(|m| format_message_line(m))
            .collect()
    } else {
        vec![Line::from("No messages recorded yet.")]
    };
    let title = threads
        .get(selected)
        .map(|t| format!("Thread `{}`", t.name))
        .unwrap_or_else(|| "Messages".to_string());
    let detail = Paragraph::new(detail_lines)
        .wrap(Wrap { trim: false })
        .block(Block::default().borders(Borders::ALL).title(title));
    f.render_widget(detail, cols[1]);
}

fn render_proposals(f: &mut Frame<'_>, area: Rect, snap: &WatchSnapshot, selected: usize) {
    let cols = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([Constraint::Percentage(42), Constraint::Percentage(58)])
        .split(area);

    let props = sorted_proposals(&snap.proposals);
    let items: Vec<ListItem<'_>> = props
        .iter()
        .map(|p| {
            let color = match p.status.as_str() {
                "needs_human" => Color::Yellow,
                "open" => Color::Cyan,
                "ratified" => Color::Green,
                _ => Color::DarkGray,
            };
            ListItem::new(Line::from(vec![
                Span::styled(
                    format!("[{}] ", p.status),
                    Style::default().fg(color).add_modifier(Modifier::BOLD),
                ),
                Span::raw(format!("{} (r{}/{})", p.title, p.round, p.max_rounds)),
            ]))
        })
        .collect();

    let mut list_state = ListState::default();
    if !props.is_empty() {
        list_state.select(Some(selected.min(props.len() - 1)));
    }
    let prop_list = List::new(items)
        .highlight_style(
            Style::default()
                .bg(Color::DarkGray)
                .add_modifier(Modifier::BOLD),
        )
        .block(
            Block::default()
                .borders(Borders::ALL)
                .title(format!("Proposals ({})", props.len())),
        );
    f.render_stateful_widget(prop_list, cols[0], &mut list_state);

    let detail_lines = if let Some(p) = props.get(selected).copied() {
        let mut lines = vec![
            Line::from(vec![
                Span::styled("ID: ", Style::default().fg(Color::Cyan)),
                Span::raw(format!("{}   Status: {}", p.id, p.status)),
            ]),
            Line::from(vec![
                Span::styled("Title: ", Style::default().fg(Color::Cyan)),
                Span::styled(
                    p.title.clone(),
                    Style::default().add_modifier(Modifier::BOLD),
                ),
            ]),
            Line::from(format!(
                "Author: {} | Key: {} | Thread: {} | Round: {}/{}",
                p.author,
                p.key.as_deref().unwrap_or("-"),
                p.thread_id,
                p.round,
                p.max_rounds
            )),
            Line::from(format!(
                "Scope: {}",
                if p.scope.is_empty() {
                    "-".to_string()
                } else {
                    p.scope.join(", ")
                }
            )),
            Line::from(""),
            Line::from(Span::styled(
                "Proposal Body:",
                Style::default()
                    .fg(Color::Cyan)
                    .add_modifier(Modifier::BOLD),
            )),
            Line::from(p.body.clone()),
            Line::from(""),
            Line::from(Span::styled(
                format!("Votes ({}):", p.votes.len()),
                Style::default()
                    .fg(Color::Cyan)
                    .add_modifier(Modifier::BOLD),
            )),
        ];
        for v in &p.votes {
            let note = v
                .note
                .as_deref()
                .map(|n| format!(" — {n}"))
                .unwrap_or_default();
            lines.push(Line::from(format!(
                "  - {} [{}]{}",
                v.agent_id, v.stance, note
            )));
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
        vec![Line::from("No proposals recorded yet.")]
    };

    let detail = Paragraph::new(detail_lines)
        .wrap(Wrap { trim: false })
        .block(
            Block::default()
                .borders(Borders::ALL)
                .title("Proposal & Decision Detail"),
        );
    f.render_widget(detail, cols[1]);
}

fn render_tasks(f: &mut Frame<'_>, area: Rect, snap: &WatchSnapshot, selected: usize) {
    let cols = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([Constraint::Percentage(48), Constraint::Percentage(52)])
        .split(area);

    let tasks = sorted_tasks(&snap.tasks);
    let items: Vec<ListItem<'_>> = tasks
        .iter()
        .map(|t| {
            let kind_span = if t.kind == "request" {
                Span::styled(
                    "[REQ] ",
                    Style::default()
                        .fg(Color::Magenta)
                        .add_modifier(Modifier::BOLD),
                )
            } else {
                Span::styled("[TASK] ", Style::default().fg(Color::Cyan))
            };
            let owner = t.owner.as_deref().unwrap_or("unassigned");
            ListItem::new(Line::from(vec![
                kind_span,
                Span::styled(format!("[{}] ", t.status), status_style(&t.status)),
                Span::raw(format!("{} ({})", t.title, owner)),
            ]))
        })
        .collect();

    let mut list_state = ListState::default();
    if !tasks.is_empty() {
        list_state.select(Some(selected.min(tasks.len() - 1)));
    }
    let task_list = List::new(items)
        .highlight_style(
            Style::default()
                .bg(Color::DarkGray)
                .add_modifier(Modifier::BOLD),
        )
        .block(
            Block::default()
                .borders(Borders::ALL)
                .title(format!("Tasks & Cross-Lane Requests ({})", tasks.len())),
        );
    f.render_stateful_widget(task_list, cols[0], &mut list_state);

    let detail_lines = if let Some(t) = tasks.get(selected).copied() {
        let mut lines = vec![
            Line::from(format!(
                "ID: {} | Kind: {} | Status: {}",
                t.id, t.kind, t.status
            )),
            Line::from(Span::styled(
                t.title.clone(),
                Style::default().add_modifier(Modifier::BOLD),
            )),
            Line::from(format!(
                "Owner: {} | Updated by: {}",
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
        if !t.doc_refs.is_empty() {
            lines.push(Line::from(format!("Docs: {}", t.doc_refs.join(", "))));
        }
        lines
    } else {
        vec![Line::from("No tasks or cross-lane requests recorded yet.")]
    };

    let detail = Paragraph::new(detail_lines)
        .wrap(Wrap { trim: false })
        .block(Block::default().borders(Borders::ALL).title("Task Detail"));
    f.render_widget(detail, cols[1]);
}

fn render_handoffs_events(f: &mut Frame<'_>, area: Rect, snap: &WatchSnapshot, selected: usize) {
    let rows = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Percentage(45), Constraint::Percentage(55)])
        .split(area);
    let top_cols = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([Constraint::Percentage(42), Constraint::Percentage(58)])
        .split(rows[0]);

    let items: Vec<ListItem<'_>> = snap
        .handoffs
        .iter()
        .map(|h| {
            let to = h.to.as_deref().unwrap_or("anyone");
            ListItem::new(Line::from(vec![
                Span::styled(format!("[{}] ", h.status), status_style(&h.status)),
                Span::raw(format!("{} -> {}: {}", h.from, to, h.summary)),
            ]))
        })
        .collect();

    let mut list_state = ListState::default();
    if !snap.handoffs.is_empty() {
        list_state.select(Some(selected.min(snap.handoffs.len() - 1)));
    }
    let handoff_list = List::new(items)
        .highlight_style(
            Style::default()
                .bg(Color::DarkGray)
                .add_modifier(Modifier::BOLD),
        )
        .block(
            Block::default()
                .borders(Borders::ALL)
                .title(format!("Handoffs ({})", snap.handoffs.len())),
        );
    f.render_stateful_widget(handoff_list, top_cols[0], &mut list_state);

    let handoff_detail = if let Some(h) = snap.handoffs.get(selected) {
        let mut lines = vec![
            Line::from(format!(
                "ID: {} | Status: {} | From: {} -> {}",
                h.id,
                h.status,
                h.from,
                h.to.as_deref().unwrap_or("anyone")
            )),
            Line::from(format!(
                "Task: {} | Branch: {} | Accepted by: {}",
                h.task_id.as_deref().unwrap_or("-"),
                h.branch.as_deref().unwrap_or("-"),
                h.accepted_by.as_deref().unwrap_or("-")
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
        lines
    } else {
        vec![Line::from("No handoffs recorded yet.")]
    };
    let detail_widget = Paragraph::new(handoff_detail)
        .wrap(Wrap { trim: false })
        .block(
            Block::default()
                .borders(Borders::ALL)
                .title("Handoff Detail"),
        );
    f.render_widget(detail_widget, top_cols[1]);

    // Bottom: Raw events stream
    let event_rows: Vec<Row<'_>> = snap
        .recent_events
        .iter()
        .map(|ev| {
            Row::new(vec![
                Cell::from(format!("#{}", ev.seq)),
                Cell::from(short_ts(&ev.ts).to_string()),
                Cell::from(ev.actor.clone()),
                Cell::from(ev.event_type.clone()),
                Cell::from(ev.entity_id.clone().unwrap_or_else(|| "-".to_string())),
            ])
        })
        .collect();
    let event_table = Table::new(
        event_rows,
        [
            Constraint::Length(6),
            Constraint::Length(12),
            Constraint::Length(18),
            Constraint::Length(22),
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
    .block(
        Block::default()
            .borders(Borders::ALL)
            .title(format!("Event Log ({})", snap.recent_events.len())),
    );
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
            Span::raw("  |  1-5/Tab views  j/k or ↑/↓ select  a ratify (Tab 3)  r refresh  q quit"),
        ])
    } else {
        Line::from(Span::styled(
            " 1-5 / Tab: switch tab   j/k or ↑/↓: select   a: ratify proposal (Tab 3)   r: refresh   q/Esc: quit",
            Style::default().fg(Color::DarkGray),
        ))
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

fn votes_summary(p: &Proposal) -> String {
    p.votes
        .iter()
        .map(|v| format!("{}:{}", v.agent_id, v.stance))
        .collect::<Vec<_>>()
        .join(", ")
}

fn format_message_line(m: &Message) -> Line<'static> {
    let kind_color = match m.kind.as_str() {
        "blocker" => Color::Red,
        "request" => Color::Magenta,
        "question" => Color::Yellow,
        "warning" => Color::LightYellow,
        _ => Color::Green,
    };
    Line::from(vec![
        Span::styled(
            format!("[#{} {}] ", m.seq, m.kind),
            Style::default().fg(kind_color).add_modifier(Modifier::BOLD),
        ),
        Span::styled(
            format!("{} -> {}: ", m.from, m.to.join(",")),
            Style::default().add_modifier(Modifier::BOLD),
        ),
        Span::raw(m.body.clone()),
    ])
}

fn status_style(status: &str) -> Style {
    match status {
        "active" | "done" | "ratified" | "accepted" => Style::default().fg(Color::Green),
        "stale" | "needs_human" | "in_progress" | "pending" => Style::default().fg(Color::Yellow),
        "blocked" | "expired" => Style::default().fg(Color::Red),
        _ => Style::default().fg(Color::DarkGray),
    }
}

fn peer_lag_text(snap: &WatchSnapshot, agent_id: &str) -> String {
    match snap.cursors.get(agent_id).copied() {
        Some(cur) if cur >= snap.latest_seq => "ok".to_string(),
        Some(cur) => format!("-{}", snap.latest_seq - cur),
        None => "-".to_string(),
    }
}

fn unclaimed_dirty_files(snap: &WatchSnapshot) -> Vec<String> {
    if snap.dirty_files.is_empty() {
        return Vec::new();
    }
    let active_globs: Vec<String> = snap
        .claims
        .iter()
        .filter(|c| c.status == "active" || c.status == "stale")
        .flat_map(|c| c.globs.iter().cloned())
        .collect();
    snap.dirty_files
        .iter()
        .filter(|p| !p.starts_with(".parley/") && !path_matches_any_glob(p, &active_globs))
        .cloned()
        .collect()
}

fn short_ts(ts: &str) -> &str {
    ts.split('T')
        .nth(1)
        .and_then(|rest| rest.get(..8))
        .unwrap_or(ts)
}
