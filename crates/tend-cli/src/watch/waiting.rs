//! The screen `tend watch` opens on: who waits for the person, what they ask,
//! and the live screen of the selected one.
//!
//! The list is `tend go`'s own queue ([`crate::attend::waiting_queue`]), so
//! Enter on the first row lands where `tend go` would. The preview is a
//! picture: nothing typed here reaches the agent. Every other action belongs
//! to the tree, one Tab away.

use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

use super::{
    agent_kind_short, build_pane_capture_body_on, humanize_since, onboarding_empty,
    render_empty_table, sanitize_terminal, truncate_cell, watch_theme, Action, Agent, AgentKind,
    AgentState, App, HintLevel, KeyCode, KeyModifiers, Line, Modifier, OffsetDateTime, PaneInfo,
    PaneKey, PaneNode, Paragraph, QuickAction, Rect, Span, Style, TopologySnapshot, WatchScreen,
    WatchThemeSpec, WindowNode,
};
use ratatui::Frame;
use tend::HostKind;

use crate::attend::Target;

/// Below this width the provider column and the long key labels are dropped.
const WIDE: usize = 72;

/// One agent that waits for the person.
#[derive(Debug, Clone)]
pub(crate) struct WaitingRow {
    id: (AgentKind, String),
    pub(super) name: String,
    session: String,
    since: OffsetDateTime,
    pub(super) question: String,
    /// `None` when the agent's pane is no longer listed.
    pane: Option<PaneKey>,
    /// Its tmux pane and the server it was recorded on. The listed pane's
    /// server is only a name, and two servers can share one.
    tmux: Option<Target>,
}

impl WaitingRow {
    /// The server its picture is read from, as the capture is labelled.
    fn picture_socket(&self) -> Option<&str> {
        self.tmux
            .as_ref()
            .and_then(|target| target.endpoint.as_deref())
            .or_else(|| Some(self.pane.as_ref()?.window.session.endpoint.socket.as_str()))
    }
}

/// What the waiting screen shows, rebuilt with every refresh.
#[derive(Debug, Default)]
pub(crate) struct WaitingView {
    /// Whether any data arrived yet: before that, "nobody" is not known.
    loaded: bool,
    pub(super) rows: Vec<WaitingRow>,
    /// Agents that wait but have no pane to go to.
    paneless: usize,
    working: Vec<String>,
    idle: Vec<String>,
    /// The selected agent, not its row: the list reorders under the cursor.
    selected: Option<(AgentKind, String)>,
    /// Set by the last render, so the capture loop reads a pane only while
    /// its picture is on screen.
    pub(super) preview_visible: bool,
    /// Why Enter did not go to an agent, in place of its picture.
    blocked: Option<((AgentKind, String), String)>,
}

impl WaitingView {
    /// Keep `why` on screen until the cursor moves. False when there is no
    /// room for it.
    pub(super) fn block(&mut self, why: String) -> bool {
        let id = self.selected_row().map(|row| row.id.clone());
        self.blocked = id.map(|id| (id, why));
        self.preview_visible && self.blocked.is_some()
    }

    pub(super) fn refresh(
        &mut self,
        agents: &[Agent],
        panes: &[PaneInfo],
        topology: &TopologySnapshot,
    ) {
        let previous = self.index();
        let canonical = tend::tmux::canonical_panes(panes);
        let (waiting, paneless) = crate::attend::waiting_queue(agents, &canonical);
        self.rows = waiting
            .into_iter()
            .map(|agent| waiting_row(agent, topology))
            .collect();
        name_twins(&mut self.rows, topology);
        self.paneless = paneless;
        self.working = names(agents, topology, |state| {
            matches!(state, AgentState::Working | AgentState::Starting)
        });
        self.idle = names(agents, topology, |state| state == AgentState::Idle);
        self.loaded = true;
        // An answered agent leaves the list: stay at its place, not the top.
        if self.position().is_none() {
            self.select(previous);
        }
    }

