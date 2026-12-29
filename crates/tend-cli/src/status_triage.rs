//! `tend status` by default: what needs you, what is working, and one line
//! for the rest. `--all` keeps the full session / window / pane tree.
//!
//! "Your turn" is the decisions tendd holds for the person (FYIs left out,
//! as on Home) and the agents blocked on input, a choice, or an error.
//! Idle agents fold into one line, split by the same one-day cut Home's
//! "Earlier" row uses ([`tend::home_board::RECENT_FINISH`]).

use std::fmt::Write as _;

use tend::decision_queue::HumanRequestEntry;

use crate::review_cmd::TurnFilter;
use crate::status_handlers::{
    agent_state_label, pane_display, relative_time, status_state_cell, status_text,
    status_tree_table, truncate_cell,
};
use crate::{Agent, AgentKind, AgentState, Cell, CliTheme, OffsetDateTime, TableTone};

/// The agents of one snapshot, sorted into what the default view shows.
#[derive(Debug, Default)]
pub(crate) struct Triage<'a> {
    /// Waiting on input or a choice, or stopped on an error: longest first.
    pub(crate) your_turn: Vec<&'a Agent>,
    /// Working or starting: latest activity first.
    pub(crate) working: Vec<&'a Agent>,
    /// Working by its row, but tend no longer vouches for it
    /// (`working_unverified_since`): silent for hours on a hookless pane.
    /// Never counted as Working.
    pub(crate) unknown: Vec<&'a Agent>,
    /// Idle within the last day, but with background work of its own that
    /// wakes it when done: latest activity first. Never counted as idle.
    pub(crate) background: Vec<&'a Agent>,
    /// Idle or stopped within the last day.
    pub(crate) idle_today: usize,
    /// Idle or stopped for longer: Home's "Earlier".
    pub(crate) earlier: usize,
}

/// Whether an idle agent belongs to "Earlier" (idle for over a day).
/// Never one that waits on the person: an idle agent whose last turn
/// asked something is your turn however old it is.
pub(crate) fn is_earlier(agent: &Agent, now: OffsetDateTime) -> bool {
    matches!(agent.state, AgentState::Idle | AgentState::Stopped)
        && !crate::attend::agent_needs_attention(agent)
        && now - agent.last_activity_at > tend::home_board::RECENT_FINISH
}

pub(crate) fn triage(agents: &[Agent], now: OffsetDateTime) -> Triage<'_> {
    let mut out = Triage::default();
    for agent in agents {
        // The same rule `tend go` jumps by: a blocking state, or an idle
        // agent whose last turn asked the person something.
        if crate::attend::agent_needs_attention(agent) {
            out.your_turn.push(agent);
            continue;
        }
        match agent.state {
            AgentState::WaitingInput | AgentState::WaitingChoice | AgentState::Error => {
                out.your_turn.push(agent);
            }
            AgentState::Working if agent.working_unverified().is_some() => {
                out.unknown.push(agent);
            }
            AgentState::Working | AgentState::Starting => out.working.push(agent),
            AgentState::Idle | AgentState::Stopped => {
                if is_earlier(agent, now) {
                    out.earlier += 1;
                } else if agent.background().is_some() {
                    out.background.push(agent);
                } else {
                    out.idle_today += 1;
                }
            }
        }
    }
    out.your_turn.sort_by(|a, b| {
        waiting_since(a)
            .cmp(&waiting_since(b))
            .then_with(|| a.session_id.cmp(&b.session_id))
    });
    for rows in [&mut out.working, &mut out.background] {
        rows.sort_by(|a, b| {
            b.last_activity_at
                .cmp(&a.last_activity_at)
                .then_with(|| a.session_id.cmp(&b.session_id))
        });
    }
    out
}

/// When the agent started waiting on the person.
fn waiting_since(agent: &Agent) -> OffsetDateTime {
    agent
        .awaiting_reply()
        .map_or(agent.state_entered_at, |asked| asked.since)
}

/// The most waits the default screen lists one by one under their groups.
const FEW_WAITS: usize = 5;

/// Decisions from tendd's queue the status view lists, and what it only
/// counts.
#[derive(Debug, Default)]
pub(crate) struct Decisions {
    pub(crate) asks: Vec<HumanRequestEntry>,
    /// More asks than were read.
    pub(crate) more: bool,
    pub(crate) reviews: u64,
    pub(crate) approval_sessions: std::collections::HashSet<String>,
    pub(crate) fyi: usize,
    pub(crate) unavailable: Vec<String>,
    pub(crate) board: Option<serde_json::Value>,
    pub(crate) unobserved: usize,
    pub(crate) expand_turn: bool,
}

impl From<crate::attend::PendingDecisions> for Decisions {
    fn from(pending: crate::attend::PendingDecisions) -> Self {
        Self {
            // A request whose subject is gone can no longer be answered;
            // `tend review queue` folds it the same way.
            asks: pending
                .human
                .into_iter()
                .filter(|entry| entry.unanswerable.is_none())
                .collect(),
            more: pending.more_human,
            reviews: pending.reviews,
            approval_sessions: pending.approval_sessions,
            fyi: pending.fyi,
            unavailable: pending.unavailable,
            ..Self::default()
        }
    }
}

