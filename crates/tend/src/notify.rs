//! Desktop notifications on attention-worthy state transitions.
//!
//! The daemon subscribes to `Store::subscribe()` and, when the user has
//! opted in via `[notifier] enabled = true, backend = "libnotify"`, posts a
//! desktop notification for transitions that need the user's attention:
//!
//! - `* -> WaitingInput` — agent is blocked on the human
//! - `* -> Error`        — agent hit a terminal failure
//! - `Working -> Stopped` — session completed mid-turn (rare but useful)
//! - `* -> Idle` with a question — the turn ended by asking the person
//!   something (`Agent::awaiting_reply`; `Idle -> Idle` when the question
//!   arrives after the stop)
//!
//! Delivery is best-effort. If the notification backend is unavailable
//! (e.g., headless CI, `DBus` not running), each failed post is logged at
//! `warn` and the task keeps running. Backpressure from the broadcast
//! channel is handled by `recv`'s `Lagged` variant — we log and continue
//! from the new cursor.
//!
//! The transport is `notify-rust`, which on Linux/BSD talks `DBus` via
//! `org.freedesktop.Notifications` (libnotify-compatible), on macOS uses
//! `NSUserNotification`, and on Windows uses `WinRT` toasts. No platform
//! gating is needed at this layer.

use crate::config::{NotifierBackend, NotifierConfig};
use crate::state::{Agent, Transition};
use crate::{AgentKind, AgentState};
use std::collections::HashMap;
use std::time::{Duration, Instant};
use tokio::sync::broadcast;

/// Max body length we hand to the notification backend. Longer prompts are
/// truncated with an ellipsis. Most desktop environments clip past ~100
/// chars anyway, and libnotify treats the body as markup on some backends.
const BODY_TRUNCATE: usize = 80;

/// Per-agent re-notify debounce window. A flapping agent that bounces in
/// and out of `WaitingInput` (or an error that re-fires as the agent
/// retries) would otherwise spam a desktop notification on every
/// transition. Within this window we suppress a *repeat of the same
/// state* for the same agent; a genuine state change (e.g. `WaitingInput`
/// → `Error`) always gets through immediately.
const RENOTIFY_WINDOW: Duration = Duration::from_secs(30);

/// Identifies one agent across transitions for debounce bookkeeping.
type NotifyKey = (AgentKind, String);

#[derive(Debug, thiserror::Error)]
pub enum NotifyError {
    /// The broadcast sender was dropped — the store is gone and so is the
    /// daemon; the task should exit cleanly.
    #[error("store broadcast channel closed")]
    Closed,
}

/// Desktop-notifier task.
///
/// Construct with `Notifier::new()` and spawn its `run` future on the
/// tokio runtime. It owns no shared state; one receiver is enough.
#[derive(Debug, Default)]
pub struct Notifier {
    /// App name shown in the notification (GNOME, KDE, macOS all display
    /// this). Kept short and stable so multiple tend notifications group.
    app_name: String,
}

