//! Prompts waiting in an agent's own queue, on its pane card.
//!
//! Claude Code records the queue in its transcript; Codex only draws it on
//! its screen. Tend's requests to the agent are not among them; the links
//! and the inbox count show those.

use std::collections::HashMap;
use std::fmt::Write as _;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use ratatui::style::{Color, Modifier, Style};
use ratatui::text::Span;
use tend::accounts::{expand_home, AccountsConfig};
use tend::adapters::claude_queue::{find_transcript, QueueFollower, QueuedPrompt};
use tend::config::IconSet;
use tend::state::Agent;
use tend::{AgentKind, AgentState};
use time::OffsetDateTime;

use super::{codex_queue, collapse, PeekCell, PEEK_IPC_TIMEOUT};

/// How often to look for a session's transcript again: it may not have been
/// written yet, and moving the session to another account starts a new copy.
/// Looking visits every project directory, so not on every refresh.
const LOOK_AGAIN: Duration = Duration::from_secs(10);

/// Keeps each session's transcript followed while the overlay is open.
pub(super) struct Queues {
    roots: Vec<PathBuf>,
    /// By session id.
    followed: HashMap<String, Followed>,
}

struct Followed {
    looked: Instant,
    transcript: Option<QueueFollower>,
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

    /// `hidden`: the panes a zoomed one covers, which are not drawn.
    pub(super) fn attach(&mut self, cells: &mut [PeekCell], hidden: impl Fn(&PeekCell) -> bool) {
        // One deadline for all panes: keys are not read meanwhile.
        let started = Instant::now();
        for cell in cells {
            cell.queued = match &cell.agent {
                Some(agent) if can_queue(agent) => match agent.kind {
                    AgentKind::ClaudeCode => self.of(&agent.session_id),
                    // Not the card's backdrop: that one is not retaken on
                    // every refresh.
                    AgentKind::Codex if !hidden(cell) && started.elapsed() < PEEK_IPC_TIMEOUT => {
                        tend::tmux::layout::capture_pane_plain(&cell.geo.pane_id)
                            .map(|screen| codex_queue::waiting(&screen))
                            .unwrap_or_default()
                    }
                    _ => Vec::new(),
                },
                _ => Vec::new(),
            };
        }
    }

    fn of(&mut self, session_id: &str) -> Vec<QueuedPrompt> {
        let look = || find_transcript(session_id, &self.roots);
        let followed = self
            .followed
            .entry(session_id.to_owned())
            .or_insert_with(|| Followed {
                looked: Instant::now(),
                transcript: look().map(QueueFollower::new),
            });
        if followed.looked.elapsed() >= LOOK_AGAIN {
            followed.looked = Instant::now();
            let path = look();
            if path.as_deref() != followed.transcript.as_ref().map(QueueFollower::path) {
                followed.transcript = path.map(QueueFollower::new);
            }
        }
        followed
            .transcript
            .as_mut()
            .map(QueueFollower::refresh)
            .unwrap_or_default()
    }
}

/// An agent at its prompt takes what is typed at once, so anything its
/// transcript still lists was left by a session that was killed.
fn can_queue(agent: &Agent) -> bool {
    !matches!(agent.state, AgentState::Idle | AgentState::Stopped)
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