/// What a row says: an agent's question while it waits, else its task's
/// title when the prompt is tend's own delivery marker, else the prompt.
/// `raw` (`--verbose`) shows the prompt as delivered.
pub(crate) fn row_text(agent: &Agent, raw: bool) -> String {
    let prompt = agent.last_prompt.as_deref().unwrap_or("-");
    if raw {
        return prompt.lines().next().unwrap_or("").to_string();
    }
    let waiting = matches!(
        agent.state,
        AgentState::WaitingInput | AgentState::WaitingChoice | AgentState::Error
    );
    if let Some(asked) = agent.awaiting_reply() {
        return format!("? {}", asked.question.trim());
    }
    if waiting {
        if let Some(note) = agent
            .last_notification
            .as_deref()
            .map(str::trim)
            .filter(|note| !note.is_empty())
        {
            let marked = note.starts_with(tend::worker_startup::LAUNCH_NOTICE);
            // The row already names the agent and marks a question.
            let note = note
                .strip_prefix(tend::screen::SCREEN_QUESTION)
                .unwrap_or(note);
            return format!("{}{note}", if marked { "⚠ " } else { "? " });
        }
    }
    let trimmed = prompt.trim_start();
    let marker = trimmed.starts_with("[tend:") || trimmed.starts_with("<pasted_content");
    if marker {
        if let Some(title) = agent
            .ai_title
            .as_deref()
            .map(str::trim)
            .filter(|title| !title.is_empty())
        {
            return title.to_string();
        }
    }
    status_text(agent)
}

fn location(
    agent: &Agent,
    agents: &[Agent],
    panes: &[tend::tmux::PaneInfo],
    width: usize,
) -> String {
    let kind = if agent.kind == AgentKind::Task {
        "task"
    } else {
        crate::watch::agent_kind_short(agent.kind)
    };
    let name = window_label(agent, agents, panes, kind, width)
        .unwrap_or_else(|| pane_display(agent, panes));
    format!("{name} · {kind}")
}

/// The window name the person gave the agent, as `tend watch` shows it, when
/// neither another window nor another agent reads the same beside `kind`
/// in `width` cells.
fn window_label(
    agent: &Agent,
    agents: &[Agent],
    panes: &[tend::tmux::PaneInfo],
    kind: &str,
    width: usize,
) -> Option<String> {
    let pane = crate::status_handlers::located_pane(agent, panes)?;
    if !is_given_name(&pane.window_name, &pane.current_command) {
        return None;
    }
    let clean = |name: &str| {
        let name = crate::collaboration_output::sanitize_terminal(name)
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        task_words(&name).unwrap_or(name)
    };
    let seen = |name: &str| truncate_cell(&format!("{} · {kind}", clean(name)), width);
    let own = seen(&pane.window_name);
    let shared = panes.iter().any(|other| {
        seen(&other.window_name) == own
            && (other.socket != pane.socket
                || other.window_id != pane.window_id
                || (other.pane_id != pane.pane_id
                    && agents
                        .iter()
                        .any(|agent| agent.pane.as_deref() == Some(&other.pane_id))))
    });
    (!shared).then(|| clean(&pane.window_name))
}

/// The words of a window `tend new` named after its task:
/// `TASK-FIX-THE-LOGIN-335B4DC1` reads `fix-the-login`.
pub(crate) fn task_words(window: &str) -> Option<String> {
    let (words, id) = window.strip_prefix("TASK-")?.rsplit_once('-')?;
    let id = id.len() == 8 && id.bytes().all(|b| b.is_ascii_hexdigit());
    (id && !words.is_empty()).then(|| words.to_lowercase())
}

/// tmux names a window after the program in it until someone renames it, and
/// Claude Code's program is its version number (`2.1.0`): neither says which agent it is.
pub(crate) fn is_given_name(window: &str, command: &str) -> bool {
    let name = window.trim();
    !name.is_empty()
        && name != command
        && !matches!(
            name,
            "zsh" | "bash" | "fish" | "sh" | "node" | "claude" | "codex" | "tmux"
        )
        && (!name.contains('.') || name.chars().any(|c| !c.is_ascii_digit() && c != '.'))
}

fn plural(count: usize) -> &'static str {
    if count == 1 {
        ""
    } else {
        "s"
    }
}