impl Notifier {
    /// Persist the receipt so redraws, progress updates and daemon re-execs
    /// do not repeatedly notify the operator about the same decision.
    pub async fn run_human_requests(
        self,
        collaboration: std::sync::Arc<crate::collaboration::CollaborationStore>,
    ) {
        let mut tick = tokio::time::interval(Duration::from_secs(2));
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            tick.tick().await;
            for request in collaboration.pending_human_notifications().await {
                let title = format!("tend: your response needed ({})", request.from.label());
                // Notification bodies can support markup; escape untrusted text.
                let body = request
                    .body
                    .chars()
                    .take(240)
                    .collect::<String>()
                    .replace('&', "&amp;")
                    .replace('<', "&lt;")
                    .replace('>', "&gt;");
                if post(&self.app_name, &title, &body, false).is_ok() {
                    if let Err(error) = collaboration.mark_notified(&request.id).await {
                        tracing::warn!(%error, "could not persist human notification receipt");
                    }
                }
            }
        }
    }

    pub fn new() -> Self {
        Self {
            app_name: "tend".into(),
        }
    }

    /// Subscribe-and-dispatch loop. Terminates when the broadcast channel
    /// is closed (i.e., the `Store` is dropped, which only happens at
    /// daemon shutdown).
    pub async fn run(self, mut rx: broadcast::Receiver<Transition>) -> Result<(), NotifyError> {
        // Last (target state, fire instant) we posted per agent, so a
        // flapping agent can't spam the desktop. Bounded by the number of
        // live agents; entries are simply overwritten, never leaked to
        // unbounded growth in practice (one per (kind, session_id)).
        let mut last_fired: HashMap<NotifyKey, Fired> = HashMap::new();
        loop {
            match rx.recv().await {
                Ok(t) => {
                    let key = (t.agent.kind, t.agent.session_id.clone());
                    if !should_post(&mut last_fired, key, &t, Instant::now()) {
                        continue;
                    }

                    let (title, body) = render(&self.app_name, &t);
                    // Errors are the one state a user must not miss — mark
                    // them Critical so backends that honor urgency (XDG)
                    // keep them on screen until dismissed.
                    let critical = t.to == AgentState::Error;
                    if let Err(e) = post(&self.app_name, &title, &body, critical) {
                        tracing::warn!(error = %e, "desktop notification post failed");
                    }
                }
                Err(broadcast::error::RecvError::Lagged(n)) => {
                    tracing::warn!(
                        missed = n,
                        "notifier lagged behind state transitions; continuing"
                    );
                }
                Err(broadcast::error::RecvError::Closed) => return Err(NotifyError::Closed),
            }
        }
    }
}

/// What was last posted for an agent.
#[derive(Debug)]
struct Fired {
    state: AgentState,
    at: Instant,
    /// The questions posted in the window while it was uncertain whose they
    /// are, and when; empty when the last one posted is not such a one.
    unsure: Vec<(Unsure, Instant)>,
}

/// A posted question that can turn out to be another agent's.
#[derive(Debug, PartialEq)]
struct Unsure {
    question: String,
    /// When the turn that asked it stopped.
    answer: Option<time::OffsetDateTime>,
}

impl Unsure {
    /// The question `agent` asks now.
    fn asked_by(agent: &Agent) -> Option<Self> {
        agent.awaiting_reply().map(|marker| Self {
            question: marker.question.clone(),
            answer: agent.last_response_at,
        })
    }
}

/// Whether to post `t` at `now`, kept in `last_fired`. A question posted
/// while it was uncertain whose it is holds back only itself: told with another
/// time it can be the next one, and one too many is better than one missed.
fn should_post(
    last_fired: &mut HashMap<NotifyKey, Fired>,
    key: NotifyKey,
    t: &Transition,
    now: Instant,
) -> bool {
    if !should_notify(t) {
        return false;
    }
    let asked = Unsure::asked_by(&t.agent).filter(|_| t.to == AgentState::Idle);
    let recent = |at: Instant| now.saturating_duration_since(at) < RENOTIFY_WINDOW;
    let last = last_fired
        .get(&key)
        .filter(|fired| {
            fired.unsure.is_empty()
                || fired
                    .unsure
                    .iter()
                    .any(|(unsure, at)| asked.as_ref() == Some(unsure) && recent(*at))
        })
        .map(|fired| (fired.state, now.saturating_duration_since(fired.at)));
    if !should_fire(last, t.to, RENOTIFY_WINDOW) {
        return false;
    }
    let mut unsure = Vec::new();
    if let Some(asked) = asked.filter(|_| t.agent.question_is_unsure()) {
        if let Some(fired) = last_fired.remove(&key) {
            unsure = fired.unsure;
            unsure.retain(|(_, at)| recent(*at));
        }
        unsure.push((asked, now));
    }
    last_fired.insert(
        key,
        Fired {
            state: t.to,
            at: now,
            unsure,
        },
    );
    true
}

/// Predicate: does this transition warrant a desktop pop?
fn should_notify(t: &Transition) -> bool {
    if t.to == AgentState::Idle && t.agent.awaiting_reply().is_some() {
        return true;
    }
    matches!(
        (t.from, t.to),
        (
            _,
            AgentState::WaitingInput | AgentState::WaitingChoice | AgentState::Error
        ) | (AgentState::Working, AgentState::Stopped)
    )
}