    fn position(&self) -> Option<usize> {
        let selected = self.selected.as_ref()?;
        self.rows.iter().position(|row| row.id == *selected)
    }

    fn index(&self) -> usize {
        self.position().unwrap_or(0)
    }

    fn select(&mut self, index: usize) {
        self.blocked = None;
        self.selected = self
            .rows
            .get(index.min(self.rows.len().saturating_sub(1)))
            .map(|row| row.id.clone());
    }

    pub(super) fn selected_row(&self) -> Option<&WaitingRow> {
        self.rows.get(self.index())
    }

    /// The pane whose picture is on screen, for the shared capture loop.
    pub(super) fn capture_pane(&self) -> Option<&PaneKey> {
        self.preview_visible
            .then(|| self.selected_row()?.pane.as_ref())
            .flatten()
    }

    /// What the capture loop reads for [`Self::capture_pane`]: the pane on
    /// the server it was recorded on.
    pub(super) fn capture_target(&self) -> Option<(&PaneKey, Option<&Target>, Option<&str>)> {
        let pane = self.capture_pane()?;
        let row = self.selected_row()?;
        Some((pane, row.tmux.as_ref(), row.picture_socket()))
    }

    fn total(&self) -> usize {
        self.rows.len() + self.paneless
    }
}

/// The window and pane an agent runs in.
fn locate<'a>(
    agent: &Agent,
    topology: &'a TopologySnapshot,
) -> Option<(&'a str, &'a WindowNode, &'a PaneNode)> {
    let pane_id = agent.pane.as_deref()?;
    let mut found = None;
    for session in &topology.sessions {
        for window in &session.windows {
            for pane in window.panes.iter().filter(|p| p.key.pane_id == pane_id) {
                let owns = pane.agent.as_ref().is_some_and(|owner| {
                    owner.kind == agent.kind && owner.session_id == agent.session_id
                });
                let same_server = agent.tmux_socket.as_deref().map(|socket| {
                    tend::backend::pane_endpoints_match(
                        Some(pane_id),
                        &session.key.endpoint.socket,
                        socket,
                    ) && (session.key.endpoint.host != HostKind::Tmux
                        || tend::tmux::same_socket(&session.key.endpoint.socket, socket))
                });
                // The tree gives a row to a pane by its server's short name,
                // which two servers can share: the recorded one decides.
                if owns && same_server != Some(false) {
                    return Some((&session.name, window, pane));
                }
                // Pane ids repeat across servers, so a row without its server
                // is not enough to pick one.
                if same_server == Some(true) {
                    found = Some((session.name.as_str(), window, pane));
                }
            }
        }
    }
    found
}

/// A listed tmux pane with the id and server name `agent` was recorded with,
/// when [`locate`] cannot say whose it is because two servers share the name.
/// It proves only that such a pane is listed: the recorded server, not this
/// row, says which one is read and opened.
fn listed_twin(agent: &Agent, topology: &TopologySnapshot) -> Option<PaneKey> {
    let (pane_id, socket) = (agent.pane.as_deref()?, agent.tmux_socket.as_deref()?);
    topology
        .sessions
        .iter()
        .filter(|session| session.key.endpoint.host == HostKind::Tmux)
        .filter(|session| {
            tend::backend::pane_endpoints_match(Some(pane_id), &session.key.endpoint.socket, socket)
        })
        .flat_map(|session| &session.windows)
        .flat_map(|window| &window.panes)
        .find(|pane| pane.key.pane_id == pane_id)
        .map(|pane| pane.key.clone())
}