/// The default `tend status` screen.
#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
pub(crate) fn render_triage(
    agents: &[Agent],
    panes: &[tend::tmux::PaneInfo],
    decisions: &Decisions,
    now: OffsetDateTime,
    theme: CliTheme,
    terminal_width: usize,
    raw: bool,
) -> String {
    let mut triage = triage(agents, now);
    // Unknown rows the person dismissed stay folded until they change.
    let hidden_unknown = decisions.board.as_ref().map_or(0, |board| {
        let before = triage.unknown.len();
        triage.unknown.retain(|agent| {
            board["dismissed_agents"][agent.session_id.as_str()]
                != tend::home_board::dismiss::agent_revision(agent).as_str()
        });
        before - triage.unknown.len()
    });
    let (mut table, layout, name_width, prompt_width) = status_tree_table(theme, terminal_width);
    let agent_row = |agent: &Agent| -> Vec<Cell> {
        let state = if agent.awaiting_reply().is_some() {
            "asked"
        } else {
            agent_state_label(agent, layout)
        }
        .to_string();
        let since = if matches!(agent.state, AgentState::Working | AgentState::Starting) {
            agent.last_activity_at
        } else {
            waiting_since(agent)
        };
        vec![
            Cell::new(truncate_cell(
                &location(agent, agents, panes, name_width),
                name_width,
            )),
            status_state_cell(&state, agent.state, theme),
            theme.right_cell(truncate_cell(&relative_time(now, since), 7), TableTone::Dim),
            Cell::new(truncate_cell(&row_text(agent, raw), prompt_width)),
        ]
    };
    let header = |label: String| -> Vec<Cell> {
        vec![
            theme.cell(truncate_cell(&label, name_width), TableTone::Header),
            Cell::new(""),
            Cell::new(""),
            Cell::new(""),
        ]
    };

    let cards = decisions
        .board
        .as_ref()
        .and_then(|board| board["cards"].as_object());
    let active = |field: &str, id: &str| {
        cards.is_none_or(|cards| {
            cards.values().any(|card| {
                card["local"] == true
                    && card["lane"] == "needs_you"
                    && card["older"] != true
                    && card[field] == id
            })
        })
    };
    let counts = decisions.board.as_ref().map(|board| &board["counts"]);
    let reviews = cards.map_or_else(
        || usize::try_from(decisions.reviews).unwrap_or(usize::MAX),
        |cards| {
            cards
                .values()
                .filter(|card| {
                    card["local"] == true && card["review"] == true && card["lane"] == "needs_you"
                })
                .count()
        },
    );
    let fallback_turn = triage.your_turn.len() + decisions.asks.len() + reviews;
    let local_turn = cards.map_or(fallback_turn, |cards| {
        cards
            .values()
            .filter(|card| card["local"] == true && card["counted"] == true)
            .count()
    });
    let local_partial = decisions
        .board
        .as_ref()
        .and_then(|board| board["local_partial"].as_bool())
        .unwrap_or(decisions.more || !decisions.unavailable.is_empty());
    let suffix = if local_partial { "+" } else { "" };
    let asks: Vec<_> = decisions
        .asks
        .iter()
        .filter(|entry| active("request_id", &entry.request_id))
        .collect();
    let waiting: Vec<_> = triage
        .your_turn
        .iter()
        .copied()
        .filter(|agent| active("session_id", &agent.session_id))
        .collect();
    let here = asks.len() + waiting.len() + reviews;
    let mut rows = 0;
    let groups = decisions
        .board
        .as_ref()
        .filter(|board| board["batch_triage"] == true)
        .map(|board| {
            crate::turn_batch::groups(board, decisions.expand_turn, |card| card["local"] == true)
        });
    // A few waits fit under their groups: which window asks what is the point.
    let few = (1..=FEW_WAITS).contains(&(asks.len() + waiting.len()));
    // When the rows below are all there is, one group's header repeats them.
    let groups = groups.map(|groups| {
        if !few || here != local_turn || decisions.expand_turn {
            return groups;
        }
        let groups = groups.replace(crate::turn_batch::EXPAND_HINT, "");
        if groups.lines().count() == 1 && !groups.contains(" urgent") {
            String::new()
        } else {
            groups
        }
    });
    if here > 0 && (groups.is_none() || raw || few) {
        for filter in [TurnFilter::Questions, TurnFilter::Approvals] {
            let asks = asks
                .iter()
                .copied()
                .filter(|entry| TurnFilter::human(entry) == filter);
            let waiting = waiting.iter().copied().filter(|agent| {
                TurnFilter::waiting(decisions.approval_sessions.contains(&agent.session_id))
                    == filter
            });
            let mut rows = asks
                .map(|entry| {
                    vec![
                        Cell::new(truncate_cell(
                            &format!("{} · ask", crate::review_cmd::asker(entry)),
                            name_width,
                        )),
                        theme.cell("decide", TableTone::Header),
                        theme.right_cell(
                            truncate_cell(&relative_time(now, entry.created_at), 7),
                            TableTone::Dim,
                        ),
                        Cell::new(truncate_cell(
                            crate::review_cmd::first_line(&entry.body),
                            prompt_width,
                        )),
                    ]
                })
                .chain(waiting.map(&agent_row))
                .peekable();
            if rows.peek().is_some() {
                table.add_row(header(filter.label().into()));
                for row in rows {
                    table.add_row(row);
                }
            }
        }
        if reviews > 0 {
            table.add_row(vec![
                Cell::new(truncate_cell(TurnFilter::Results.label(), name_width)),
                theme.cell("review", TableTone::Header),
                Cell::new(""),
                Cell::new(truncate_cell(
                    &format!(
                        "{reviews} result{} to review: tend your-turn --filter results",
                        plural(reviews)
                    ),
                    prompt_width,
                )),
            ]);
        }
        rows += 1;
    }
    if !triage.working.is_empty() {
        table.add_row(header(format!("Working ({})", triage.working.len())));
        for agent in &triage.working {
            table.add_row(agent_row(agent));
        }
        rows += 1;
    }
    if !triage.background.is_empty() {
        table.add_row(header(format!("Background ({})", triage.background.len())));
        for agent in &triage.background {
            let mut row = agent_row(agent);
            let work = agent.background().unwrap_or_default().label();
            row[3] = Cell::new(truncate_cell(
                &format!("{work} · {}", row_text(agent, raw)),
                prompt_width,
            ));
            table.add_row(row);
        }
        rows += 1;
    }
    if !triage.unknown.is_empty() {
        // The hint rides in the wide column: the name column would clip it.
        let mut row = header(format!("Unknown ({})", triage.unknown.len()));
        row[3] = theme.cell(
            truncate_cell("Working unverified — tend doctor --observe", prompt_width),
            TableTone::Dim,
        );
        table.add_row(row);
        for agent in &triage.unknown {
            let mut row = agent_row(agent);
            row[1] = theme.cell("unknown", TableTone::Dim);
            table.add_row(row);
        }
        rows += 1;
    }

    let mut out = format!(
        "{} ({local_turn}{suffix})\n",
        crate::review_cmd::turn_title()
    );
    if let Some(groups) = groups {
        out.push_str(&groups);
    }
    if rows > 0 {
        let _ = writeln!(out, "{table}");
    } else if local_partial {
        out.push_str("Some local decisions could not be read.\n");
    } else if local_turn == 0 {
        out.push_str("Nothing needs you here and no local agents are working.\n");
    }
    if let Some(counts) = counts {
        for (key, label) in [
            ("older", "Older"),
            ("overdue", "Overdue"),
            ("deferred", "Later"),
            ("waiting_on_you", "Waiting on you"),
            ("needs_account", "Needs account"),
        ] {
            if let Some(count) = counts[key].as_u64().filter(|&count| count > 0) {
                let _ = writeln!(out, "{label} ({count})");
            }
        }
    }
    push_dismiss_seen(&mut out, decisions, triage.unknown.len(), hidden_unknown);
    let idle_sessions = if triage.earlier > 0 && !panes.is_empty() {
        let topology = crate::status_handlers::status_json(
            agents,
            crate::status_handlers::topology_inputs(panes.to_vec()),
            now,
        );
        topology
            .sessions
            .iter()
            .filter(|session| {
                let mut agents = session
                    .windows
                    .iter()
                    .flat_map(|window| &window.panes)
                    .filter_map(|pane| pane.agent.as_ref())
                    .peekable();
                agents.peek().is_some() && agents.all(|agent| is_earlier(agent, now))
            })
            .count()
    } else {
        0
    };
    let mut answer = String::new();
    // `tend go` has nowhere to take you for an agent without a pane.
    if waiting.iter().any(|agent| agent.pane.is_some()) {
        answer.push_str("Answer: `tend go` takes you to the agent\n");
    }
    if !asks.is_empty() {
        answer.push_str("Answer an ask: `tend watch`, then M (mailbox) and e\n");
    }
    push_footer(&mut out, &triage, idle_sessions, decisions, &answer);
    if decisions.unobserved > 0 {
        let n = decisions.unobserved;
        let _ = writeln!(
            out,
            "{n} pane{} unobserved — tend doctor --observe",
            plural(n)
        );
    }
    if let Some(board) = decisions
        .board
        .as_ref()
        .filter(|board| board["has_remote_hosts"] == true)
    {
        if let Some(total) = board["counts"]["your_turn"].as_u64() {
            let suffix = if board["counts"]["coverage"] == "partial" {
                "+"
            } else {
                ""
            };
            let _ = writeln!(out, "Fleet Your turn ({total}{suffix})");
        }
    }
    if let Some(count) = decisions
        .board
        .as_ref()
        .and_then(|board| board["counts"]["stale"].as_u64())
        .filter(|count| *count > 0)
    {
        let _ = writeln!(out, "Stale ({count}) · tend review stale");
    }
    out.trim_end().to_string()
}