/// Debounce decision. `last` is `Some((previously-notified target state,
/// elapsed since that notification))` for this agent, or `None` if we've
/// never notified it. Fire when it's a new agent, when the target state
/// differs from what we last posted, or when the re-notify window has
/// elapsed for a repeat of the same state.
fn should_fire(last: Option<(AgentState, Duration)>, to: AgentState, window: Duration) -> bool {
    match last {
        Some((prev_state, elapsed)) => prev_state != to || elapsed >= window,
        None => true,
    }
}

/// Human-readable label for the states we notify on — the machine
/// `snake_case` `Display` (`waiting_input`) reads like a log line, not a
/// message a person wants popped on their desktop.
fn humanize_state(state: AgentState) -> &'static str {
    match state {
        AgentState::WaitingInput => "needs input",
        AgentState::WaitingChoice => "needs choice",
        AgentState::Error => "error",
        AgentState::Stopped => "stopped",
        // Only the four above ever reach `render` (see `should_notify`);
        // keep a sane fallback in case that filter widens later.
        AgentState::Working => "working",
        AgentState::Idle => "idle",
        AgentState::Starting => "starting",
    }
}

/// Build (title, body) strings for a given transition.
fn render(_app: &str, t: &Transition) -> (String, String) {
    let pane = t.agent.pane.as_deref().unwrap_or("-");
    if let Some(marker) = t
        .agent
        .awaiting_reply()
        .filter(|_| t.to == AgentState::Idle)
    {
        let title = format!("tend · {} · asked you", t.agent.kind);
        let question = truncate(&marker.question, BODY_TRUNCATE);
        return (title, format!("pane {pane}: {question}"));
    }
    let title = format!("tend · {} · {}", t.agent.kind, humanize_state(t.to));

    // Prefer the notification message (it's the one the agent explicitly
    // pushed), fall back to last prompt for context.
    let detail = t
        .agent
        .current_notice()
        .or(t.agent.last_prompt.as_deref())
        .unwrap_or("");
    let detail = truncate(detail, BODY_TRUNCATE);
    let body = if detail.is_empty() {
        format!("pane {pane}")
    } else {
        format!("pane {pane}: {detail}")
    };
    (title, body)
}

/// Posts one desktop notification (title, body). It may block, so async callers
/// run it off the runtime; tests pass their own.
pub type DesktopNotice =
    std::sync::Arc<dyn Fn(&str, &str) -> Result<(), String> + Send + Sync + 'static>;

/// The poster for other parts of the daemon, when the user opted in to desktop
/// notifications (`[notifier] enabled = true, backend = "libnotify"`).
pub fn desktop_notice(config: &NotifierConfig) -> Option<DesktopNotice> {
    (config.enabled && matches!(config.backend, NotifierBackend::Libnotify)).then(|| {
        let notice: DesktopNotice = std::sync::Arc::new(|title: &str, body: &str| {
            post("tend", title, body, false).map_err(|error| error.to_string())
        });
        notice
    })
}

/// Post a notification. Factored out so tests can stay hermetic — this is
/// the only function that actually touches `notify-rust`. `critical`
/// escalates urgency on backends that support it (see
/// [`set_critical_urgency`]).
fn post(
    app_name: &str,
    title: &str,
    body: &str,
    critical: bool,
) -> Result<(), notify_rust::error::Error> {
    let mut builder = notify_rust::Notification::new();
    builder.appname(app_name).summary(title).body(body);
    if critical {
        set_critical_urgency(&mut builder);
    }
    builder.show()?;
    Ok(())
}

/// Escalate a notification to Critical urgency where the backend supports
/// it. `notify-rust` only exposes `.urgency()` on XDG (Linux/BSD) and
/// Windows — macOS has no urgency concept — so this is a platform-gated
/// no-op elsewhere rather than a compile error.
#[cfg(any(all(unix, not(target_os = "macos")), target_os = "windows"))]
fn set_critical_urgency(builder: &mut notify_rust::Notification) {
    builder.urgency(notify_rust::Urgency::Critical);
}