fn agent_name(agent: &Agent, topology: &TopologySnapshot) -> String {
    let located = locate(agent, topology);
    let name = located
        .map(|(session, window, pane)| {
            let given = crate::status_triage::is_given_name(&window.name, &pane.current_command);
            [
                given.then_some(window.name.as_str()),
                pane.agent_alias.as_deref(),
            ]
            .into_iter()
            .flatten()
            .find(|name| !name.trim().is_empty())
            .unwrap_or(session)
        })
        .or(agent.pane.as_deref())
        .unwrap_or(&agent.session_id);
    let name = one_line(name);
    // Only a window is named by `tend new`; an alias is the person's own.
    if located.is_some_and(|(_, window, _)| one_line(&window.name) == name) {
        return crate::status_triage::task_words(&name).unwrap_or(name);
    }
    name
}

fn waiting_row(agent: &Agent, topology: &TopologySnapshot) -> WaitingRow {
    let located = locate(agent, topology);
    let pane = located.map_or_else(
        || listed_twin(agent, topology),
        |(_, _, pane)| Some(pane.key.clone()),
    );
    let tmux = pane
        .as_ref()
        .map(|key| (key, &key.window.session.endpoint))
        .filter(|(_, endpoint)| endpoint.host == HostKind::Tmux)
        .map(|(key, endpoint)| Target {
            pane: key.pane_id.clone(),
            // Without a server of its own, the one it was found on: the pane
            // shown and the pane opened are then one.
            endpoint: agent
                .tmux_socket
                .clone()
                .or_else(|| Some(endpoint.socket.clone())),
        });
    WaitingRow {
        id: (agent.kind, agent.session_id.clone()),
        name: agent_name(agent, topology),
        session: located.map_or_else(String::new, |(session, _, _)| one_line(session)),
        since: agent.state_entered_at,
        question: question(agent),
        pane,
        tmux,
    }
}

/// Agents that share a window share its name: add their aliases.
fn name_twins(rows: &mut [WaitingRow], topology: &TopologySnapshot) {
    let taken: Vec<String> = rows.iter().map(|row| row.name.clone()).collect();
    for row in rows {
        // Without a session the pane was not told from its twin's: neither
        // is its alias.
        if row.session.is_empty() || taken.iter().filter(|name| **name == row.name).count() < 2 {
            continue;
        }
        let alias = topology
            .sessions
            .iter()
            .flat_map(|session| &session.windows)
            .flat_map(|window| &window.panes)
            .find(|pane| Some(&pane.key) == row.pane.as_ref())
            .and_then(|pane| pane.agent_alias.as_deref())
            .map(one_line);
        if let Some(alias) = alias.filter(|alias| !alias.is_empty() && *alias != row.name) {
            row.name = format!("{}/{alias}", row.name);
        }
    }
}

/// What the agent asks, on one line. `row_text` is what `tend status` shows;
/// when nothing was asked in words it falls back to the last prompt, which is
/// the person's own text and no question.
fn question(agent: &Agent) -> String {
    let asked = agent.awaiting_reply().is_some()
        || agent
            .last_notification
            .as_deref()
            .is_some_and(|note| !note.trim().is_empty());
    if asked {
        let text = crate::status_triage::row_text(agent, false);
        return one_line(text.strip_prefix("? ").unwrap_or(&text));
    }
    match agent.state {
        AgentState::Error => "Stopped on an error",
        AgentState::WaitingChoice => "Waits for your choice",
        _ => "Waits for your answer",
    }
    .to_string()
}