pub(crate) fn folded_cards(board: &serde_json::Value) -> String {
    let mut out = String::new();
    let Some(cards) = board["cards"].as_object() else {
        return out;
    };
    for (title, lanes, flag) in [
        ("Older", &["needs_you", "fyi"][..], Some("older")),
        ("Overdue", &["needs_you"][..], Some("overdue")),
        ("Later", &["deferred"][..], None),
        ("Waiting on you", &["waiting_on_you"][..], None),
    ] {
        let rows: Vec<_> = cards
            .iter()
            .filter(|(_, card)| {
                lanes.iter().any(|lane| card["lane"] == *lane)
                    && flag.is_none_or(|name| card[name] == true)
            })
            .collect();
        if rows.is_empty() {
            continue;
        }
        let _ = writeln!(out, "{title} ({})", rows.len());
        for (id, card) in rows {
            let host = card["host"].as_str().unwrap_or("local");
            let title = card["title"].as_str().unwrap_or("Waiting on you");
            let title: String = title.chars().filter(|c| !c.is_control()).collect();
            let until = card["deferred_until"]
                .as_str()
                .or_else(|| card["recheck_at"].as_str())
                .map(|at| format!(" · until {at}"))
                .unwrap_or_default();
            let _ = writeln!(out, "  {id} · {host} · {title}{until}");
        }
    }
    out
}