#[cfg(not(any(all(unix, not(target_os = "macos")), target_os = "windows")))]
fn set_critical_urgency(_builder: &mut notify_rust::Notification) {}

/// Char-boundary-safe truncation with an ellipsis.
fn truncate(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        return s.to_string();
    }
    let mut out: String = s.chars().take(max.saturating_sub(1)).collect();
    out.push('…');
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::AgentKind;
    use std::sync::Arc;
    use time::macros::datetime;

    fn agent(state: AgentState) -> Agent {
        Agent {
            public_omit: None,
            ask_origin: None,
            tmux_socket: None,
            tmux_session: None,
            kind: AgentKind::ClaudeCode,
            session_id: "s".into(),
            surface: None,
            pane: Some("%7".into()),
            pid: None,
            workload: crate::WorkloadSummary::default(),
            subagents: Vec::new(),
            cwd: None,
            state,
            last_prompt: Some("refactor the ipc module to use tokio io_uring".into()),
            last_prompt_at: Some(datetime!(2026-04-24 12:00:00 UTC)),
            last_response: None,
            recap: None,
            ai_title: None,
            pending_command: None,
            last_notification: None,
            model: None,
            context_used_pct: None,
            cost_usd: None,
            rate_limit_5h_pct: None,
            rate_limit_5h_resets_at: None,
            rate_limit_7d_pct: None,
            rate_limit_7d_resets_at: None,
            rate_limited_until: None,
            rate_limit_scope: None,
            rate_limit_source: None,
            state_source: None,
            started_at: datetime!(2026-04-24 12:00:00 UTC),
            last_activity_at: datetime!(2026-04-24 12:00:00 UTC),
            state_entered_at: datetime!(2026-04-24 12:00:00 UTC),
            last_prompt_origin: None,
            last_event_at: None,
            last_response_at: None,
            last_input: None,
            background: None,
            last_input_after: None,
            stop_times: None,
            awaiting_reply: None,
            working_unverified_since: None,
        }
    }

    #[test]
    fn an_asked_question_notifies_even_idle_to_idle() {
        let mut asked = agent(AgentState::Idle);
        asked.awaiting_reply = Some(crate::state::AwaitingReply {
            question: "머지해도 될까요?".into(),
            since: datetime!(2026-04-24 12:00:00 UTC),
        });
        for from in [AgentState::Working, AgentState::Idle] {
            let t = Transition {
                from,
                to: AgentState::Idle,
                agent: Arc::new(asked.clone()),
            };
            assert!(should_notify(&t), "{from:?} -> Idle");
            let (title, body) = render("tend", &t);
            assert!(title.ends_with("asked you"), "{title}");
            assert_eq!(body, "pane %7: 머지해도 될까요?");
        }
        // A stale marker on a row another writer moved on asks nothing.
        let mut stopped = asked;
        stopped.state = AgentState::Stopped;
        let t = Transition {
            from: AgentState::Idle,
            to: AgentState::Stopped,
            agent: Arc::new(stopped),
        };
        assert!(!should_notify(&t));
    }

    /// A question posted to the person while it can still be a peer's does not
    /// hold back their next one, however the peer's prompt is reported. The
    /// same one, back again, is posted once.
    #[tokio::test]
    #[allow(clippy::too_many_lines)]
    async fn an_unsure_question_does_not_hold_back_the_next_one() {
        use crate::event::{AgentEvent, AgentId};
        const RECORDED: &str = "Shall I deploy?";
        let base = time::OffsetDateTime::now_utc() + time::Duration::minutes(1);
        let at = |seconds| base + time::Duration::seconds(seconds);
        let id = || AgentId {
            kind: AgentKind::ClaudeCode,
            session_id: "s".into(),
            surface: None,
            pane: Some("%1".into()),
            tmux_socket: None,
            cwd: None,
        };
        let prompt = |text: &str, seconds| AgentEvent::PromptSubmitted {
            id: id(),
            prompt: text.into(),
            at: at(seconds),
        };
        let tool = |seconds| AgentEvent::ToolStarted {
            id: id(),
            tool: "Bash".into(),
            subagent: None,
            command: None,
            at: at(seconds),
        };
        let stop = |text: Option<&str>, seconds| AgentEvent::TurnStopped {
            id: id(),
            response: text.map(Into::into),
            recap: None,
            ai_title: None,
            last_input: None,
            background: None,
            idle_confirmed: false,
            at: at(seconds),
        };
        let cases = [
            vec![
                (prompt("peer", 10), 0),
                (stop(Some("Done."), 15), 0),
                (tool(21), 0),
                (stop(None, 30), 0),
                (prompt("mine", 20), 0),
                (tool(41), 0),
                // Whose it is, is not known yet.
                (stop(Some("Shall I merge?"), 50), 1),
                (prompt("peer again", 40), 0),
                (prompt("next", 60), 0),
                (stop(Some("Shall I ship?"), 70), 1),
            ],
            // The next turn's tool first, and the person's prompt in time
            // for its own turn.
            vec![
                (prompt("peer", 10), 0),
                (stop(Some("Done."), 15), 0),
                (tool(21), 0),
                (prompt("mine", 20), 0),
                (stop(Some("Shall I merge?"), 50), 1),
                (tool(61), 0),
                (prompt("peer again", 40), 0),
                (prompt("next", 60), 0),
                (stop(Some("Shall I ship?"), 70), 1),
            ],
            // The same question told twice, and the next prompt told last.
            vec![
                (prompt("peer", 10), 0),
                (stop(Some("Done."), 15), 0),
                (tool(21), 0),
                (stop(None, 30), 0),
                (prompt("mine", 20), 0),
                (tool(41), 0),
                (stop(Some("Shall I merge?"), 50), 1),
                (stop(Some("Shall I merge?"), 51), 0),
                (prompt("peer again", 40), 0),
                (tool(61), 0),
                (stop(Some("Shall I ship?"), 70), 0),
                (prompt("next", 60), 1),
            ],
            vec![
                (tool(21), 0),
                (stop(Some("Shall I continue?"), 30), 1),
                (prompt("peer", 10), 0),
                (prompt("mine", 20), 0),
                (tool(41), 0),
                (stop(Some("Shall I ship?"), 50), 0),
            ],
            // The next prompt in the same clock tick as the answer.
            vec![
                (prompt("peer", 10), 0),
                (stop(Some("Done."), 15), 0),
                (tool(21), 0),
                (prompt("mine", 20), 0),
                (stop(Some("Shall I merge?"), 50), 1),
                (prompt("peer again", 40), 0),
                (prompt("next", 50), 0),
                (stop(Some("Shall I ship?"), 70), 1),
            ],
            // So again, with that prompt told only after its turn's end: it
            // is not asked the first one a second time.
            vec![
                (prompt("peer", 10), 0),
                (stop(Some("Done."), 15), 0),
                (tool(21), 0),
                (prompt("mine", 20), 0),
                (stop(Some("Shall I merge?"), 50), 1),
                (prompt("peer again", 40), 0),
                (tool(51), 0),
                (stop(None, 55), 0),
                (prompt("next", 50), 0),
                (stop(Some("Shall I ship?"), 70), 1),
            ],
            // So again, with the first one told a second time: now it can be
            // that prompt's.
            vec![
                (prompt("peer", 10), 0),
                (stop(Some("Done."), 15), 0),
                (tool(21), 0),
                (prompt("mine", 20), 0),
                (stop(Some("Shall I merge?"), 50), 1),
                (stop(Some("Shall I merge?"), 51), 0),
                (prompt("peer again", 40), 0),
                (tool(52), 0),
                (stop(None, 55), 0),
                (prompt("next", 51), 1),
                (stop(Some("Shall I ship?"), 70), 1),
            ],
            // The next turn asks with the same words.
            vec![
                (prompt("peer", 10), 0),
                (stop(Some("Done."), 15), 0),
                (tool(21), 0),
                (prompt("mine", 20), 0),
                (stop(Some("Shall I continue?"), 50), 1),
                (prompt("peer again", 40), 0),
                (prompt("next", 60), 0),
                (stop(Some("Shall I continue?"), 70), 1),
            ],
            // The next turn also in the same tick as its prompt.
            vec![
                (prompt("peer", 10), 0),
                (stop(Some("Done."), 15), 0),
                (tool(21), 0),
                (prompt("mine", 20), 0),
                (stop(Some("Shall I continue?"), 50), 1),
                (prompt("peer again", 40), 0),
                (prompt("next", 60), 0),
                (stop(Some("Shall I continue?"), 60), 1),
            ],
            // The next turn so too, after a bare stop of its own.
            vec![
                (prompt("peer", 10), 0),
                (stop(Some("Done."), 15), 0),
                (tool(21), 0),
                (prompt("mine", 20), 0),
                (stop(Some("Shall I continue?"), 50), 1),
                (prompt("peer again", 40), 0),
                (prompt("next", 60), 0),
                (stop(None, 65), 0),
                (stop(Some("Shall I continue?"), 60), 1),
            ],
            // Two answers told over and over.
            vec![
                (prompt("mine", 0), 0),
                (tool(21), 0),
                (prompt("mine too", 20), 0),
                (stop(Some("Shall I continue?"), 30), 1),
                (stop(Some("Shall I ship?"), 31), 1),
                (stop(Some("Shall I continue?"), 30), 0),
                (stop(Some("Shall I ship?"), 31), 0),
                (stop(Some("Shall I continue?"), 30), 0),
            ],
            // A prompt in the same tick as its own answer, told twice.
            vec![
                (prompt("mine", 0), 0),
                (tool(21), 0),
                (prompt("mine too", 20), 0),
                (stop(Some("Shall I continue?"), 20), 1),
                (tool(22), 0),
                (stop(Some("Shall I continue?"), 20), 0),
            ],
            // The answer read from the provider's record before its prompt.
            vec![
                (prompt("peer", 10), 0),
                (stop(Some("Done."), 15), 0),
                (stop(Some(RECORDED), 50), 0),
                (prompt("mine", 20), 1),
                (prompt("peer again", 40), 0),
                (prompt("next", 60), 0),
                (stop(Some("Shall I ship?"), 70), 1),
            ],
        ];
        for events in cases {
            let store = crate::state::Store::shared();
            store
                .apply(&AgentEvent::Started {
                    id: id(),
                    at: at(0),
                })
                .await;
            for text in ["peer", "peer again"] {
                let token = store
                    .expect_prompt("%1", None, text, crate::state::PromptOrigin::Peer)
                    .await;
                assert!(token.is_some());
            }
            let mut transitions = store.subscribe();
            let mut last_fired = HashMap::new();
            let now = Instant::now();
            for (event, expected) in events {
                if matches!(&event, AgentEvent::TurnStopped { response: Some(text), .. } if text == RECORDED)
                {
                    store
                        .apply_observed(&event, crate::provenance::StateSource::ProviderRecord)
                        .await;
                } else {
                    store.apply(&event).await;
                }
                let mut posted = 0;
                while let Ok(t) = transitions.try_recv() {
                    let key = (t.agent.kind, t.agent.session_id.clone());
                    posted += usize::from(should_post(&mut last_fired, key, &t, now));
                }
                assert_eq!(posted, expected, "{event:?}");
            }
        }
    }

    #[test]
    fn the_desktop_poster_exists_only_when_opted_in() {
        let given = |enabled, backend| desktop_notice(&NotifierConfig { enabled, backend });
        assert!(desktop_notice(&NotifierConfig::default()).is_none());
        assert!(given(false, NotifierBackend::Libnotify).is_none());
        assert!(given(true, NotifierBackend::None).is_none());
        assert!(given(true, NotifierBackend::Libnotify).is_some());
    }

    #[test]
    fn filter_matches_attention_transitions() {
        let cases = [
            (AgentState::Working, AgentState::WaitingInput, true),
            (AgentState::Idle, AgentState::WaitingInput, true),
            (AgentState::Working, AgentState::WaitingChoice, true),
            (AgentState::Idle, AgentState::WaitingChoice, true),
            (AgentState::Working, AgentState::Error, true),
            (AgentState::Working, AgentState::Stopped, true),
            // Not attention-worthy:
            (AgentState::Starting, AgentState::Idle, false),
            (AgentState::Idle, AgentState::Working, false),
            (AgentState::Working, AgentState::Idle, false),
            (AgentState::Idle, AgentState::Stopped, false),
        ];
        for (from, to, expected) in cases {
            let t = Transition {
                from,
                to,
                agent: Arc::new(agent(to)),
            };
            assert_eq!(should_notify(&t), expected, "{from:?} -> {to:?}");
        }
    }

    #[test]
    fn render_uses_last_prompt_when_no_notification() {
        let t = Transition {
            from: AgentState::Working,
            to: AgentState::WaitingInput,
            agent: Arc::new(agent(AgentState::WaitingInput)),
        };
        let (title, body) = render("tend", &t);
        assert_eq!(title, "tend · claude_code · needs input");
        assert!(body.starts_with("pane %7: refactor"), "body = {body:?}");
    }

    #[test]
    fn humanize_state_is_human_readable() {
        assert_eq!(humanize_state(AgentState::WaitingInput), "needs input");
        assert_eq!(humanize_state(AgentState::WaitingChoice), "needs choice");
        assert_eq!(humanize_state(AgentState::Error), "error");
        assert_eq!(humanize_state(AgentState::Stopped), "stopped");
    }

    #[test]
    fn should_fire_debounces_same_state_within_window() {
        let window = Duration::from_secs(30);
        // Never notified before → fire.
        assert!(should_fire(None, AgentState::WaitingInput, window));
        // Same state, still inside the window → suppress (flapping agent).
        assert!(!should_fire(
            Some((AgentState::WaitingInput, Duration::from_secs(5))),
            AgentState::WaitingInput,
            window,
        ));
        // Same state, window elapsed → fire again (still stuck; remind).
        assert!(should_fire(
            Some((AgentState::WaitingInput, Duration::from_secs(31))),
            AgentState::WaitingInput,
            window,
        ));
        // Different target state inside the window → always fire (a real
        // escalation like input → error must not be swallowed).
        assert!(should_fire(
            Some((AgentState::WaitingInput, Duration::from_secs(1))),
            AgentState::Error,
            window,
        ));
    }

    /// A desktop notification falls back to the last prompt as on main,
    /// tend's external wake prompt included: it is the owner's own screen
    /// (owner parity).
    #[test]
    fn render_falls_back_to_an_external_wake_for_the_owner() {
        let mut a = agent(AgentState::Working);
        a.last_notification = None;
        a.last_prompt =
            Some("[tend] 2 external assignments have a new question from @muse.".into());
        let t = Transition {
            from: AgentState::Idle,
            to: AgentState::Working,
            agent: Arc::new(a),
        };
        let (_, body) = render("tend", &t);
        assert!(body.contains("@muse"), "{body}");
    }

    #[test]
    fn render_truncates_long_body() {
        let mut a = agent(AgentState::WaitingInput);
        a.last_notification = Some("x".repeat(500));
        let t = Transition {
            from: AgentState::Working,
            to: AgentState::WaitingInput,
            agent: Arc::new(a),
        };
        let (_, body) = render("tend", &t);
        // "pane %7: " is 9 chars; body then up to BODY_TRUNCATE chars incl. ellipsis.
        let suffix = body.strip_prefix("pane %7: ").unwrap();
        assert!(suffix.chars().count() <= BODY_TRUNCATE);
        assert!(suffix.ends_with('…'));
    }

    #[test]
    fn truncate_is_char_boundary_safe() {
        // A multi-byte char right at the boundary must not panic or split.
        let s = "a".repeat(79) + "é";
        let out = truncate(&s, 80);
        assert_eq!(out.chars().count(), 80);
    }
}