fn one_line(text: &str) -> String {
    sanitize_terminal(text)
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

/// Names of the agents in a pane that do not wait, latest activity first.
fn names(
    agents: &[Agent],
    topology: &TopologySnapshot,
    wanted: impl Fn(AgentState) -> bool,
) -> Vec<String> {
    let mut found: Vec<&Agent> = agents
        .iter()
        .filter(|agent| agent.pane.is_some() && wanted(agent.state))
        .filter(|agent| !crate::attend::agent_needs_attention(agent))
        .collect();
    found.sort_by_key(|agent| std::cmp::Reverse(agent.last_activity_at));
    found
        .into_iter()
        .map(|agent| agent_name(agent, topology))
        .collect()
}

// ---- keys

/// Keys of the waiting screen. `None` hands the key on: only what does not
/// touch the tree's hidden cursor passes.
pub(super) fn handle_waiting_key(
    code: KeyCode,
    modifiers: KeyModifiers,
    app: &mut App,
) -> Option<Action> {
    if app.waiting.loaded
        && onboarding_empty(app)
        && !matches!(code, KeyCode::Tab | KeyCode::Char('/' | 'M'))
    {
        // No agent and no pane: the start screen is drawn, with its own keys.
        // What acts on the tree still opens it first.
        return None;
    }
    if modifiers.contains(KeyModifiers::ALT) {
        return match code {
            KeyCode::Char('1' | '2' | '3' | '?' | 'e' | 'E' | 'r' | 'R') => None,
            _ => Some(elsewhere(app)),
        };
    }
    if modifiers.contains(KeyModifiers::CONTROL) {
        return match code {
            KeyCode::Char('r') => None,
            _ => Some(elsewhere(app)),
        };
    }
    let last = app.waiting.rows.len().saturating_sub(1);
    let index = app.waiting.index();
    match code {
        KeyCode::Down | KeyCode::Char('j') => app.waiting.select(index + 1),
        KeyCode::Up | KeyCode::Char('k') => app.waiting.select(index.saturating_sub(1)),
        KeyCode::Home => app.waiting.select(0),
        KeyCode::End => app.waiting.select(last),
        KeyCode::Tab => app.apply_screen(WatchScreen::Topology),
        KeyCode::Char('/') => {
            app.apply_screen(WatchScreen::Topology);
            app.arm_explicit_search();
        }
        // The mailbox reads the tree's scope, so it opens over the tree.
        KeyCode::Char('M') => {
            app.apply_screen(WatchScreen::Topology);
            return Some(Action::OpenCollaborationMailbox);
        }
        KeyCode::Enter => return Some(go(app)),
        KeyCode::Esc | KeyCode::Char('q') => return Some(Action::Quit),
        KeyCode::Char('?') => return Some(Action::Quick(QuickAction::ShowHelp)),
        KeyCode::F(1) | KeyCode::Char('r') => return None,
        KeyCode::Char('1'..='9') => {
            app.set_hint("Enter goes to the agent; answer it there", HintLevel::Warn);
        }
        _ => return Some(elsewhere(app)),
    }
    Some(Action::None)
}

fn elsewhere(app: &mut App) -> Action {
    app.set_hint("Tab opens all panes; that key is there", HintLevel::Warn);
    Action::None
}

fn go(app: &App) -> Action {
    match app.waiting.selected_row() {
        None => Action::NotApplicable("nobody to go to; Tab opens all panes"),
        Some(row) => match (&row.tmux, &row.pane) {
            (Some(target), _) => Action::GoTo(target.clone()),
            (None, Some(pane)) => Action::AttachTopologyPane(pane.clone()),
            (None, None) => Action::NotApplicable("that agent's pane is gone; Tab opens all panes"),
        },
    }
}

// ---- drawing

pub(super) fn render_waiting_header(
    f: &mut Frame,
    area: Rect,
    app: &App,
    alert: Option<Line<'static>>,
) {
    let theme = watch_theme(app.watch_cfg.theme.unwrap_or_default());
    let width = usize::from(area.width);
    let count = if app.refresh_pending {
        "refreshing…".to_string()
    } else if app.waiting.loaded {
        format!("{} waiting for you", app.waiting.total())
    } else {
        String::new()
    };
    let bold = Style::default().add_modifier(Modifier::BOLD);
    let mut lines = vec![ends(
        Span::styled(" tend watch", bold),
        Span::styled(count, bold),
        width,
    )];
    lines.extend(alert);
    lines.push(rule(width, theme));
    f.render_widget(Paragraph::new(lines), area);
}

pub(super) fn render_waiting(f: &mut Frame, area: Rect, app: &mut App) {
    let theme = watch_theme(app.watch_cfg.theme.unwrap_or_default());
    let width = usize::from(area.width);
    if app.waiting.loaded && onboarding_empty(app) {
        render_empty_table(f, area, app, theme);
        return;
    }
    // The rule above the footer.
    let (body, foot) = split(area, area.height.saturating_sub(1));
    f.render_widget(Paragraph::new(rule(width, theme)), foot);
    if app.waiting.rows.is_empty() {
        f.render_widget(Paragraph::new(quiet_lines(app, width, theme)), body);
        return;
    }

    let rows = app.waiting.rows.len();
    let room = usize::from(body.height);
    let shown = rows.min((room * 2 / 5).max(1));
    let index = app.waiting.index();
    let first = (index + 1).saturating_sub(shown);
    let mut lines = list_lines(app, first, shown, width, theme);
    lines.push(status_line(app, rows - first - shown, width, theme));
    let used = u16::try_from(lines.len()).unwrap_or(u16::MAX);
    let (list, rest) = split(body, used);
    f.render_widget(Paragraph::new(lines), list);
    // A rule, a title and at least one line of the agent's screen.
    if rest.height >= 3 {
        render_picture(f, rest, app, theme);
    }
}

/// The first `height` rows of `area`, and what is left below them.
fn split(area: Rect, height: u16) -> (Rect, Rect) {
    let height = height.min(area.height);
    (
        Rect { height, ..area },
        Rect {
            y: area.y + height,
            height: area.height - height,
            ..area
        },
    )
}

fn list_lines(
    app: &App,
    first: usize,
    shown: usize,
    width: usize,
    theme: WatchThemeSpec,
) -> Vec<Line<'static>> {
    let now = OffsetDateTime::now_utc();
    let view = &app.waiting;
    let rows = &view.rows;
    let widest = |text: fn(&WaitingRow) -> usize| rows.iter().map(text).max().unwrap_or(0);
    let name_width = widest(|row| row.name.width()).clamp(6, (width / 4).clamp(6, 28));
    let kind_width = widest(|row| agent_kind_short(row.id.0).width());
    let selected = view.index();
    rows.iter()
        .enumerate()
        .skip(first)
        .take(shown)
        .map(|(index, row)| {
            let mut head = format!(
                "{} {}  ",
                if index == selected { '>' } else { ' ' },
                pad(&row.name, name_width)
            );
            if width >= WIDE {
                head.push_str(&pad(agent_kind_short(row.id.0), kind_width));
                head.push_str("  ");
            }
            head.push_str(&pad(&humanize_since(row.since, now), 4));
            head.push_str("  ");
            let question = truncate_cell(&row.question, width.saturating_sub(head.width()));
            let style = if index == selected {
                theme.selected_style()
            } else {
                Style::default()
            };
            Line::from(Span::styled(
                pad(&format!("{head}{question}"), width),
                style,
            ))
        })
        .collect()
}