/// The Dismiss seen offer while Older or Unknown rows show, and the count
/// of rows already folded.
fn push_dismiss_seen(out: &mut String, decisions: &Decisions, unknown: usize, hidden: usize) {
    let Some(board) = decisions
        .board
        .as_ref()
        .filter(|board| board["dismiss_seen"] == true)
    else {
        return;
    };
    let older = board["counts"]["older"].as_u64().unwrap_or(0);
    let dismissed = board["counts"]["dismissed"].as_u64().unwrap_or(0)
        + u64::try_from(hidden).unwrap_or(u64::MAX);
    if dismissed > 0 {
        let _ = writeln!(out, "Dismissed ({dismissed}): back when they change");
    }
    if older > 0 || unknown > 0 {
        out.push_str("Seen the Older and Unknown rows? `tend status --dismiss-seen` folds them\n");
    }
}

pub(crate) fn idle_session_label(count: usize) -> String {
    format!("{count} more session{} idle > 1 day", plural(count))
}

/// The lines under the table: how to answer, the idle fold, FYIs, and any
/// source that could not be read.
fn push_footer(
    out: &mut String,
    triage: &Triage<'_>,
    idle_sessions: usize,
    decisions: &Decisions,
    answer: &str,
) {
    out.push_str(answer);
    let idle = triage.idle_today + triage.earlier;
    if idle > 0 && triage.earlier == 0 {
        let _ = writeln!(out, "Idle ({idle}) — `tend status --all` lists every agent");
    } else if idle > 0 {
        let hint = if idle_sessions == 0 {
            " — `tend status --all` lists every agent"
        } else {
            ""
        };
        let _ = writeln!(
            out,
            "Idle ({idle}): {} today · {} agent{} idle > 1 day{hint}",
            triage.idle_today,
            triage.earlier,
            plural(triage.earlier)
        );
    }
    if idle_sessions > 0 {
        let _ = writeln!(
            out,
            "{} — `tend status --all` to show",
            idle_session_label(idle_sessions)
        );
    }
    if decisions.fyi > 0 {
        let _ = writeln!(
            out,
            "{} FYI{} (not your turn): tend your-turn",
            decisions.fyi,
            plural(decisions.fyi)
        );
    }
    for source in &decisions.unavailable {
        let _ = writeln!(out, "unavailable: {source}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use time::Duration;

    fn agent(session: &str, state: AgentState, idle_for: Duration, prompt: &str) -> Agent {
        let now = OffsetDateTime::now_utc();
        let mut agent = crate::tests::agent(session, Some("%1"), state, prompt);
        agent.last_activity_at = now - idle_for;
        agent.state_entered_at = now - idle_for;
        agent
    }

    #[test]
    fn default_status_names_the_folded_terminal_sessions() {
        let now = OffsetDateTime::now_utc();
        let old = agent("old", AgentState::Idle, Duration::days(3), "done");
        let panes = [crate::tests::pane("%1", "old-project")];
        let output = render_triage(
            &[old],
            &panes,
            &Decisions::default(),
            now,
            CliTheme::plain(),
            100,
            false,
        );
        assert!(
            output.contains("1 more session idle > 1 day — `tend status --all` to show"),
            "{output}"
        );
    }

    #[test]
    fn a_working_row_tend_no_longer_vouches_for_reads_unknown() {
        let now = OffsetDateTime::now_utc();
        let mut silent = agent("silent", AgentState::Working, Duration::hours(50), "resume");
        silent.working_unverified_since = Some(now - Duration::minutes(5));
        let busy = agent(
            "busy",
            AgentState::Working,
            Duration::seconds(3),
            "build it",
        );
        let agents = [silent, busy];
        let triage = triage(&agents, now);
        assert_eq!(triage.working.len(), 1, "left out of the Working count");
        assert_eq!(triage.unknown.len(), 1);
        let panes = [crate::tests::pane("%1", "project")];
        let output = render_triage(
            &agents,
            &panes,
            &Decisions::default(),
            now,
            CliTheme::plain(),
            120,
            false,
        );
        assert!(output.contains("Working (1)"), "{output}");
        assert!(output.contains("Unknown (1)"), "{output}");
        assert!(output.contains("tend doctor --observe"), "{output}");
    }

    #[test]
    fn a_dismissed_unknown_row_stays_folded_until_it_changes() {
        let now = OffsetDateTime::now_utc();
        let mut silent = agent("silent", AgentState::Working, Duration::hours(50), "resume");
        silent.working_unverified_since = Some(now - Duration::minutes(5));
        let panes = [crate::tests::pane("%1", "project")];
        let board = |revision: String| Decisions {
            board: Some(serde_json::json!({
                "dismiss_seen": true,
                "counts": {"older": 0, "dismissed": 2},
                "cards": {},
                "dismissed_agents": {"silent": revision},
            })),
            ..Decisions::default()
        };
        let render = |agent: &Agent, decisions: &Decisions| {
            render_triage(
                std::slice::from_ref(agent),
                &panes,
                decisions,
                now,
                CliTheme::plain(),
                120,
                false,
            )
        };
        let folded = render(
            &silent,
            &board(tend::home_board::dismiss::agent_revision(&silent)),
        );
        assert!(!folded.contains("Unknown (1)"), "{folded}");
        assert!(
            folded.contains("Dismissed (3): back when they change"),
            "{folded}"
        );
        assert!(!folded.contains("--dismiss-seen"), "{folded}");

        // New activity: a new revision, and the row is back with the offer.
        silent.last_activity_at = now;
        let back = render(&silent, &board("old".into()));
        assert!(back.contains("Unknown (1)"), "{back}");
        assert!(back.contains("Dismissed (2)"), "{back}");
        assert!(
            back.contains("`tend status --dismiss-seen` folds them"),
            "{back}"
        );
    }

    #[test]
    fn an_idle_agent_with_background_work_is_told_from_one_with_nothing_left() {
        let now = OffsetDateTime::now_utc();
        let mut waits = agent("waits", AgentState::Idle, Duration::minutes(4), "build it");
        waits.background = Some(tend::state::BackgroundWork {
            shells: 1,
            agents: 2,
            ..Default::default()
        });
        let mut done = agent("done", AgentState::Idle, Duration::minutes(4), "ok");
        done.background = Some(tend::state::BackgroundWork::default());
        let unknown = agent("unknown", AgentState::Idle, Duration::minutes(4), "ok");
        // A dev server left on for days is not something in progress.
        let mut old = waits.clone();
        old.session_id = "old".into();
        old.last_activity_at = now - Duration::days(3);
        let agents = [waits, done, unknown, old];
        let sorted = triage(&agents, now);
        assert_eq!(sorted.background.len(), 1);
        assert_eq!((sorted.idle_today, sorted.earlier), (2, 1));
        let output = render_triage(
            &agents,
            &[crate::tests::pane("%1", "project")],
            &Decisions::default(),
            now,
            CliTheme::plain(),
            120,
            false,
        );
        assert!(output.contains("Background (1)"), "{output}");
        assert!(output.contains("1 shell, 2 agents · build it"), "{output}");
        assert!(output.contains("Idle (3): 2 today"), "{output}");
    }

    #[test]
    fn idle_agents_fold_into_today_and_earlier() {
        let now = OffsetDateTime::now_utc();
        let agents = vec![
            agent("w", AgentState::Working, Duration::seconds(3), "build it"),
            agent("q", AgentState::WaitingInput, Duration::minutes(4), "ask"),
            agent("e", AgentState::Error, Duration::minutes(9), "boom"),
            agent("t", AgentState::Idle, Duration::hours(3), "done today"),
            agent("o", AgentState::Idle, Duration::days(3), "old"),
            agent("s", AgentState::Stopped, Duration::days(9), "older"),
        ];
        let triage = triage(&agents, now);
        assert_eq!(
            triage
                .your_turn
                .iter()
                .map(|a| a.session_id.as_str())
                .collect::<Vec<_>>(),
            ["e", "q"],
            "longest waiting first"
        );
        assert_eq!(triage.working.len(), 1);
        assert_eq!((triage.idle_today, triage.earlier), (1, 2));
    }

    #[test]
    fn an_idle_agent_that_asked_is_your_turn() {
        let now = OffsetDateTime::now_utc();
        let mut asked = agent("a", AgentState::Idle, Duration::days(2), "go");
        asked.awaiting_reply = Some(tend::state::AwaitingReply {
            question: "Merge the branch now?".into(),
            since: now - Duration::hours(8),
        });
        let agents = [asked];
        let triage = triage(&agents, now);
        assert_eq!(triage.your_turn.len(), 1);
        assert_eq!(triage.earlier, 0, "never folded while it waits on you");
        assert!(!is_earlier(&agents[0], now));
        assert_eq!(row_text(&agents[0], false), "? Merge the branch now?");
    }

    #[test]
    fn default_view_lists_only_what_matters_and_one_fold_line() {
        let now = OffsetDateTime::now_utc();
        let mut agents = vec![
            agent(
                "w",
                AgentState::Working,
                Duration::seconds(3),
                "build the parser",
            ),
            agent("t", AgentState::Idle, Duration::hours(3), "finished today"),
            agent(
                "o",
                AgentState::Idle,
                Duration::days(3),
                "finished long ago",
            ),
        ];
        agents.push(agent(
            "d",
            AgentState::Working,
            Duration::seconds(1),
            "[tend:dispatch-b405b317] Task from codex@%146. Claim once for instructions",
        ));
        let out = render_triage(
            &agents,
            &[],
            &Decisions::default(),
            now,
            CliTheme::plain(),
            120,
            false,
        );
        assert!(out.contains("Working (2)"), "{out}");
        assert!(out.contains("build the parser"), "{out}");
        assert!(!out.contains("finished today"), "{out}");
        assert!(!out.contains("finished long ago"), "{out}");
        assert!(!out.contains("[tend:"), "markers stay out: {out}");
        assert!(out.contains("↳ Task from codex@%146"), "{out}");
        assert!(
            out.contains("Idle (2): 1 today · 1 agent idle > 1 day"),
            "one fold line: {out}"
        );
        assert_eq!(out.lines().next(), Some("Your turn (0)"));

        let raw = render_triage(
            &agents,
            &[],
            &Decisions::default(),
            now,
            CliTheme::plain(),
            120,
            true,
        );
        assert!(
            raw.contains("[tend:dispatch-b405b317]"),
            "--verbose keeps: {raw}"
        );
    }

    #[test]
    fn a_marker_prompt_reads_as_the_task_title_when_there_is_one() {
        let mut a = agent(
            "d",
            AgentState::Working,
            Duration::seconds(1),
            "[tend:dispatch-1] Task from codex@%146. Claim once",
        );
        a.ai_title = Some("Fix the signing env".into());
        assert_eq!(row_text(&a, false), "Fix the signing env");
        a.last_prompt = Some("rename the module".into());
        assert_eq!(
            row_text(&a, false),
            "rename the module",
            "typed prompts stay"
        );
    }

    #[test]
    fn your_turn_lists_asks_and_waiting_agents_with_their_question() {
        let now = OffsetDateTime::now_utc();
        let mut waiting = agent("q", AgentState::WaitingChoice, Duration::minutes(4), "go");
        waiting.last_notification = Some("Claude needs your permission to use Bash".into());
        let entry: HumanRequestEntry = serde_json::from_value(serde_json::json!({
            "request_id": "req_1",
            "body": "Ship v0.10.44?\nmore detail",
            "from_session_id": "s",
            "from_pane": "%9",
            "from_alias": "codex",
            "created_at": "2026-11-30T00:00:00Z",
        }))
        .unwrap();
        let decisions = Decisions {
            asks: vec![entry],
            reviews: 2,
            fyi: 1,
            ..Decisions::default()
        };
        let out = render_triage(
            &[waiting],
            &[],
            &decisions,
            now,
            CliTheme::plain(),
            120,
            false,
        );
        assert!(out.contains("Your turn (4)"), "reviews count: {out}");
        assert!(out.contains("Ship v0.10.44?"), "{out}");
        assert!(!out.contains("more detail"), "{out}");
        assert!(out.contains("? Claude needs your permission"), "{out}");
        assert!(out.contains("tend your-turn --filter results"), "{out}");
        assert!(out.contains("1 FYI (not your turn)"), "{out}");
    }

    /// Grouped by project, a few waits still say which window asks what; a
    /// long list stays folded.
    #[test]
    fn a_few_waits_are_listed_under_their_groups() {
        let now = OffsetDateTime::now_utc();
        let render = |count: usize| {
            let agents: Vec<_> = (0..count)
                .map(|n| {
                    let id = format!("synthetic-{n}");
                    let mut waiting =
                        agent(&id, AgentState::WaitingInput, Duration::minutes(4), "go");
                    waiting.last_notification = Some(format!("Claude asks: Which database {n}?"));
                    waiting
                })
                .collect();
            let cards: serde_json::Map<_, _> = (0..count)
                .map(|n| {
                    let card = serde_json::json!({
                        "local": true, "counted": true, "lane": "needs_you",
                        "session_id": format!("synthetic-{n}"), "project": "shop", "host": "local"
                    });
                    (format!("card{n}"), card)
                })
                .collect();
            let decisions = Decisions {
                board: Some(serde_json::json!({
                    "batch_triage": true, "cards": cards, "counts": {"your_turn": count}
                })),
                ..Decisions::default()
            };
            render_triage(&agents, &[], &decisions, now, CliTheme::plain(), 120, false)
        };
        let few = render(FEW_WAITS);
        assert!(!few.contains("shop · local"), "the rows say it all: {few}");
        assert!(!few.contains("--expand-turn"), "{few}");
        assert!(few.contains("? Which database 0?"), "{few}");
        assert!(few.contains("? Which database 4?"), "{few}");
        let mut hooked = agent("h", AgentState::WaitingInput, Duration::minutes(4), "go");
        hooked.last_notification = Some("Claude asks: Deploy?".into());
        assert_eq!(row_text(&hooked, false), "? Deploy?");
        let many = render(FEW_WAITS + 1);
        assert!(many.contains("shop · local (6)"), "{many}");
        assert!(!many.contains("Which database"), "{many}");
    }

    /// The row goes by the name the person gave the window; a name tmux made
    /// up, or one that two windows share, says where the pane is instead.
    #[test]
    fn a_row_goes_by_its_window_name_when_that_names_one_agent() {
        let mut waiting = agent("a", AgentState::WaitingInput, Duration::minutes(4), "go");
        waiting.pane = Some("%1".into());
        let mut pane = crate::tests::pane("%1", "work");
        pane.window_id = "@1".into();
        let at = |name: &str, others: &[tend::tmux::PaneInfo], agents: &[Agent]| {
            let mut pane = pane.clone();
            pane.window_name = name.into();
            let mut panes = vec![pane];
            panes.extend_from_slice(others);
            location(&waiting, agents, &panes, 30)
        };
        assert_eq!(at("api", &[], &[]), "api · claude");
        for made_up in ["", "claude", "zsh", "2.1.358"] {
            assert_eq!(at(made_up, &[], &[]), "work:12.3 · claude", "{made_up}");
        }
        let mut beside = crate::tests::pane("%2", "work");
        beside.window_id = "@1".into();
        beside.window_name = "api".into();
        assert_eq!(at("api", &[beside.clone()], &[]), "api · claude", "a shell");
        let mut second = waiting.clone();
        second.pane = Some("%2".into());
        assert_eq!(
            at("api", &[beside.clone()], &[second]),
            "work:12.3 · claude"
        );
        beside.window_id = "@2".into();
        assert_eq!(at("api", &[beside.clone()], &[]), "work:12.3 · claude");
        assert_eq!(
            at("TASK-FIX-THE-LOGIN-335B4DC1", &[], &[]),
            "fix-the-login · claude"
        );
        for own in ["TASK-12", "TASK-FIX-LOGIN", "TASK-335B4DC1"] {
            assert_eq!(at(own, &[], &[]), format!("{own} · claude"));
        }
        // A number is a name too; names that read the same are not told apart.
        assert_eq!(at("101", &[], &[]), "101 · claude");
        beside.window_name = "pay  api".into();
        assert_eq!(at("pay api", &[beside.clone()], &[]), "work:12.3 · claude");
        beside.window_name = format!("{}-b", "long".repeat(8));
        let long = format!("{}-a", "long".repeat(8));
        assert_eq!(at(&long, &[beside.clone()], &[]), "work:12.3 · claude");
        // Alike only once the agent's kind is beside them.
        beside.window_name = format!("{}x", "n".repeat(27));
        assert_eq!(at(&"n".repeat(27), &[beside], &[]), "work:12.3 · claude");
    }

    /// The scan keeps a server's short name, which another can carry.
    #[test]
    fn a_window_of_a_same_named_server_names_no_agent() {
        let mut waiting = agent("a", AgentState::WaitingInput, Duration::minutes(4), "go");
        waiting.tmux_socket = Some("/a/tend".into());
        let mut pane = crate::tests::pane("%1", "work");
        pane.window_name = "api".into();
        pane.socket = Some("/b/tend".into());
        // Nor do its session and pane numbers.
        assert_eq!(location(&waiting, &[], &[pane.clone()], 30), "%1 · claude");
        pane.socket = Some("/a/tend".into());
        assert_eq!(location(&waiting, &[], &[pane], 30), "api · claude");
    }

    /// Who to answer first, then what else there is; each hint only when it
    /// applies.
    #[test]
    fn the_footer_says_how_to_answer_what_is_there() {
        let now = OffsetDateTime::now_utc();
        let render = |agents: &[Agent]| {
            let decisions = Decisions::default();
            render_triage(agents, &[], &decisions, now, CliTheme::plain(), 120, false)
        };
        let waiting = agent("w", AgentState::WaitingInput, Duration::minutes(4), "go");
        let idle = agent("i", AgentState::Idle, Duration::minutes(4), "go");
        let out = render(&[waiting, idle.clone()]);
        assert!(
            out.ends_with(
                "Answer: `tend go` takes you to the agent\n\
                 Idle (1) — `tend status --all` lists every agent"
            ),
            "{out}"
        );
        assert!(!render(&[idle]).contains("Answer:"));
        // `tend go` cannot reach an agent without a pane.
        let mut paneless = agent("p", AgentState::WaitingInput, Duration::minutes(4), "go");
        paneless.pane = None;
        assert!(!render(&[paneless]).contains("tend go"));
    }

    #[test]
    fn local_turn_leads_and_only_a_configured_fleet_gets_a_total() {
        let board = serde_json::json!({
            "counts": {"your_turn": 3, "coverage": "partial"},
            "cards": {
                "local": {"local": true, "counted": true},
                "deferred": {"local": true, "counted": false},
                "remote": {"local": false, "counted": true}
            },
            "has_remote_hosts": true,
            "local_partial": false
        });
        let mut decisions = Decisions {
            board: Some(board),
            unobserved: 2,
            ..Decisions::default()
        };
        let render = |decisions: &Decisions| {
            render_triage(
                &[],
                &[],
                decisions,
                OffsetDateTime::now_utc(),
                CliTheme::plain(),
                120,
                false,
            )
        };
        let out = render(&decisions);
        assert_eq!(out.lines().next(), Some("Your turn (1)"));
        assert_eq!(out.lines().last(), Some("Fleet Your turn (3+)"));
        assert!(out.contains("2 panes unobserved — tend doctor --observe"));
        decisions.board.as_mut().unwrap()["has_remote_hosts"] = serde_json::json!(false);
        assert!(!render(&decisions).contains("Fleet Your turn"));
    }

    #[test]
    fn reviews_alone_are_your_turn_and_an_unread_source_is_no_all_clear() {
        let now = OffsetDateTime::now_utc();
        let render = |decisions: &Decisions| {
            render_triage(&[], &[], decisions, now, CliTheme::plain(), 120, false)
        };
        let reviews = Decisions {
            reviews: 1,
            ..Decisions::default()
        };
        let out = render(&reviews);
        assert!(out.contains("Your turn (1)"), "{out}");
        assert!(!out.contains("Nothing needs you"), "{out}");

        let unread = Decisions {
            unavailable: vec!["decision queue: timed out".into()],
            ..Decisions::default()
        };
        let out = render(&unread);
        assert!(!out.contains("Nothing needs you and"), "{out}");
        assert!(
            out.contains("Some local decisions could not be read."),
            "{out}"
        );
        assert!(out.contains("unavailable: decision queue"), "{out}");
    }
}
