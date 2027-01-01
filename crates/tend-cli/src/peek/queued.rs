//! Prompts waiting in an agent's own queue, on its pane card.
//!
//! Claude Code only: its transcript records the queue. Tend's requests to
//! the agent are not among them; the links show those.

use std::collections::HashMap;
use std::fmt::Write as _;
use std::path::PathBuf;

use ratatui::style::{Color, Modifier, Style};
use ratatui::text::Span;
use tend::accounts::{expand_home, AccountsConfig};
use tend::adapters::claude_queue::{find_transcript, QueueFollower, QueuedPrompt};
use tend::config::IconSet;
use tend::state::Agent;
use tend::{AgentKind, AgentState};
use time::OffsetDateTime;

use super::{collapse, PeekCell};

/// Keeps each session's transcript followed while the overlay is open.
pub(super) struct Queues {
    roots: Vec<PathBuf>,
    /// By session id.
    followed: HashMap<String, QueueFollower>,
}

impl Queues {
    pub(super) fn new(accounts: &AccountsConfig) -> Self {
        let own = accounts
            .claude
            .iter()
            .filter_map(|account| account.env.get("CLAUDE_CONFIG_DIR"))
            .map(|dir| PathBuf::from(expand_home(dir)))
            .collect();
        Self {
            roots: tend::agent_conversation::known_claude_roots(own),
            followed: HashMap::new(),
        }
    }

    pub(super) fn attach(&mut self, cells: &mut [PeekCell]) {
        for cell in cells {
            cell.queued = match &cell.agent {
                Some(agent) if can_queue(agent) => self.of(&agent.session_id),
                _ => Vec::new(),
            };
        }
    }

    fn of(&mut self, session_id: &str) -> Vec<QueuedPrompt> {
        if !self.followed.contains_key(session_id) {
            let Some(path) = find_transcript(session_id, &self.roots) else {
                return Vec::new();
            };
            self.followed
                .insert(session_id.to_owned(), QueueFollower::new(path));
        }
        self.followed
            .get_mut(session_id)
            .map(QueueFollower::refresh)
            .unwrap_or_default()
    }
}

/// An agent at its prompt takes what is typed at once, so anything its
/// transcript still lists was left by a session that was killed.
fn can_queue(agent: &Agent) -> bool {
    agent.kind == AgentKind::ClaudeCode
        && !matches!(agent.state, AgentState::Idle | AgentState::Stopped)
}

pub(super) fn glyph() -> &'static str {
    match crate::icon_set() {
        IconSet::Unicode => "⧗",
        IconSet::Ascii => "~",
    }
}

pub(super) fn style() -> Style {
    Style::default().fg(Color::Magenta)
}

/// ` ⧗3`, for the card's header.
pub(super) fn badge(cell: &PeekCell) -> Option<Span<'static>> {
    (!cell.queued.is_empty()).then(|| {
        Span::styled(
            format!(" {}{}", glyph(), cell.queued.len()),
            style().add_modifier(Modifier::BOLD),
        )
    })
}

/// The card's second queue row: how many more wait, and the next of them.
pub(super) fn rest(cell: &PeekCell) -> Option<String> {
    let second = cell.queued.get(1)?;
    Some(format!("+{} · {}", cell.queued.len() - 1, second.text))
}

/// Every waiting prompt in full, for the reader.
pub(super) fn detail(cell: &PeekCell) -> Option<String> {
    if cell.queued.is_empty() {
        return None;
    }
    let now = OffsetDateTime::now_utc();
    let mut text = String::new();
    for (index, prompt) in cell.queued.iter().enumerate() {
        let age = prompt
            .at
            .map(|at| format!(" ({})", crate::relative_time(now, at)))
            .unwrap_or_default();
        let _ = writeln!(text, "{}.{age} {}", index + 1, prompt.text);
    }
    Some(text.trim_end().to_owned())
}

/// The `--plain` report's lines for this pane, each on a new line.
pub(super) fn plain(cell: &PeekCell) -> String {
    let mut text = String::new();
    if !cell.queued.is_empty() {
        let _ = write!(text, "\n  Queued prompts · {}", cell.queued.len());
    }
    for (index, prompt) in cell.queued.iter().enumerate() {
        let _ = write!(text, "\n    {}. {}", index + 1, collapse(&prompt.text));
    }
    text
}