/// The one line under the list: what the list leaves out.
fn status_line(app: &App, below: usize, width: usize, theme: WatchThemeSpec) -> Line<'static> {
    let view = &app.waiting;
    let mut parts = Vec::new();
    if below > 0 {
        parts.push(format!("{below} more below"));
    }
    if view.paneless > 0 {
        parts.push(paneless_text(app));
    }
    parts.push(format!("{} working", view.working.len()));
    parts.push(format!("{} idle", view.idle.len()));
    parts.extend(app.coverage_gap());
    let text = format!("  {}", parts.join(" · "));
    Line::from(Span::styled(truncate_cell(&text, width), theme.dim_style()))
}

/// Waiting agents with no pane, and the key that lists them.
fn paneless_text(app: &App) -> String {
    let count = app.waiting.paneless;
    let verb = if count == 1 { "waits" } else { "wait" };
    let keys = if app.watch_cfg.hide_paneless {
        "Tab, then P"
    } else {
        "Tab"
    };
    format!("{count} {verb} without a pane ({keys})")
}

/// The body when the list is empty.
fn quiet_lines(app: &App, width: usize, theme: WatchThemeSpec) -> Vec<Line<'static>> {
    let view = &app.waiting;
    if !view.loaded {
        return vec![Line::from(Span::styled(
            "  Reading agents…",
            theme.dim_style(),
        ))];
    }
    let title = if view.paneless > 0 {
        format!("  {}", paneless_text(app))
    } else if app.last_error.is_some() {
        // The rows are the last ones read, so nobody is only what was true.
        "  Not known who is waiting right now".to_string()
    } else {
        "  Nobody is waiting for you".to_string()
    };
    let mut lines = vec![
        Line::default(),
        Line::from(Span::styled(
            truncate_cell(&title, width),
            Style::default().add_modifier(Modifier::BOLD),
        )),
        Line::default(),
    ];
    for (label, names) in [("working", &view.working), ("idle", &view.idle)] {
        lines.push(Line::from(names_line(label, names, width)));
    }
    if let Some(gap) = app.coverage_gap() {
        lines.push(Line::from(truncate_cell(&format!("  {gap}"), width)));
    }
    lines.push(Line::default());
    lines.push(Line::from(Span::styled(
        truncate_cell("  Tab shows every session, window and pane", width),
        theme.dim_style(),
    )));
    lines
}

/// `  2 working  api, docs`, ending in `+N` for the names that do not fit.
fn names_line(label: &str, names: &[String], width: usize) -> String {
    let mut line = format!("  {:<11}", format!("{} {label}", names.len()));
    for (index, name) in names.iter().enumerate() {
        let left = names.len() - index;
        let comma = if index == 0 { "" } else { ", " };
        // Room for the count that would follow, unless this is the last name.
        let tail = if left == 1 {
            0
        } else {
            format!(", +{left}").len()
        };
        if line.width() + comma.len() + name.width() + tail > width {
            line.extend([comma, "+", &left.to_string()]);
            break;
        }
        line.push_str(comma);
        line.push_str(name);
    }
    truncate_cell(&line, width)
}

/// The selected agent's own screen: its last lines, where the question is.
fn render_picture(f: &mut Frame, area: Rect, app: &mut App, theme: WatchThemeSpec) {
    let Some(row) = app.waiting.selected_row().cloned() else {
        return;
    };
    let width = usize::from(area.width);
    // Three rows are too few to spend one on air.
    let air = u16::from(area.height > 6);
    let (head, body) = split(area, 2 + air);
    let mut title = format!("  {} · {}", row.name, agent_kind_short(row.id.0));
    if !row.session.is_empty() && row.session != row.name {
        title = format!("{title} · {}", row.session);
    }
    f.render_widget(
        Paragraph::new(vec![
            rule(width, theme),
            ends(
                Span::styled(title, Style::default().add_modifier(Modifier::BOLD)),
                Span::styled("(live, read-only)", theme.dim_style()),
                width,
            ),
        ]),
        head,
    );
    let inner = Rect {
        x: body.x + 2.min(body.width),
        width: body.width.saturating_sub(4),
        ..body
    };
    let lines = picture_lines(app, &row, usize::from(inner.width));
    let skip = lines.len().saturating_sub(usize::from(inner.height));
    let lines: Vec<Line> = lines.into_iter().skip(skip).collect();
    f.render_widget(Paragraph::new(lines), inner);
    // After the text: a reset inside the capture would undo the dimming.
    f.buffer_mut()
        .set_style(inner, Style::default().add_modifier(Modifier::DIM));
    app.waiting.preview_visible =
        !app.help_open && !app.event_inbox_open && !app.collaboration_mailbox.open;
}

fn picture_lines(app: &App, row: &WaitingRow, width: usize) -> Vec<Line<'static>> {
    let Some(key) = &row.pane else {
        return vec![Line::from("(this agent's pane is gone)")];
    };
    if let Some((_, why)) = app.waiting.blocked.as_ref().filter(|(id, _)| *id == row.id) {
        return wrap_cells(&Line::from(why.clone()), width);
    }
    let endpoint = &key.window.session.endpoint;
    if !crate::backend_for_kind(endpoint.host).caps().capture_pane {
        return vec![Line::from(format!(
            "({} cannot show a live screen here)",
            endpoint.host
        ))];
    }
    let text = build_pane_capture_body_on(app, &key.pane_id, row.picture_socket());
    let mut lines: Vec<Line<'static>> = text
        .lines
        .iter()
        .flat_map(|line| wrap_cells(line, width))
        .collect();
    while lines.last().is_some_and(|line| line.width() == 0) {
        lines.pop();
    }
    lines
}

/// Cut one captured line into rows of `width` cells, so the end of a question
/// from a wider pane stays readable. A drawn rule is shortened instead.
fn wrap_cells(line: &Line<'_>, width: usize) -> Vec<Line<'static>> {
    let mut cells: Vec<(char, Style)> = line
        .spans
        .iter()
        .flat_map(|span| span.content.chars().map(|ch| (ch, span.style)))
        .collect();
    while cells.last().is_some_and(|(ch, _)| ch.is_whitespace()) {
        cells.pop();
    }
    let is_rule = cells.iter().filter(|(ch, _)| *ch == '─').count() * 2 > cells.len();
    let mut rows = vec![Line::default()];
    let mut used = 0;
    for (ch, style) in cells {
        let cell = ch.width().unwrap_or(0);
        if used + cell > width {
            if is_rule || used == 0 {
                break;
            }
            rows.push(Line::default());
            used = 0;
        }
        used += cell;
        let spans = &mut rows.last_mut().expect("one row to start with").spans;
        match spans.last_mut() {
            Some(span) if span.style == style => span.content.to_mut().push(ch),
            _ => spans.push(Span::styled(ch.to_string(), style)),
        }
    }
    rows
}

pub(super) fn render_waiting_footer(f: &mut Frame, area: Rect, app: &App, theme: WatchThemeSpec) {
    let wide = usize::from(area.width) >= WIDE;
    let keys: &[(&str, &str, &str)] = &[
        ("Enter", "go there and answer", "go"),
        ("j k", "next", ""),
        ("Tab", "all panes", "all"),
        ("?", "help", "help"),
        ("q", "quit", "quit"),
    ];
    let mut spans = Vec::new();
    for (key, long, short) in keys {
        let label = if wide { long } else { short };
        // Without rows there is nothing to go to or move through.
        if label.is_empty() || (app.waiting.rows.is_empty() && matches!(*key, "Enter" | "j k")) {
            continue;
        }
        let badge = if *key == "Enter" {
            theme.action_badge()
        } else {
            theme.key_badge()
        };
        spans.push(Span::styled(format!(" {key} "), badge));
        spans.push(Span::raw(format!(
            " {label}{}",
            if wide { "    " } else { " " }
        )));
    }
    f.render_widget(Paragraph::new(Line::from(spans)), area);
}

fn rule(width: usize, theme: WatchThemeSpec) -> Line<'static> {
    Line::from(Span::styled("─".repeat(width), theme.border_style()))
}

/// `left` and `right` at the two ends of a row; `left` is cut to make room.
fn ends(left: Span<'static>, right: Span<'static>, width: usize) -> Line<'static> {
    let room = width.saturating_sub(right.width() + 2);
    let text = pad(&truncate_cell(&left.content, room), room);
    Line::from(vec![Span::styled(text, left.style), Span::raw(" "), right])
}

/// `text` cut or filled to exactly `width` cells.
fn pad(text: &str, width: usize) -> String {
    let mut out = truncate_cell(text, width);
    let fill = width.saturating_sub(out.width());
    out.extend(std::iter::repeat_n(' ', fill));
    out
}
