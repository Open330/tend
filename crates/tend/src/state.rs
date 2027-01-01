//! In-memory agent registry.
//!
//! Events flow in, `Agent` rows are updated. No persistence — a daemon
//! restart drops state, and adapters re-announce on the next event.
//!
//! Concurrency: a single `tokio::sync::RwLock` guards the registry. This is
//! fine at the event rates we expect (tens/sec peak); revisit if profiling
//! shows contention.
//!
//! State-change fanout: the store owns a `tokio::sync::broadcast` channel
//! that emits a `Transition` on every `state`-field change. This is an
//! **in-process** signal only — it is not exposed over IPC — and is used
//! by the daemon's desktop-notifier task to wake users when an agent moves
//! into `WaitingInput` or `Error`.

use crate::backend::{HostKind, PaneObservation};
use crate::event::{
    AgentEvent, AgentId, AgentKind, AgentState, NotificationLevel, RateLimitScope, RateLimitSource,
    SurfaceRef,
};
use crate::history::{HistoryEntry, HistoryOptions, PromptHistory};
use crate::metrics::Metrics;
use crate::process_tree::WorkloadSummary;
use crate::provenance::{StateProvenance, StateSource};
use crate::tmux::PaneInfo;
use serde::{Deserialize, Serialize};
use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::{Duration, Instant};
use time::OffsetDateTime;
use tokio::sync::{broadcast, watch, Notify, RwLock};

/// Prefix used by `tend sync` / startup discovery for the `session_id` of a
/// synthesized `Started` event. The store recognizes this prefix to keep
/// dedup honest: a real hook event arriving for the same `(kind, pane, socket)`
/// replaces the synthetic placeholder rather than racing it.
///
/// Kept here (not in the runtime crate) so the no-I/O store layer can dedup
/// without taking a cross-crate dependency on the discovery module.
pub const SYNTHETIC_SESSION_PREFIX: &str = "synthetic-";
const CLAUDE_IDLE_PROMPT_NOTIFICATION: &str = "Claude is waiting for your input";

/// The listing that names a pane: a grouped session reports one per `~view~`
/// member; the base session represents it whatever the scan order.
fn best_listing<'p>(listings: impl Iterator<Item = &'p PaneInfo>) -> Option<&'p PaneInfo> {
    listings.fold(None, |kept, pane| match kept {
        Some(kept) if !crate::tmux::prefer_listing(pane, kept) => Some(kept),
        _ => Some(pane),
    })
}

fn is_synthetic(session_id: &str) -> bool {
    session_id.starts_with(SYNTHETIC_SESSION_PREFIX)
}

fn same_pane_identity(agent: &Agent, pane: &str, tmux_socket: Option<&str>) -> bool {
    if agent.pane.as_deref() != Some(pane) {
        return false;
    }
    match (agent.tmux_socket.as_deref(), tmux_socket) {
        (Some(left), Some(right)) => {
            crate::backend::pane_endpoints_match(agent.pane.as_deref(), left, right)
        }
        (None, None) => true,
        (Some(_), None) | (None, Some(_)) => false,
    }
}

fn pane_is_live(
    agent: &Agent,
    panes_by_id: &HashMap<&str, Vec<&PaneInfo>>,
    observed_endpoints: &HashSet<&str>,
    observing_kind: HostKind,
) -> bool {
    if agent.pid.is_some() {
        return true;
    }
    // Cross-host reaping guard: an observation from one backend only governs
    // rows whose pane id belongs to that backend's host. A tmux-backend daemon
    // physically cannot see herdr/zellij panes (and vice versa), so a namespaced
    // id for *another* host missing from this snapshot is not death — it's just
    // out of view. Treat such rows as live so a tmux→herdr migration (both hosts
    // active) doesn't reap the other host's live rows every reconcile tick.
    // Unknown-shape ids (`None`) fall through to the active backend's normal
    // governance, exactly as before this guard existed.
    if let Some(pane_id) = agent.pane.as_deref() {
        if let Some(host) = crate::backend::pane_id_host_kind(pane_id) {
            if host != observing_kind {
                return true;
            }
        }
    }
    // A single RmuxBackend observes exactly one socket (the endpoint inherited
    // through RMUX, or the default). Hook events can register agents from
    // other named sockets, and pane ids repeat on every server. Absence from
    // this snapshot is negative evidence only when the agent's endpoint is
    // among the endpoints actually represented by the snapshot.
    if observing_kind == HostKind::Rmux {
        if let Some(endpoint) = agent.tmux_socket.as_deref() {
            if !observed_endpoints.contains(endpoint) {
                return true;
            }
        }
    }
    match agent.pane.as_deref() {
        Some(pane_id) => match (panes_by_id.get(pane_id), agent.tmux_socket.as_deref()) {
            (None, _) => false,
            (Some(candidates), Some(socket)) => candidates
                .iter()
                .any(|pane| pane.socket.as_deref().is_none_or(|value| value == socket)),
            (Some(_), None) => true,
        },
        None => true,
    }
}

/// The endpoint of a row that sits in an rmux pane; `None` for any other row,
/// and for one whose process, not its pane, says whether it lives.
fn rmux_row_endpoint(agent: &Agent) -> Option<&str> {
    let pane = agent.pane.as_deref().filter(|_| agent.pid.is_none())?;
    (crate::backend::pane_id_host_kind(pane) == Some(HostKind::Rmux))
        .then_some(agent.tmux_socket.as_deref())
        .flatten()
}

/// Remove the rows `keep` refuses. Returns how many, and the `Stopped`
/// transition of each that was not stopped yet, to send once unlocked.
fn reap_rows(
    agents: &mut HashMap<String, Agent>,
    keep: impl Fn(&Agent) -> bool,
) -> (usize, Vec<Transition>) {
    let reaped_at = OffsetDateTime::now_utc();
    let mut transitions = Vec::new();
    let before = agents.len();
    agents.retain(|_, a| {
        let keep = keep(a);
        if !keep && a.state != AgentState::Stopped {
            let mut stopped = a.clone();
            let from = stopped.state;
            stopped.state = AgentState::Stopped;
            stopped.state_source = Some(advance_state(
                &stopped,
                StateSource::PaneInventory,
                reaped_at,
            ));
            stopped.state_entered_at = reaped_at;
            stopped.last_activity_at = reaped_at;
            transitions.push(Transition {
                from,
                to: AgentState::Stopped,
                agent: Arc::new(stopped),
            });
        }
        keep
    });
    (before - agents.len(), transitions)
}

fn normalize_hydrated_agent(mut agent: Agent) -> Agent {
    if is_legacy_claude_idle_prompt_wait(&agent) {
        agent.state = AgentState::Idle;
        agent.state_entered_at = agent.last_activity_at;
    }
    // A marker survives a restart only on the idle row it was set on;
    // hydration replays no transition, so it notifies nobody again.
    if agent.state != AgentState::Idle {
        agent.awaiting_reply = None;
    }
    agent
}

fn is_legacy_claude_idle_prompt_wait(agent: &Agent) -> bool {
    agent.kind == AgentKind::ClaudeCode
        && agent.state == AgentState::WaitingInput
        && agent.last_notification.as_deref() == Some(CLAUDE_IDLE_PROMPT_NOTIFICATION)
}

/// Capacity of the in-process state-transition broadcast. Slow subscribers
/// that lag past this see `RecvError::Lagged` and should resync via
/// `Store::snapshot` — the notifier task logs and continues; the dashboard
/// SSE handler emits an `event: lagged` so its client can do the same.
///
/// Sized for the dashboard case: a long-running SSE connection over a
/// brief burst (e.g. a refactor touching many panes at once) should not
/// see lag on a healthy network. 256 is ~4× the in-process notifier's
/// previous capacity; bump again if profiling shows lag on real traffic.
const TRANSITION_CHANNEL_CAPACITY: usize = 256;

/// Capacity of the in-process prompt broadcast. Sized identically to the
/// transition channel — sinks subscribe here to receive every
/// `PromptSubmitted` event without having to reverse-engineer prompts
/// from `Transition` payloads. Slow subscribers see `RecvError::Lagged`
/// and should log + continue (same pattern as the notifier).
const PROMPT_CHANNEL_CAPACITY: usize = 256;

/// Upper bound on tracked in-flight subagents per agent. A safety cap so a
/// missed `ToolCompleted` (crash, dropped hook) can't grow the list without
/// bound; real fan-out is far below this.
const MAX_SUBAGENTS: usize = 32;

/// A subagent (Claude `Task` child) currently running under an agent.
/// Entries are pushed on the `Agent`/`Task` `ToolStarted` and removed on its
/// `ToolCompleted`, or at the end of the turn. A subagent that goes on in the
/// background reports no end of its own, so one that ended mid-turn stays
/// listed until that stop; [`Agent::background`] then counts those that run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Subagent {
    /// Task `subagent_type`, e.g. `"Explore"`, `"general-purpose"`.
    pub kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(with = "time::serde::rfc3339")]
    pub started_at: OffsetDateTime,
}

/// Explicit execution ownership, persisted independently of Ask history.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AskOrigin {
    pub execution_id: String,
    #[serde(default)]
    pub awaiting_interactive_binding: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Agent {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ask_origin: Option<AskOrigin>,
    pub kind: AgentKind,
    /// Agent-runtime session identity (Claude/Codex/etc.). The Rust field name
    /// remains temporarily source-compatible, while every serialized public
    /// boundary uses the unambiguous canonical name.
    #[serde(rename = "agent_session_id", alias = "session_id")]
    pub session_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub surface: Option<SurfaceRef>,
    pub pane: Option<String>,
    /// Control endpoint of the server `pane` lives on. tmux stores the short
    /// socket name (`default`, `amux`); rmux stores its full native socket path
    /// so `rmux -S` can target it. The historical field name remains for wire
    /// compatibility. Optional and purely additive on the wire.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tmux_socket: Option<String>,
    /// Name of the tmux session `pane` belongs to, backfilled by the
    /// reconciler's multi-socket pane scan each tick. Optional and purely
    /// additive on the wire.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tmux_session: Option<String>,
    pub cwd: Option<String>,
    /// OS process id for pid-tracked rows (`AgentKind::Task`). When set,
    /// the reconciler governs this agent's liveness by checking whether the
    /// process is still alive instead of by tmux pane presence, and flips
    /// it to `Stopped` once the pid is gone. `None` for hook/pane agents.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pid: Option<u32>,
    /// Best-effort summary of extra work spawned below this pane's primary
    /// agent process: shell commands, nested agent sessions, and helper
    /// processes. Refreshed by the reconciler from OS process-tree state.
    /// Empty on hosts/backends that cannot expose pane PIDs.
    #[serde(default, skip_serializing_if = "WorkloadSummary::is_empty")]
    pub workload: WorkloadSummary,
    /// Subagents (Claude `Task` children) currently in flight under this
    /// agent, newest last. Pushed on the Task `ToolStarted` and cleared on
    /// its `ToolCompleted` / at turn end. Empty for agents with none.
    /// Additive on the wire.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub subagents: Vec<Subagent>,
    pub state: AgentState,
    pub last_prompt: Option<String>,
    /// Wall-clock of the most recent user prompt. Kept separately from
    /// `last_activity_at` so Fleet clients can sort by operator input even
    /// after tools and assistant output have advanced general activity.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "time::serde::rfc3339::option"
    )]
    pub last_prompt_at: Option<OffsetDateTime>,
    /// Last assistant response captured for this agent. Populated by the
    /// `TurnStopped` ingest path when the adapter could read the
    /// transcript; remains `None` for adapters that don't expose response
    /// text. Optional so the field is purely
    /// additive on the wire and in the UI.
    pub last_response: Option<String>,
    /// Agent-authored session recap: Claude Code's `※ recap: …` read from
    /// its transcript, or Codex's `Conversation recap` observed in its TUI.
    /// Sparse metadata retained across turns. Summaries prefer the latest
    /// response over this recap, then fall back to title and prompt.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recap: Option<String>,
    /// Claude Code's rolling short session title — the same string it puts
    /// in the tmux pane title. Rewritten far more often than a recap, so
    /// it's the practical steady-state summary. Additive on the wire.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ai_title: Option<String>,
    pub last_notification: Option<String>,
    /// The shell command the agent's last shell tool call asked to run, as
    /// its hook reported it; cleared when that tool completes or the turn
    /// moves on. Approval rules require it to be the command on screen.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pending_command: Option<String>,
    pub model: Option<String>,
    pub context_used_pct: Option<f32>,
    pub cost_usd: Option<f64>,
    /// 5-hour rate-limit window utilization (0–100), refreshed by
    /// statusline Heartbeats. Optional because adapters that don't
    /// surface limit data (Codex today) leave it unset.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rate_limit_5h_pct: Option<f32>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "time::serde::rfc3339::option"
    )]
    pub rate_limit_5h_resets_at: Option<OffsetDateTime>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rate_limit_7d_pct: Option<f32>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "time::serde::rfc3339::option"
    )]
    pub rate_limit_7d_resets_at: Option<OffsetDateTime>,
    /// Set by a `RateLimited` event — the user has been told they're
    /// capped until this timestamp. Cleared on the next `Started` for
    /// the same row (a fresh session means the wall has been cleared)
    /// or rendered as elapsed by the watch UI once `now > resets_at`.
    /// `None` when no limit hit has been observed, or when the source
    /// (e.g., `StopFailure` 429) didn't carry a reset time.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "time::serde::rfc3339::option"
    )]
    pub rate_limited_until: Option<OffsetDateTime>,
    /// Which window (`five_hour` / `seven_day`) the most recent
    /// `RateLimited` event named, when known. Drives the watch UI label
    /// so a 7-day cap doesn't get rendered as a 5-hour cap and vice
    /// versa. Cleared together with `rate_limited_until`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rate_limit_scope: Option<RateLimitScope>,
    /// Which signal pinned the current cap, when one is active.
    /// Distinguishes *soft* caps (statusline saturation — auto-clears
    /// when the next heartbeat reports utilization back below 100) from
    /// *hard* caps (`StopFailure` 429 / transcript synthetic — stay
    /// pinned until the next `Started`). Without this distinction a
    /// long-running session that hit the cap and then the window rolled
    /// over would keep its row glowing red forever.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rate_limit_source: Option<RateLimitSource>,
    /// Which kind of signal set the current `state`, and when. `None` on
    /// rows restored from a snapshot written before this field existed.
    /// Additive on the wire (`agent_state_source_v1`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state_source: Option<crate::provenance::StateProvenance>,
    #[serde(with = "time::serde::rfc3339")]
    pub started_at: OffsetDateTime,
    #[serde(with = "time::serde::rfc3339")]
    pub last_activity_at: OffsetDateTime,
    /// Wall-clock at which the agent most recently entered its current
    /// `state`. Drives the watch UI's stuck-duration suffix so operators
    /// can spot forgotten `WaitingInput` / `WaitingChoice` rows. Old
    /// snapshots written before this field existed deserialize with the
    /// rehydrate timestamp — the duration restarts at restart, which is
    /// less misleading than a 1970-anchored multi-decade reading.
    #[serde(default = "default_state_entered_at", with = "time::serde::rfc3339")]
    pub state_entered_at: OffsetDateTime,
    /// Latest ingested adapter-event timestamp. Daemon observations and local
    /// state transitions must never advance this ordering watermark.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "time::serde::rfc3339::option"
    )]
    pub last_event_at: Option<OffsetDateTime>,
    /// Who caused the latest prompt, when tend delivered it: a person via
    /// tend (Home's composer, `tend send`), a peer, automation, or tend
    /// without a declared purpose. `Unknown` when no tend delivery matched
    /// it: typed by hand, or generated by the provider. Not proof a human
    /// typed it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_prompt_origin: Option<PromptOrigin>,
    /// When the latest turn that reported a response stopped; compared with
    /// `last_prompt_at`, it tells whether `last_response` answers the
    /// latest prompt or an earlier one. None before any response.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "time::serde::rfc3339::option"
    )]
    pub last_response_at: Option<OffsetDateTime>,
    /// What the latest finished turn last sent the model, and when: about
    /// the context sent again once the provider's cache has expired. Set at
    /// a turn's end (Claude only today), cleared by the next prompt and by a
    /// session start, which also follows a compaction and an account swap.
    /// Additive on the wire (`last_input_v1`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_input: Option<LastInput>,
    /// The latest accepted prompt or session start. A `last_input` from
    /// before it is over, even when the stop that reports it arrives later.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "time::serde::rfc3339::option"
    )]
    pub last_input_after: Option<OffsetDateTime>,
    /// When the newest reported turn end was, and how old `recap` and
    /// `ai_title` are: stops can arrive out of order. Additive on the wire.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stop_times: Option<StopTimes>,
    /// What was still running or scheduled in the agent when its latest turn
    /// ended (Claude only today): it goes on by itself when that finishes.
    /// All zero means the agent said nothing was; None means it did not say.
    /// Cleared with `last_input`; read through [`Agent::background`].
    /// Additive on the wire (`background_work_v1`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub background: Option<BackgroundWork>,
    /// The latest turn ended by asking the person something, inferred from
    /// `last_response` (`crate::awaiting_reply`). Meaningful only while the
    /// row is `Idle`; read it through [`Agent::awaiting_reply`]. A persisted
    /// inference, not a request: an explicit `tend_request_attention` stays
    /// the authoritative human request. Additive on the wire
    /// (`awaiting_reply_v1`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub awaiting_reply: Option<AwaitingReply>,
    /// When tend stopped vouching for this row's `Working`: no adapter
    /// event for [`STALE_WORKING_AFTER`], a state no provider hook or record
    /// set (a hookless or wrapper pane), and its tmux window printed
    /// nothing for as long. Clients show it as Unknown (`tend doctor
    /// --observe`) and leave it out of Working counts. Meaningful only
    /// while the row is `Working`; read it through
    /// [`Agent::working_unverified`]. Additive on the wire
    /// (`working_unverified_v1`).
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "time::serde::rfc3339::option"
    )]
    pub working_unverified_since: Option<OffsetDateTime>,
    /// The fields of this exact record a reader other than the operator
    /// never gets, as its own host's tendd classified them when it wrote
    /// the record for a Fleet relay
    /// ([`crate::collaboration::public_omissions`],
    /// [`crate::fleet::FLEET_AGENT_PUBLIC_VIEW_CAPABILITY`]). Set only on
    /// such a copy, never on a stored row; a record without it reaches such
    /// a reader without free text ([`crate::fleet::public_remote_agents`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub public_omit: Option<Vec<String>>,
}

impl Agent {
    /// The background work an idle agent waits on; None when it is not idle,
    /// has none, did not say, or asked the person something (its question
    /// comes first).
    #[must_use]
    pub fn background(&self) -> Option<BackgroundWork> {
        self.background.filter(|work| {
            self.state == AgentState::Idle && self.awaiting_reply.is_none() && !work.is_empty()
        })
    }

    /// Keep what a turn that ended at `at` left running, unless a later
    /// prompt, session start or report is already known. Its own time, not
    /// `last_response_at`: a turn can end without a response.
    fn record_background(&mut self, work: BackgroundWork, at: OffsetDateTime) {
        if self.last_input_after.is_none_or(|after| at >= after)
            && self.background_at().is_none_or(|last| at >= last)
        {
            self.background = Some(BackgroundWork {
                at: Some(at),
                ..work
            });
        }
    }

    fn background_at(&self) -> Option<OffsetDateTime> {
        self.background.and_then(|work| work.at)
    }

    /// A prompt or session start at `at`: a request up to then no longer
    /// describes the conversation. One made after it (the start arrived
    /// late) still does.
    fn end_last_input(&mut self, at: OffsetDateTime) {
        if self.background_at().is_none_or(|last| at >= last) {
            self.background = None;
        }
        self.last_input_after = self.last_input_after.max(Some(at));
        if self.last_input.is_some_and(|input| input.at <= at) {
            self.last_input = None;
        }
    }

    /// A prompt that arrived after later events of its own turn. Unless that
    /// turn is known to have ended, or the session has started again since,
    /// it is still the newest prompt, so older stops are measured against it.
    /// Only a state older than the prompt gives way to it; anything that
    /// happened since stands. Returns whether the row went back to work.
    fn begin_turn_late(&mut self, prompt: &str, at: OffsetDateTime) -> bool {
        if self.state == AgentState::Stopped
            || self.last_prompt_at.is_some_and(|last| at <= last)
            || self.last_input_after.is_some_and(|last| at < last)
            || self.ended_at().is_some_and(|ended| at <= ended)
        {
            return false;
        }
        self.end_last_input(at);
        self.awaiting_reply = None;
        self.last_prompt = Some(prompt.to_owned());
        self.last_prompt_at = Some(at);
        self.last_activity_at = self.last_activity_at.max(at);
        // The agent's own events leave it idle only until a prompt, unless one
        // told an end since; a later look at the pane still stands.
        let idle = self.state == AgentState::Idle;
        let resumed = self.state != AgentState::Working
            && self
                .state_source
                .is_some_and(|source| source.at < at || (idle && reported(source.source)));
        // Work on supersedes an older quota, as with a prompt on time.
        if resumed || self.state != AgentState::Error {
            self.lift_codex_quota();
        }
        if resumed {
            self.state = AgentState::Working;
            self.state_entered_at = at;
        }
        resumed
    }

    /// Drop the quota Codex's rollout or statusline told, which newer work
    /// supersedes. Returns whether there was one.
    fn lift_codex_quota(&mut self) -> bool {
        let told = self.kind == AgentKind::Codex
            && matches!(
                self.rate_limit_source,
                Some(RateLimitSource::CodexRollout | RateLimitSource::Statusline)
            );
        if told {
            self.rate_limit_source = None;
            self.rate_limit_scope = None;
            self.rate_limited_until = None;
        }
        told
    }

    /// Whether a prompt at `at` is newer than the one the row holds, though
    /// its turn is already over.
    fn follows_held_prompt(&self, at: OffsetDateTime) -> bool {
        self.state != AgentState::Stopped
            && self.last_prompt_at.is_none_or(|last| at > last)
            && self.last_input_after.is_none_or(|last| at >= last)
    }

    /// Whether a prompt newer than `at` was reported after its turn ended.
    fn before_ended_prompt(&self, at: OffsetDateTime) -> bool {
        let times = self.stop_times.unwrap_or_default();
        times.person_prompt.max(times.agent_prompt) > Some(at)
    }

    /// Whether what a response at `at` asks is for an agent or a rule: the
    /// newest prompt reported so far says. While a newer one may be missing,
    /// a question after the person's stays theirs: one too many is better
    /// than one they never see.
    fn answers_agent(&self, at: OffsetDateTime) -> bool {
        let times = self.stop_times.unwrap_or_default();
        let newest = self.last_prompt_at.max(times.agent_prompt);
        (times.agent_prompt > self.last_prompt_at
            || self.last_prompt_origin.is_some_and(asked_by_agent))
            && !times
                .person_prompt
                .is_some_and(|person| at >= person && newest.is_none_or(|last| person > last))
    }

    /// The newest prompt reported, also one whose turn had ended by then.
    pub(crate) fn newest_prompt_at(&self) -> Option<OffsetDateTime> {
        let times = self.stop_times.unwrap_or_default();
        self.last_prompt_at
            .max(times.person_prompt)
            .max(times.agent_prompt)
    }

    /// Whether a question is the person's by a prompt of theirs that was
    /// reported late: a newer one of an agent can be on its way as well.
    pub(crate) fn question_is_unsure(&self) -> bool {
        self.stop_times
            .and_then(|times| times.person_prompt)
            .is_some_and(|person| self.newest_prompt_at() == Some(person))
    }

    /// The person's prompt at `at` turned out to be the one an idle row
    /// answered: give them the question kept back until then.
    fn give_question_back(&mut self, at: OffsetDateTime) {
        let answered = self.last_response_at.filter(|last| *last >= at);
        if let (AgentState::Idle, None, Some(answered), Some(text)) = (
            self.state,
            &self.awaiting_reply,
            answered,
            self.last_response.as_deref(),
        ) {
            self.awaiting_reply = awaiting_reply_after(self, text, answered);
        }
    }

    /// When the newest turn the agent itself reported over ended.
    fn ended_at(&self) -> Option<OffsetDateTime> {
        self.stop_times.and_then(|times| times.ended)
    }

    /// Date a row saved before `stop_times` existed. An idle or ended state
    /// the agent reported says when it ended, and its recap and title came by
    /// then. Else they most likely came before the row's present state, its
    /// latest answer or its latest prompt.
    fn date_stops(&mut self) {
        if self.stop_times.is_some() {
            return;
        }
        let ended = self
            .state_source
            .filter(|source| {
                matches!(self.state, AgentState::Idle | AgentState::Stopped)
                    && reported(source.source)
            })
            // An older stop that came late could date the state back, and its
            // answer, but not when the row came to rest.
            .map(|source| {
                source
                    .at
                    .max(self.state_entered_at)
                    .max(self.last_response_at.unwrap_or(source.at))
            });
        let summary = ended.or(self
            .last_prompt_at
            .max(self.last_response_at)
            .max(Some(self.state_entered_at)));
        self.stop_times = Some(StopTimes {
            ended,
            recap: summary.filter(|_| self.recap.is_some()),
            ai_title: summary.filter(|_| self.ai_title.is_some()),
            person_prompt: None,
            agent_prompt: None,
        });
    }

    /// Whether the turn a prompt at `at` began is known to have ended: a
    /// provider record can be read before the prompt's own hook arrives.
    /// A wait from before that end does not hold the row.
    fn turn_already_ended(&self, at: OffsetDateTime) -> bool {
        (matches!(self.state, AgentState::Idle | AgentState::Error) || self.hold_is_over())
            && self.ended_after(at)
    }

    /// Whether the row shows a wait from before the newest end, or an error
    /// from before the newest answer: a turn can end without one and leave
    /// its error standing.
    fn hold_is_over(&self) -> bool {
        self.state_source.is_some_and(|source| match self.state {
            AgentState::WaitingInput | AgentState::WaitingChoice => self.ended_after(source.at),
            AgentState::Error => self.last_response_at.is_some_and(|last| source.at < last),
            _ => false,
        })
    }

    /// Whether the row shows a wait or error that an event at `at` does not end,
    /// though an end newer than both is known: a prompt came between them.
    fn hold_is_of_newer_turn(&self, at: OffsetDateTime) -> bool {
        let times = self.stop_times.unwrap_or_default();
        let prompts = [self.last_prompt_at, times.person_prompt, times.agent_prompt];
        matches!(
            self.state,
            AgentState::WaitingInput | AgentState::WaitingChoice | AgentState::Error
        ) && self.state_source.is_some_and(|source| {
            prompts
                .iter()
                .flatten()
                .any(|prompt| at < *prompt && *prompt <= source.at)
        })
    }

    /// Whether a stop at `at` is from before the current turn, or before the
    /// wait, error or end the row shows: hooks can arrive out of order, and it
    /// says nothing about the newer state.
    fn stop_is_late(&self, at: OffsetDateTime) -> bool {
        if self.last_prompt_at.is_some_and(|prompt| at < prompt) || self.hold_is_of_newer_turn(at) {
            return true;
        }
        if self.hold_is_over() {
            return false;
        }
        let before_state = self.state_source.is_some_and(|source| at < source.at);
        match self.state {
            AgentState::Idle => false,
            // The turn the error is from can still report its answer.
            AgentState::Error => before_state,
            AgentState::WaitingInput | AgentState::WaitingChoice | AgentState::Stopped => {
                before_state || self.ended_after(at)
            }
            AgentState::Starting | AgentState::Working => self.ended_after(at),
        }
    }

    /// What a tool call at `at` shows: work, unless it is from an earlier
    /// turn. Then the row stands, but a wait or error that is over as well
    /// leaves it idle.
    fn state_of_tool(&self, at: OffsetDateTime) -> AgentState {
        if !self.tool_is_late(at) {
            AgentState::Working
        } else if self.hold_is_over() && !self.hold_is_of_newer_turn(at) {
            AgentState::Idle
        } else {
            self.state
        }
    }

    /// Whether a tool call at `at` is from before the current turn, or from
    /// one known to have ended.
    fn tool_is_late(&self, at: OffsetDateTime) -> bool {
        self.ended_after(at) || self.last_prompt_at.is_some_and(|prompt| at < prompt)
    }

    /// Whether a turn that ended after `at` is already known.
    fn ended_after(&self, at: OffsetDateTime) -> bool {
        self.ended_at().is_some_and(|ended| at < ended)
    }

    /// Keep `input` unless it is from before the current turn or session, or
    /// older than the request already held: hooks can arrive out of order,
    /// and a transcript can still end in the previous turn.
    fn record_last_input(&mut self, input: LastInput) {
        let over = self.last_input_after.is_some_and(|after| input.at <= after);
        let older = self.last_input.is_some_and(|held| input.at < held.at);
        if !over && !older {
            self.last_input = Some(input);
        }
    }
}

/// The times behind what turn ends reported. A missing one is not known.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct StopTimes {
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "time::serde::rfc3339::option"
    )]
    pub ended: Option<OffsetDateTime>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "time::serde::rfc3339::option"
    )]
    pub recap: Option<OffsetDateTime>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "time::serde::rfc3339::option"
    )]
    pub ai_title: Option<OffsetDateTime>,
    /// The newest prompt of the person that was reported only after later
    /// events. When its turn had ended by then, `last_prompt` can still be an
    /// earlier peer's.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "time::serde::rfc3339::option"
    )]
    pub person_prompt: Option<OffsetDateTime>,
    /// The newest one of an agent or a rule reported after its turn had
    /// ended: an older prompt of the person no longer has the question.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "time::serde::rfc3339::option"
    )]
    pub agent_prompt: Option<OffsetDateTime>,
}

/// How much an agent left running or scheduled when its turn ended. Counts
/// only: a task's command and description are free text.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct BackgroundWork {
    pub shells: u32,
    /// Subagents, teammates, workflows and cloud sessions.
    pub agents: u32,
    /// Monitors, MCP tasks and kinds this build does not know.
    pub others: u32,
    /// Scheduled prompts of the session itself.
    pub scheduled: u32,
    /// When the turn that left it ended, set as tendd records it: hooks can
    /// arrive out of order.
    #[serde(
        skip_serializing_if = "Option::is_none",
        with = "time::serde::rfc3339::option"
    )]
    pub at: Option<OffsetDateTime>,
}

impl BackgroundWork {
    #[must_use]
    pub fn is_empty(&self) -> bool {
        [self.shells, self.agents, self.others, self.scheduled] == [0; 4]
    }

    /// `1 shell, 2 agents, 1 scheduled`; empty when there is none.
    #[must_use]
    pub fn label(&self) -> String {
        let plural = |count: u32, one: &str| match count {
            0 => None,
            1 => Some(format!("1 {one}")),
            _ => Some(format!("{count} {one}s")),
        };
        [
            plural(self.shells, "shell"),
            plural(self.agents, "agent"),
            plural(self.others, "task"),
            (self.scheduled > 0).then(|| format!("{} scheduled", self.scheduled)),
        ]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>()
        .join(", ")
    }
}

/// The last model request of an agent's main conversation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct LastInput {
    /// Everything the request sent: new, cache-written and cache-read
    /// tokens.
    pub tokens: u64,
    #[serde(with = "time::serde::rfc3339")]
    pub at: OffsetDateTime,
    /// How long the provider keeps that prompt cached after its last use,
    /// when the record says. The cache can also go earlier.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_ttl_secs: Option<u32>,
}

impl LastInput {
    /// The provider's cache time has passed, so the next prompt likely
    /// sends all of [`Self::tokens`] again. False when the time is unknown.
    #[must_use]
    pub fn cache_may_have_expired(&self, now: OffsetDateTime) -> bool {
        self.cache_ttl_secs
            .is_some_and(|ttl| now - self.at >= time::Duration::seconds(ttl.into()))
    }

    /// `950`, `150k` or `1.2M`.
    #[must_use]
    pub fn tokens_label(&self) -> String {
        match self.tokens {
            0..=999 => self.tokens.to_string(),
            1_000..=999_499 => format!("{}k", (self.tokens + 500) / 1_000),
            tokens => {
                let tenths = tokens / 100_000 + u64::from(tokens % 100_000 >= 50_000);
                format!("{}.{}M", tenths / 10, tenths % 10)
            }
        }
    }
}

/// [`LastInput`]'s fields: all a reader without text access gets of it.
pub const LAST_INPUT_FIELDS: &[&str] = &["tokens", "at", "cache_ttl_secs"];

/// [`BackgroundWork`]'s fields, likewise.
pub const BACKGROUND_FIELDS: &[&str] = &["shells", "agents", "others", "scheduled"];

/// Capability a daemon advertises once its rows carry `background`.
pub const BACKGROUND_CAPABILITY: &str = "background_work_v1";

/// Capability a daemon advertises once its rows carry `last_input`.
pub const LAST_INPUT_CAPABILITY: &str = "last_input_v1";

/// Capability a daemon advertises once its rows carry
/// `working_unverified_since`.
pub const WORKING_UNVERIFIED_CAPABILITY: &str = "working_unverified_v1";

/// How long a hookless `Working` row may go without an event, and its pane
/// without output, before tend calls its state Unknown.
pub const STALE_WORKING_AFTER: time::Duration = time::Duration::hours(3);

/// When the unverified sweep starts sampling a silent row's pane, so the
/// output evidence spans the whole [`STALE_WORKING_AFTER`] window by the
/// time the event silence does.
pub const UNVERIFIED_SAMPLE_AFTER: time::Duration = time::Duration::minutes(30);

/// A `Working` row the unverified sweep samples pane output for
/// ([`Store::unverified_working_candidates`]). Every field fences the
/// mark: a row whose pane, server, state stretch or events moved on since
/// it was read is left alone.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnverifiedCandidate {
    pub session_id: String,
    /// The row's own tmux pane. `None` only for a launch with no pane
    /// (a tend-owned PTY, or `tend proc register` without `--pane`).
    pub pane: Option<String>,
    pub tmux_socket: Option<String>,
    /// For a pid-tracked `Task` row (a wrapper tend launched or was told
    /// about): the launch whose process tree the sweep checks. `None` for
    /// agent rows.
    pub launch: Option<TaskLaunch>,
    pub state_entered_at: OffsetDateTime,
    pub last_event_at: Option<OffsetDateTime>,
    /// Since when neither an event nor a state change came.
    pub quiet_since: OffsetDateTime,
    /// The mark the row shows now ([`Agent::working_unverified`]).
    pub marked: Option<OffsetDateTime>,
}

/// The exact launch behind a `Task` row: the pid tend registered and
/// when, and the tend-owned PTY session it runs in, if any. A process
/// with this pid that started after `registered_at` is another launch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskLaunch {
    pub pid: u32,
    pub registered_at: OffsetDateTime,
    pub surface: Option<String>,
}

/// Whether `agent` is a row whose `Working` tend may stop vouching for:
/// silent for `silent_for` by events and by state changes, its state not
/// set by a provider hook or record, in a plain tmux pane — or, for a
/// pid-tracked `Task` row, in its own pane, its tend-owned PTY, or no
/// output tend can see at all (the sweep then also needs its launch's
/// process tree to be gone, [`TaskLaunch`]).
fn unverified_working_candidate(
    agent: &Agent,
    silent_for: time::Duration,
    now: OffsetDateTime,
) -> Option<UnverifiedCandidate> {
    use crate::provenance::StateSource;
    if agent.state != AgentState::Working {
        return None;
    }
    let quiet_since = agent.last_event_at.map_or(agent.state_entered_at, |event| {
        event.max(agent.state_entered_at)
    });
    if now - quiet_since < silent_for {
        return None;
    }
    if agent.state_source.is_some_and(|provenance| {
        matches!(
            provenance.source,
            StateSource::Hook | StateSource::ProviderRecord | StateSource::ProviderApi
        )
    }) {
        return None;
    }
    let pane = agent.pane.as_deref();
    if pane.is_some_and(|pane| !pane.starts_with('%')) {
        return None;
    }
    let launch = if agent.kind == AgentKind::Task {
        let pid = agent.pid?;
        // Only a tend-owned PTY: another surface kind's output is not read.
        let surface = match agent.surface.as_ref() {
            None => None,
            Some(surface) if surface.kind == crate::event::SurfaceKind::Pty && pane.is_none() => {
                Some(surface.id.clone())
            }
            Some(_) => return None,
        };
        Some(TaskLaunch {
            pid,
            registered_at: agent.started_at,
            surface,
        })
    } else {
        if pane.is_none() || agent.surface.is_some() {
            return None;
        }
        None
    };
    Some(UnverifiedCandidate {
        session_id: agent.session_id.clone(),
        pane: pane.map(str::to_owned),
        tmux_socket: agent.tmux_socket.clone(),
        launch,
        state_entered_at: agent.state_entered_at,
        last_event_at: agent.last_event_at,
        quiet_since,
        marked: agent.working_unverified(),
    })
}

/// What an idle agent asked the person at the end of its turn.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AwaitingReply {
    /// The sentence that asked, trimmed for display, so a person can see
    /// why the row is listed and judge a false positive.
    pub question: String,
    /// When the turn that asked it stopped. Kept across repeated
    /// observations of the same question.
    #[serde(with = "time::serde::rfc3339")]
    pub since: OffsetDateTime,
}

/// Capability a daemon advertises once its rows carry `awaiting_reply`.
pub const AWAITING_REPLY_CAPABILITY: &str = "awaiting_reply_v1";

impl Agent {
    /// When tend stopped vouching for this row's `Working`
    /// (`working_unverified_since`), only while it still is `Working` in
    /// the same stretch it was marked in.
    #[must_use]
    pub fn working_unverified(&self) -> Option<OffsetDateTime> {
        self.working_unverified_since.filter(|since| {
            self.state == AgentState::Working
                && *since >= self.state_entered_at
                && self.last_event_at.is_none_or(|event| event <= *since)
        })
    }

    /// The question this agent is waiting on the person to answer: set only
    /// while the row is `Idle`, so a stale marker on a row another writer
    /// moved on is never read.
    #[must_use]
    pub fn awaiting_reply(&self) -> Option<&AwaitingReply> {
        if self.state == AgentState::Idle {
            self.awaiting_reply.as_ref()
        } else {
            None
        }
    }

    /// `(session, pane, tmux socket)` of a row that is not stopped, when it
    /// has both a pane and a socket.
    #[cfg(feature = "dashboard")]
    pub(crate) fn live_pane_binding(&self) -> Option<(&str, &str, &str)> {
        if self.state == AgentState::Stopped {
            return None;
        }
        Some((
            &self.session_id,
            self.pane.as_deref()?,
            self.tmux_socket.as_deref()?,
        ))
    }
}

/// Whether a prompt's question goes to an agent or a rule, not the person.
const fn asked_by_agent(origin: PromptOrigin) -> bool {
    matches!(origin, PromptOrigin::Peer | PromptOrigin::Automation)
}

/// The marker a response-bearing stop leaves: what the response asks, unless
/// the prompt it answers came from a peer or automation (the question is for
/// that sender). `since` is kept when the same question is observed again.
fn awaiting_reply_after(
    agent: &Agent,
    response: &str,
    at: OffsetDateTime,
) -> Option<AwaitingReply> {
    if agent.answers_agent(at) {
        return None;
    }
    let question = crate::awaiting_reply::classify(response)?;
    let since = match &agent.awaiting_reply {
        Some(existing) if existing.question == question => existing.since,
        _ => at,
    };
    Some(AwaitingReply { question, since })
}

/// Whether the agent itself is the source, with its own time.
const fn reported(source: StateSource) -> bool {
    matches!(source, StateSource::Hook | StateSource::ProviderRecord)
}

fn default_state_entered_at() -> OffsetDateTime {
    OffsetDateTime::now_utc()
}

use crate::pid_liveness::pid_alive;

/// One row's pid liveness, read with no registry lock held.
#[derive(Debug, Clone, Copy)]
struct PidProbe {
    pid: u32,
    /// The row's incarnation. Every registration builds a fresh row stamped
    /// with the current time, so a row re-registered after the probe, even
    /// under the same key with a reused pid, no longer matches.
    started_at: OffsetDateTime,
    alive: bool,
}

impl PidProbe {
    /// Whether `agent` is still the row incarnation this probe checked.
    fn describes(&self, agent: &Agent) -> bool {
        agent.pid == Some(self.pid) && agent.started_at == self.started_at
    }
}

/// A native PTY row with no pane: its surface lookup owns its liveness.
fn is_native_surface_row(agent: &Agent) -> bool {
    agent
        .surface
        .as_ref()
        .is_some_and(|surface| surface.kind == crate::event::SurfaceKind::Pty)
        && agent.pane.is_none()
}

impl Agent {
    /// What the agent says it needs, for a line about the agent now.
    /// `last_notification` outlives the wait it came with: an answered
    /// question stays on the row while the agent works on, idles or is gone.
    #[must_use]
    pub fn current_notice(&self) -> Option<&str> {
        self.last_notification.as_deref().filter(|_| {
            !matches!(
                self.state,
                AgentState::Working | AgentState::Idle | AgentState::Stopped
            )
        })
    }

    /// Prefer a captured response over sparse compaction/resume metadata.
    /// Prompt fallback and notification priority belong to each view.
    pub fn summary_text(&self) -> Option<&str> {
        [
            self.last_response.as_deref(),
            self.recap.as_deref(),
            self.ai_title.as_deref(),
        ]
        .into_iter()
        .flatten()
        .find(|text| !text.trim().is_empty())
    }

    pub(crate) fn new(
        kind: AgentKind,
        session_id: String,
        surface: Option<SurfaceRef>,
        pane: Option<String>,
        cwd: Option<String>,
        at: OffsetDateTime,
    ) -> Self {
        Self {
            public_omit: None,
            ask_origin: None,
            kind,
            session_id,
            surface,
            pane,
            tmux_socket: None,
            tmux_session: None,
            cwd,
            pid: None,
            workload: WorkloadSummary::default(),
            subagents: Vec::new(),
            state: AgentState::Starting,
            last_prompt: None,
            last_prompt_at: None,
            last_response: None,
            recap: None,
            ai_title: None,
            last_notification: None,
            pending_command: None,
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
            started_at: at,
            last_activity_at: at,
            state_entered_at: at,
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

    /// Record a newly-spawned subagent (Claude `Task` child), capped at
    /// [`MAX_SUBAGENTS`] so a missed completion can't grow the list without
    /// bound. Cloned from the wire spec since the event is borrowed.
    fn record_subagent(&mut self, spec: &crate::event::SubagentSpec, at: OffsetDateTime) {
        if self.subagents.len() < MAX_SUBAGENTS {
            self.subagents.push(Subagent {
                kind: spec.kind.clone(),
                description: spec.description.clone(),
                started_at: at,
            });
        }
    }
}

/// In-process notification emitted when an agent's `state` field changes.
///
/// `agent` is the post-transition snapshot, suitable for rendering
/// UI (desktop notification body, log line, status row) without
/// racing further mutations.
///
/// `agent` is wrapped in [`Arc`] specifically because the
/// `tokio::sync::broadcast` channel clones the payload **once per
/// subscriber per `recv()`** — with the daemon's notifier + sinks +
/// every live `tend watch` SSE/IPC subscriber, that fanout was
/// dominating `Store::apply` wall time at modest subscriber counts
/// (4–8). The Arc keeps the per-fanout cost a refcount bump instead
/// of an `Agent`-sized memcpy of the up-to-8 KB-of-`String` payload.
/// See `crates/tend/benches/store_apply.rs` for the measurement.
///
/// Both in-process consumers (sinks, notifier) and IPC subscribers
/// (`tend watch`) receive the same payload — the type is
/// `Serialize + Deserialize` so the daemon can stream it as
/// newline-delimited JSON over the unix socket. `Arc<T>` serializes
/// transparently as `T`, and on the deserializing side rebuilds a
/// fresh, single-strong `Arc<T>` — so the wire format is unchanged.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Transition {
    pub from: AgentState,
    pub to: AgentState,
    pub agent: Arc<Agent>,
}

/// In-process record emitted for each fresh `PromptSubmitted` event.
///
/// Sibling to [`Transition`] — sinks subscribe via
/// [`Store::subscribe_prompts`] and forward these records to external
/// systems (e.g. `oh-my-prompt`'s ingestion API). The `model` field is a
/// best-effort snapshot from the post-apply agent row at the time of the
/// prompt — `None` when no Heartbeat has populated it yet.
/// Who caused a prompt that tend delivered. Declared by the caller that
/// asked tend to type it, matched to the provider's prompt hook exactly
/// (pane, endpoint, text) as the prompt is recorded.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PromptOrigin {
    /// A person asked through tend (Home's reply, `tend send`).
    PersonViaTend,
    /// A peer or collaboration delivery.
    Peer,
    /// An automation rule.
    Automation,
    /// tend typed it for a caller that declared no purpose.
    Tend,
    /// No tend delivery matched: typed in the pane, or provider-generated.
    #[default]
    Unknown,
}

fn parallel_work(current: &Agent, other: &Agent, now: OffsetDateTime) -> bool {
    use crate::collaboration::turn_offer::{issue_key, SAME_TEXT_LEAST};
    let (Some(at), Some(previous), Some(dir), Some(a), Some(b)) = (
        current.last_prompt_at,
        other.last_prompt_at,
        current.cwd.as_deref(),
        current.last_prompt.as_deref(),
        other.last_prompt.as_deref(),
    ) else {
        return false;
    };
    if dir.is_empty()
        || other.cwd.as_deref() != Some(dir)
        || (previous, &other.session_id) >= (at, &current.session_id)
        || (now - at).abs() > time::Duration::seconds(30)
        || at - previous > time::Duration::minutes(10)
        || [current, other].iter().any(|row| {
            row.state != AgentState::Working
                || row.public_omit.is_some()
                || !matches!(
                    row.last_prompt_origin,
                    Some(PromptOrigin::Unknown | PromptOrigin::PersonViaTend)
                )
        })
    {
        return false;
    }
    (a.trim().chars().count() >= SAME_TEXT_LEAST && a.split_whitespace().eq(b.split_whitespace()))
        || issue_key(a).is_some_and(|id| issue_key(b) == Some(id))
}

impl PromptOrigin {
    /// What a caller may declare: a person, a peer or automation. Anything
    /// else (or nothing) is recorded as tend.
    #[must_use]
    pub fn declared(origin: Option<Self>) -> Self {
        match origin {
            Some(origin @ (Self::PersonViaTend | Self::Peer | Self::Automation)) => origin,
            _ => Self::Tend,
        }
    }
}

/// A prompt tend is about to type, waiting for the provider's hook.
#[derive(Debug, Clone)]
struct ExpectedPrompt {
    token: u64,
    /// The one agent session tend tracked on the pane when it registered.
    session: String,
    /// Where tend typed it: a hook from that session elsewhere (resumed in
    /// another pane or on another server) is a different prompt.
    pane: String,
    socket: Option<String>,
    text: String,
    origin: PromptOrigin,
    registered_at: OffsetDateTime,
    until: OffsetDateTime,
}

/// How long a registered delivery waits for its prompt hook.
const EXPECTED_PROMPT_TTL: time::Duration = time::Duration::seconds(60);

#[derive(Debug, Clone)]
pub struct PromptRecord {
    pub id: AgentId,
    pub prompt: String,
    pub at: OffsetDateTime,
    pub model: Option<String>,
    /// Its place among every prompt hook the store accepted, assigned as it
    /// was accepted ([`Store::prompt_sequence`]): a receiver that sees it
    /// late can still tell it came before a given moment.
    pub seq: u64,
    /// Who caused it, when a tend delivery matched it.
    pub origin: PromptOrigin,
}

struct AskExecutionScope {
    kind: AgentKind,
    cwd: String,
    session: Option<String>,
}

pub struct Store {
    launch_identities: std::sync::Mutex<crate::launch_identity::LaunchIdentities>,
    ask_executions: std::sync::Mutex<HashMap<String, AskExecutionScope>>,
    /// Registry of live agents, keyed by session id.
    ///
    /// **Invariant — never hold this write guard across an `.await`.** Every
    /// mutator (`apply`, `register_task`, `reconcile`, `update_workloads`, …)
    /// does only synchronous work under the guard and `drop`s it *before* any
    /// suspending call (disk I/O, `notify_one`, channel sends). Holding it
    /// across a suspension point would serialize — and, if that future stalls,
    /// deadlock — every reader (`snapshot`/`by_pane`/…), which in turn parks
    /// every IPC handler waiting on the store and pins its fd. The IPC layer
    /// bounds the blast radius (handler cap + timeouts), but this invariant is
    /// what keeps lock hold time in the microsecond range to begin with.
    agents: RwLock<HashMap<String, Agent>>,
    transitions: broadcast::Sender<Transition>,
    /// Coalescing invalidation signal; independent of semantic transitions.
    changes: watch::Sender<()>,
    prompts: broadcast::Sender<PromptRecord>,
    /// How many prompt hooks were accepted; each record carries its number.
    prompt_seq: Arc<std::sync::atomic::AtomicU64>,
    /// Deliveries tend registered before typing, each consumed by at most
    /// one matching prompt hook.
    expected_prompts: std::sync::Mutex<Vec<ExpectedPrompt>>,
    expected_prompt_token: std::sync::atomic::AtomicU64,
    /// Registrations a hook consumed, newest last, so a caller can tell its
    /// own prompt's hook from an expiry or a forget.
    consumed_prompts: std::sync::Mutex<std::collections::VecDeque<u64>>,
    /// Disk-backed audit log of every prompt. Lives separately from
    /// `agents` so reaping/GC of the live registry doesn't take prompt
    /// history with it. Tests and consumers that want a no-op history use
    /// [`PromptHistory::in_memory_only`].
    history: Arc<PromptHistory>,
    /// Edge-triggered "registry changed" signal. `Store::apply` (and any
    /// other mutator) calls `notify_one()` after dropping the agents lock;
    /// the snapshotter task wakes, debounces, then writes the registry to
    /// disk. Cheap atomic on the hot path — disk I/O never touches it.
    /// Subscribers that don't care can simply never call `notified()`.
    dirty: Arc<Notify>,
    /// Lock-free runtime counters surfaced via `/api/metrics`. Cloning
    /// is cheap (`Arc`-based); the dashboard's `AppState` shares the
    /// same instance so SSE subscriber bumps and event-apply bumps land
    /// in the same atomics.
    metrics: Metrics,
    /// Scan, bindings and ingestion facts for the subject check of human
    /// items (`subject_evidence.rs`).
    subject: crate::subject_evidence::SubjectObservations,
}

/// The registry held still ([`Store::hold`]).
pub struct RegistryHold<'a> {
    agents: tokio::sync::RwLockReadGuard<'a, HashMap<String, Agent>>,
    subject: &'a crate::subject_evidence::SubjectObservations,
}

impl RegistryHold<'_> {
    #[must_use]
    pub fn agents(&self) -> Vec<Agent> {
        self.agents.values().cloned().collect()
    }

    #[must_use]
    pub fn observations(&self) -> &crate::subject_evidence::SubjectObservations {
        self.subject
    }
}

impl std::fmt::Debug for Store {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Store")
            .field("agents", &self.agents)
            .field("history_path", &self.history.options().path)
            .finish_non_exhaustive()
    }
}

impl Default for Store {
    fn default() -> Self {
        Self::with_history(PromptHistory::in_memory_only(HistoryOptions::default()))
    }
}

/// How long a `Stopped` orphan row (no pane, surface or pid) is kept before
/// the GC removes it; see `Store::gc`.
pub const ORPHAN_STOPPED_TTL: time::Duration = time::Duration::minutes(5);

/// A row no liveness path owns: no pane, no surface, no pid, not a task.
/// Headless runs (a script driving an agent CLI without a terminal) and
/// detached remote sessions produce these.
fn is_orphan(agent: &Agent) -> bool {
    agent.kind != AgentKind::Task
        && agent.pane.is_none()
        && agent.surface.is_none()
        && agent.pid.is_none()
}

impl Store {
    /// Build a store wired to a specific [`PromptHistory`]. Daemon uses
    /// this to plug in a disk-backed instance; tests use the default
    /// `Store::default()` / `Store::shared()` which wire an in-memory-only
    /// history.
    pub fn with_history(history: Arc<PromptHistory>) -> Self {
        let (tx, _) = broadcast::channel(TRANSITION_CHANNEL_CAPACITY);
        let (prompts_tx, _) = broadcast::channel(PROMPT_CHANNEL_CAPACITY);
        Self {
            launch_identities: std::sync::Mutex::default(),
            ask_executions: std::sync::Mutex::new(HashMap::new()),
            agents: RwLock::default(),
            transitions: tx,
            changes: watch::channel(()).0,
            prompts: prompts_tx,
            prompt_seq: Arc::default(),
            expected_prompts: std::sync::Mutex::default(),
            expected_prompt_token: std::sync::atomic::AtomicU64::new(0),
            consumed_prompts: std::sync::Mutex::default(),
            history,
            dirty: Arc::new(Notify::new()),
            metrics: Metrics::new(),
            subject: crate::subject_evidence::SubjectObservations::default(),
        }
    }

    /// Keep the registry still: no hook is applied, and no scan, binding or
    /// fact is recorded (each does so under the registry's write guard)
    /// until the hold is dropped. Mailbox changes judged by what a session
    /// is doing (Close all, a released reservation, the person's follow-up
    /// past a rested one) take it under the mailbox's transaction lock and
    /// keep it through their one durable commit, so a resume or new evidence either lands before its
    /// evaluation or after its commit. An exception to the rule that the
    /// registry guard is never held across an `.await`: the commit awaits
    /// only the mailbox's own lock and write, never the registry.
    pub async fn hold(&self) -> RegistryHold<'_> {
        RegistryHold {
            agents: self.agents.read().await,
            subject: &self.subject,
        }
    }

    /// The evidence the subject check of human items reads: the newest
    /// scan, each session's binding, and facts recorded at ingestion.
    #[must_use]
    pub fn subject_observations(&self) -> &crate::subject_evidence::SubjectObservations {
        &self.subject
    }

    /// Keep the newest reconcile scan for the subject check, and stamp each
    /// live row present in a complete scan with the binding it is seen on.
    pub async fn record_pane_scan(&self, scan: crate::subject_evidence::PaneScan) {
        // Under the write guard, like every hook: evidence never changes
        // while a [`RegistryHold`] keeps the registry still.
        let agents = self.agents.write().await;
        let rows: HashSet<String> = agents.keys().cloned().collect();
        let mut live = Vec::new();
        for agent in agents.values() {
            if agent.state == AgentState::Stopped || is_synthetic(&agent.session_id) {
                continue;
            }
            let (Some(pane), Some(socket)) = (agent.pane.as_deref(), agent.tmux_socket.as_deref())
            else {
                continue;
            };
            let Some(kind) = crate::backend::pane_id_host_kind(pane) else {
                continue;
            };
            let endpoint = crate::backend::pane_endpoint_identity(Some(pane), socket);
            let Some(host) = scan.complete_host(kind) else {
                continue;
            };
            if !host
                .panes
                .iter()
                .any(|p| p.pane_id == pane && p.endpoint.as_deref() == Some(endpoint.as_str()))
            {
                continue;
            }
            live.push((
                agent.session_id.clone(),
                crate::subject_evidence::SubjectBinding {
                    pane: pane.to_owned(),
                    incarnation: scan.incarnation(kind, &endpoint),
                    endpoint,
                },
            ));
        }
        self.subject.stamp_bindings(live, &rows);
        self.subject.set_scan(scan);
        drop(agents);
    }

    /// Borrow the runtime metrics handle. Daemon hands this off to the
    /// dashboard `AppState` so the `/api/metrics` endpoint can read the
    /// same atomics that `Store::apply` (and the snapshotter, etc.)
    /// bump. Cloning the returned value is cheap.
    #[must_use]
    pub fn metrics(&self) -> Metrics {
        self.metrics.clone()
    }

    /// `Arc`-wrapped variant of [`Self::with_history`] mirroring
    /// [`Self::shared`].
    pub fn shared_with_history(history: Arc<PromptHistory>) -> SharedStore {
        Arc::new(Self::with_history(history))
    }

    /// Install an initial set of agents — used on daemon startup to
    /// rehydrate the registry from a previous run's snapshot.
    ///
    /// Upsert by `session_id`: existing entries are overwritten. The daemon
    /// startup path calls this exactly once on an empty store, so the
    /// upsert behavior is moot in practice; callers driving multiple
    /// hydrate passes should de-dup their inputs first. The reconciler
    /// will reap any panes that no longer exist on the next pass, so
    /// loading a stale snapshot is forgiving.
    pub async fn hydrate(&self, initial: Vec<Agent>) {
        let mut agents = self.agents.write().await;
        for a in initial {
            let mut a = normalize_hydrated_agent(a);
            a.date_stops();
            agents.insert(a.session_id.clone(), a);
        }
    }

    /// Seed agents that are missing from the registry but have leftovers
    /// in the prompt-history file. Used on startup, after `hydrate`, to
    /// rebuild rich rows for panes that the previous run never managed
    /// to snapshot — typically because the daemon died before its first
    /// debounce window — but for which we *do* have a recent prompt on
    /// disk.
    ///
    /// Inserts only when the candidate's `session_id` isn't already in
    /// the registry, so a hydrated state.json always wins over a
    /// possibly-staler history reconstruction. Returns the number of
    /// agents actually inserted.
    pub async fn seed_if_absent(&self, candidates: Vec<Agent>) -> usize {
        let mut inserted = 0usize;
        let mut agents = self.agents.write().await;
        for a in candidates {
            if !agents.contains_key(&a.session_id) {
                agents.insert(a.session_id.clone(), a);
                inserted += 1;
            }
        }
        if inserted > 0 {
            drop(agents);
            self.dirty.notify_one();
            self.changes.send_replace(());
        }
        inserted
    }

    /// Insert (or replace) a pid-tracked background task row, surfacing an
    /// arbitrary process in `tend status` / `tend watch`. Used by the
    /// `Register` IPC (`tend register`) and `tend run` PTY spawns. The row
    /// starts `Working` and is flipped to `Stopped` by `reap_dead_pids`
    /// once its pid dies. `name` becomes the session id (and the displayed
    /// NAME); falls back to `task-<pid>` when empty.
    pub async fn register_task(
        &self,
        name: String,
        pid: Option<u32>,
        cwd: Option<String>,
        pane: Option<String>,
        command: Option<String>,
    ) -> Result<String, String> {
        self.register_task_inner(name, pid, cwd, pane, None, command)
            .await
    }

    /// Register a pid-tracked placeholder for a tend-owned terminal surface.
    ///
    /// The generic `spawn_session` path needs a row immediately, before an
    /// allowlisted agent has emitted its first hook. Once a real hook arrives
    /// with the same surface, [`Self::apply`] atomically removes this Task row
    /// and installs the runtime-owned Agent row instead of displaying both.
    pub async fn register_surface_task(
        &self,
        name: String,
        pid: Option<u32>,
        cwd: Option<String>,
        surface: SurfaceRef,
        command: Option<String>,
    ) -> Result<String, String> {
        self.register_task_inner(name, pid, cwd, None, Some(surface), command)
            .await
    }

    async fn register_task_inner(
        &self,
        name: String,
        pid: Option<u32>,
        cwd: Option<String>,
        pane: Option<String>,
        surface: Option<SurfaceRef>,
        command: Option<String>,
    ) -> Result<String, String> {
        let now = OffsetDateTime::now_utc();
        let base = if name.trim().is_empty() {
            format!("task-{}", pid.unwrap_or(0))
        } else {
            name
        };
        let mut agents = self.agents.write().await;
        // Resolve the registry key, handling name collisions:
        let key = match agents.get(&base) {
            // Never clobber a real (non-Task) agent row sharing this name.
            Some(existing) if existing.kind != AgentKind::Task => {
                return Err(format!(
                    "'{base}' already names a live {} agent; pick another --name",
                    existing.kind
                ));
            }
            // Same task re-registering (same pid) — idempotent update in place.
            Some(existing) if existing.pid == pid => base.clone(),
            // A different task already holds this name (e.g. two `tend run`
            // of the same command). Disambiguate so both coexist.
            Some(_) => {
                if let Some(p) = pid {
                    format!("{base}#{p}")
                } else {
                    let mut n = 2;
                    while agents.contains_key(&format!("{base}#{n}")) {
                        n += 1;
                    }
                    format!("{base}#{n}")
                }
            }
            None => base.clone(),
        };
        let mut agent = Agent::new(AgentKind::Task, key.clone(), surface, pane, cwd, now);
        agent.state = AgentState::Working;
        // tend registered this task itself (`tend run`/`register`, a
        // tend-owned PTY), with the exact pid it tracks.
        agent.state_source = Some(advance_state(&agent, StateSource::LaunchMark, now));
        agent.pid = pid;
        agent.last_prompt_at = command.as_ref().map(|_| now);
        agent.last_prompt = command;
        agents.insert(key.clone(), agent);
        drop(agents);
        self.dirty.notify_one();
        self.changes.send_replace(());
        Ok(key)
    }

    /// Handle to the dirty-signal Notify. Snapshotter tasks subscribe via
    /// `dirty().notified().await` to learn when the registry has mutated
    /// without polling. Every mutator in this module calls `notify_one()`
    /// after releasing the agents lock; redundant signals are coalesced by
    /// `Notify`'s saturating-to-1 semantics.
    pub fn dirty(&self) -> Arc<Notify> {
        self.dirty.clone()
    }
}

pub type SharedStore = Arc<Store>;

/// Heartbeat liveness alone is not a UI invalidation. Changed statusline
/// metrics still refresh promptly without cloning the whole agent on each hook.
fn heartbeat_changes_metrics(agent: &Agent, ev: &AgentEvent) -> bool {
    let AgentEvent::Heartbeat {
        model,
        context_used_pct,
        cost_usd,
        rate_limit_5h_pct,
        rate_limit_5h_resets_at,
        rate_limit_7d_pct,
        rate_limit_7d_resets_at,
        ..
    } = ev
    else {
        return false;
    };
    (model.is_some() && model != &agent.model)
        || (context_used_pct.is_some() && context_used_pct != &agent.context_used_pct)
        || (cost_usd.is_some() && cost_usd != &agent.cost_usd)
        || ((agent.kind == AgentKind::Codex || rate_limit_5h_pct.is_some())
            && rate_limit_5h_pct != &agent.rate_limit_5h_pct)
        || ((agent.kind == AgentKind::Codex || rate_limit_5h_resets_at.is_some())
            && rate_limit_5h_resets_at != &agent.rate_limit_5h_resets_at)
        || ((agent.kind == AgentKind::Codex || rate_limit_7d_pct.is_some())
            && rate_limit_7d_pct != &agent.rate_limit_7d_pct)
        || ((agent.kind == AgentKind::Codex || rate_limit_7d_resets_at.is_some())
            && rate_limit_7d_resets_at != &agent.rate_limit_7d_resets_at)
}

fn event_touches_activity(agent: &Agent, ev: &AgentEvent) -> bool {
    match ev {
        AgentEvent::Heartbeat { .. } => false,
        AgentEvent::ToolCompleted { at, .. } => {
            matches!(
                agent.state,
                AgentState::Working | AgentState::WaitingInput | AgentState::WaitingChoice
            ) && !agent.tool_is_late(*at)
        }
        AgentEvent::ToolStarted { at, .. } => {
            agent.state != AgentState::Error && !agent.tool_is_late(*at)
        }
        AgentEvent::Started { .. }
        | AgentEvent::NotificationFired { .. }
        | AgentEvent::SessionEnded { .. }
        | AgentEvent::RateLimited { .. } => true,
        AgentEvent::PromptSubmitted { at, .. } => !agent.turn_already_ended(*at),
        AgentEvent::TurnStopped { at, .. } => !agent.stop_is_late(*at) && !agent.ended_after(*at),
    }
}

/// Apply one event's mutations to a single agent row, returning side
/// effects for the caller to fire after dropping the agents write lock.
///
/// Pulled out of [`Store::apply`] so the state-transition switch isn't
/// buried inside the lock-management dance. Heavier event handlers are
/// further factored into per-variant helpers ([`apply_heartbeat`],
/// [`apply_rate_limited`]) to keep the dispatch table scannable —
/// adding a new variant means adding one match arm here plus an
/// optional helper.
#[allow(clippy::too_many_lines)] // dispatch table — see the doc comment above
fn mutate_for_event(
    agent: &mut Agent,
    ev: &AgentEvent,
    id: &AgentId,
    at: OffsetDateTime,
    duplicate_prompt: bool,
) -> EventEffect {
    let mut prompt_record: Option<PromptRecord> = None;
    // Whether the event itself said what state the row is in, even when
    // that is the state it already had. An ignored or purely informational
    // event does not, and must not claim the row's state as its own.
    let mut asserted = false;
    let mut history_entry: Option<HistoryEntry> = None;
    let prev_state = agent.state;
    let stale_prompt = matches!(ev, AgentEvent::PromptSubmitted { .. })
        && (duplicate_prompt || agent.last_event_at.is_some_and(|last| at < last));
    // A new Codex prompt or tool execution supersedes a prior quota error.
    // Older tend versions inferred that error from utilization alone and then
    // ignored real work indefinitely. Preserve unrelated errors and agents.
    // One from a turn known to be over does not.
    let newer_work = match ev {
        AgentEvent::PromptSubmitted { .. } => {
            let stands = agent.state == AgentState::Error
                && agent.state_source.is_some_and(|source| source.at > at);
            !(stale_prompt || (stands && agent.ended_after(at)))
        }
        AgentEvent::ToolStarted { .. } | AgentEvent::ToolCompleted { success: true, .. } => {
            !agent.tool_is_late(at)
        }
        _ => false,
    };
    if newer_work && agent.lift_codex_quota() && agent.state == AgentState::Error {
        agent.state = if agent.ended_after(at) {
            AgentState::Idle
        } else {
            AgentState::Working
        };
    }
    // A newer rollout record proves Codex resumed despite a missed prompt
    // hook. Ordinary tool hooks still preserve unrelated errors.
    if newer_work
        && agent.kind == AgentKind::Codex
        && agent.state == AgentState::Error
        && at > agent.last_activity_at
        && matches!(ev, AgentEvent::ToolStarted { tool, .. } if tool == "codex rollout activity")
    {
        agent.state = AgentState::Working;
        agent.last_notification = None;
        agent.rate_limit_source = None;
        agent.rate_limit_scope = None;
        agent.rate_limited_until = None;
    }
    let touches_activity = event_touches_activity(agent, ev);

    match ev {
        AgentEvent::Started { .. } => {
            asserted = true;
            agent.state = AgentState::Idle;
            agent.subagents.clear();
            // A new or resumed session has asked nothing yet.
            agent.awaiting_reply = None;
            // Claude also starts a session after compacting it, and an
            // account swap resumes on another account's cache: the old size
            // and age no longer hold.
            agent.end_last_input(at);
            // A fresh session means whatever wall the previous turn ran
            // into has been cleared (or the user is starting over) —
            // drop the active-cap marker so the watch row stops glowing
            // red. Rolling utilization fields stay so the new session
            // can keep counting against the same window.
            agent.rate_limited_until = None;
            agent.rate_limit_scope = None;
            agent.rate_limit_source = None;
        }
        AgentEvent::PromptSubmitted { prompt, .. } => {
            let history_key = agent
                .pane
                .clone()
                .or_else(|| agent.surface.as_ref().map(|s| s.id.clone()));
            if let Some(pane) = history_key {
                history_entry = Some(HistoryEntry::with_cwd(
                    agent.kind,
                    agent.session_id.clone(),
                    pane,
                    agent.cwd.clone(),
                    prompt.clone(),
                    at,
                    agent.model.clone(),
                ));
            }
            // Preserve historical evidence, but a delayed/retried prompt must
            // not undo a later state transition or overwrite a newer prompt.
            if stale_prompt {
                let resumed = !duplicate_prompt && agent.begin_turn_late(prompt, at);
                return EventEffect {
                    prompt_record: None,
                    history_entry,
                    touches_activity: false,
                    asserted: resumed,
                };
            }
            let ended = agent.turn_already_ended(at);
            agent.end_last_input(at);
            agent.pending_command = None;
            agent.last_prompt = Some(prompt.clone());
            agent.last_prompt_at = Some(at);
            if ended {
                // An error of the turn itself stands.
                if agent.state != AgentState::Error
                    || agent.hold_is_over()
                    || agent.state_source.is_some_and(|source| source.at < at)
                {
                    agent.state = AgentState::Idle;
                }
                // Its own answer can ask; one from before it is answered.
                if agent.last_response_at.is_none_or(|last| last < at) {
                    agent.awaiting_reply = None;
                }
            } else {
                asserted = true;
                agent.state = AgentState::Working;
                // The row moved on from an end dated after this prompt, so
                // the turn's own stop counts.
                if let Some(times) = agent.stop_times.as_mut() {
                    times.ended = times.ended.filter(|ended| *ended <= at);
                }
            }
            // A launch's `did not start` note is about that start, which a
            // newer accepted prompt has moved past.
            if agent
                .last_notification
                .as_deref()
                .is_some_and(|note| note.starts_with(crate::worker_startup::LAUNCH_NOTICE))
            {
                agent.last_notification = None;
            }
            prompt_record = Some(PromptRecord {
                id: id.clone(),
                prompt: prompt.clone(),
                at,
                model: agent.model.clone(),
                seq: 0,
                origin: PromptOrigin::Unknown,
            });
        }
        // A call of a turn or session already over starts nothing.
        // A subagent runs on past a newer prompt, though, until that end.
        AgentEvent::ToolStarted { subagent, .. } if agent.tool_is_late(at) => {
            if agent.state != AgentState::Error {
                agent.state = agent.state_of_tool(at);
            }
            if let Some(spec) = subagent.as_ref().filter(|_| !agent.ended_after(at)) {
                agent.record_subagent(spec, at);
            }
        }
        AgentEvent::ToolStarted {
            subagent, command, ..
        } => {
            // Every tool call replaces the pending command, so a command is
            // never remembered past the call that reported it.
            agent.pending_command.clone_from(command);
            // ToolStarted always means "agent is actively doing work" —
            // covers the Idle → Working transition AND the
            // WaitingInput → Working recovery (e.g. Codex resuming
            // after a permission grant). Error stays Error so a
            // legitimate failure isn't silently masked by tool activity
            // — the next Stop or NotificationFired clears it.
            if agent.state != AgentState::Error {
                agent.state = agent.state_of_tool(at);
                asserted = true;
            }
            // A Claude `Task` call carries a subagent spec — record it as an
            // in-flight subagent; the matching `ToolCompleted` retires it.
            if let Some(spec) = subagent {
                agent.record_subagent(spec, at);
            }
        }
        AgentEvent::ToolCompleted { tool, .. } => {
            let late = agent.tool_is_late(at);
            agent.pending_command = None;
            // Tool activity proves the agent isn't waiting on the user
            // any more. Specifically targets these cases:
            //   - Codex grants permission, runs the tool, the
            //     completion fires before any TurnStopped does.
            //   - Claude's `AskUserQuestion` / `ExitPlanMode` (routed
            //     through NotificationFired { NeedsChoice } in the
            //     adapter, landing the row in WaitingChoice) complete;
            //     the user picked an option.
            //   - A free-text Notification prompt cleared.
            // Other states are left alone — Working stays Working,
            // Idle stays Idle (a stray ToolCompleted with no
            // PromptSubmitted before it shouldn't fake activity),
            // Error is preserved.
            // A call that ran beside a question does not answer it.
            let question_open = agent.kind == AgentKind::ClaudeCode
                && tool != crate::adapters::claude::ASK_USER_QUESTION
                && agent
                    .last_notification
                    .as_deref()
                    .is_some_and(crate::adapters::claude::is_question);
            if !question_open
                && matches!(
                    agent.state,
                    AgentState::WaitingInput | AgentState::WaitingChoice
                )
            {
                agent.state = agent.state_of_tool(at);
                asserted = !late;
            }
            // A completed subagent call retires the oldest in-flight one. We
            // match FIFO rather than by id — the hook stream carries no
            // per-call id, and parallel same-type subagents finish close
            // enough in practice.
            // One that arrives late says nothing about a subagent started after it.
            if crate::adapters::claude::is_subagent_tool(tool) {
                let oldest = agent.subagents.iter().position(|sub| sub.started_at <= at);
                if let Some(oldest) = oldest {
                    agent.subagents.remove(oldest);
                }
            }
        }
        AgentEvent::NotificationFired { level, message, .. } => {
            // Claude's own notice of a question it asks, and the note of the
            // launch that met it, name no question; keep the one its tool
            // call already gave, and the choice it waits on.
            let keeps_question = agent.kind == AgentKind::ClaudeCode
                && agent.state == AgentState::WaitingChoice
                && matches!(
                    level,
                    NotificationLevel::NeedsChoice | NotificationLevel::NeedsInput
                )
                && crate::adapters::claude::repeats_question(
                    agent.last_notification.as_deref(),
                    message,
                );
            if !keeps_question {
                agent.last_notification = Some(message.clone());
            }
            match level {
                _ if keeps_question => {}
                NotificationLevel::NeedsInput => agent.state = AgentState::WaitingInput,
                NotificationLevel::NeedsChoice => agent.state = AgentState::WaitingChoice,
                NotificationLevel::Error => agent.state = AgentState::Error,
                NotificationLevel::Info | NotificationLevel::Warning => {}
            }
            asserted = !matches!(level, NotificationLevel::Info | NotificationLevel::Warning);
        }
        AgentEvent::TurnStopped {
            response,
            recap,
            ai_title,
            last_input,
            background,
            idle_confirmed,
            ..
        } => {
            let late = agent.stop_is_late(at);
            // An idle row stays idle, but an older stop must not date it.
            let newest = !agent.ended_after(at);
            // Also when late: the command could be that turn's own, and an
            // approval must never match one that is over.
            agent.pending_command = None;
            // An observer's stop carries none and must not erase the hook's.
            if let Some(input) = last_input {
                agent.record_last_input(*input);
            }
            // Likewise.
            if let Some(work) = background {
                agent.record_background(*work, at);
            }
            // Every response-bearing stop decides the marker afresh: an
            // answer that no longer asks clears an earlier question. A
            // response-less stop says nothing about the text, so it keeps
            // the current marker (cleared below if the row leaves Idle).
            // A late stop, or one older than a prompt known by now, asks
            // nothing any more, and its text gives way to a newer answer.
            let old = late || agent.before_ended_prompt(at);
            if let Some(text) = response
                .as_ref()
                .filter(|_| !old || agent.last_response_at.is_none_or(|last| at > last))
            {
                agent.awaiting_reply = if old {
                    None
                } else {
                    awaiting_reply_after(agent, text, at)
                };
                agent.last_response = Some(text.clone());
                agent.last_response_at = Some(at);
            }
            // Session-summary signals ride along on turn end. Only
            // overwrite on `Some`: a recap is sparse (Claude writes one
            // only when the user returns after being away, and an old one
            // falls out of the transcript tail window), so a turn that
            // surfaced none must not erase the last good recap.
            // One reported late must not replace a newer one either.
            let mut times = agent.stop_times.unwrap_or_default();
            let newer = |held: Option<OffsetDateTime>| held.is_none_or(|held| at >= held);
            if let Some(text) = recap.as_ref().filter(|_| newer(times.recap)) {
                agent.recap = Some(text.clone());
                times.recap = Some(at);
            }
            if let Some(text) = ai_title.as_ref().filter(|_| newer(times.ai_title)) {
                agent.ai_title = Some(text.clone());
                times.ai_title = Some(at);
            }
            agent.stop_times = Some(times);
            // A successful turn (response captured) is empirical proof
            // that the cap isn't blocking right now — clear any active
            // cap, hard or soft, and lift the row out of Error. Without
            // this the recovery path for a hard cap would be a session
            // restart, which `continue` after a transient 429 doesn't
            // produce. `response.is_none()` doesn't qualify: the
            // adapter may simply have failed to read the transcript,
            // including the case where the turn itself was rate-limited.
            if late {
                // The newer turn's state, cap and error stand.
            } else if response.is_some() || (agent.kind == AgentKind::Codex && *idle_confirmed) {
                if agent.kind == AgentKind::Codex {
                    agent.last_notification = None;
                }
                agent.rate_limit_scope = None;
                agent.rate_limited_until = None;
                agent.rate_limit_source = None;
                agent.state = AgentState::Idle;
                asserted = newest;
            } else if matches!(
                agent.state,
                AgentState::WaitingInput | AgentState::WaitingChoice
            ) && !*idle_confirmed
            {
                // Codex can emit `Stop` while a permission request is still
                // sitting in the terminal. A response-less stop is not proof
                // that the user-facing wait cleared; keep the row waiting
                // until a tool event, response, or explicit later state
                // transition says otherwise.
                //
                // EXCEPTION — `idle_confirmed`. A SYNTHETIC detection producer
                // (screen inference / the herdr bridge) sets this flag when it
                // has OBSERVED the pane go idle (the approval prompt is gone
                // from the current screen). That IS proof the wait cleared, so a
                // marked stop falls through to `Idle`. This keys on positive
                // idle evidence, NOT on `is_synthetic`: a markerless
                // response-less stop — a real Codex permission-gap stop, or any
                // other bare synthetic stop — still freezes the waiting row.
            } else if agent.state != AgentState::Error {
                agent.state = AgentState::Idle;
                asserted = newest;
            }
            // Turn boundary: what still runs is a count without names from
            // here on (`background`), and a missed completion must leave no
            // phantom on an idle row. A stop that arrives late says nothing
            // about a subagent started after it.
            agent.subagents.retain(|subagent| subagent.started_at > at);
        }
        AgentEvent::SessionEnded { .. } => {
            asserted = true;
            agent.state = AgentState::Stopped;
            agent.subagents.clear();
        }
        AgentEvent::Heartbeat { .. } => apply_heartbeat(agent, ev),
        AgentEvent::RateLimited { .. } => {
            apply_rate_limited(agent, ev);
            asserted = agent.state == AgentState::Error;
        }
    }

    // Catch-all: any event for a `Starting` agent demonstrates the
    // agent is alive — promote to `Idle` so the row stops painting
    // cyan. `Starting` is the default of `Agent::new()` (and so the
    // initial state of any agent created via `or_insert_with` in
    // `apply`); for events that don't carry an explicit state
    // transition (`Heartbeat`, `ToolCompleted` on a fresh row,
    // `RateLimited` arriving before `Started`) the agent would
    // otherwise stay `Starting` indefinitely. Synthetic discovery
    // placeholders that have *never* received a hook event are still
    // accurately `Starting` — the catch-all only fires once an
    // event lands.
    if agent.state == AgentState::Starting {
        agent.state = AgentState::Idle;
    }

    if prev_state != agent.state {
        agent.state_entered_at = at;
    }

    EventEffect {
        prompt_record,
        history_entry,
        touches_activity,
        asserted: asserted || prev_state != agent.state,
    }
}

/// What applying one event did to a row.
struct EventEffect {
    prompt_record: Option<PromptRecord>,
    history_entry: Option<HistoryEntry>,
    touches_activity: bool,
    /// The event set or confirmed the row's state; only then does its
    /// source become the state's provenance.
    asserted: bool,
}

/// Copy the model/cost/limit fields from a `Heartbeat` onto the agent
/// row. Each field is independently optional — adapters may emit some
/// without others, and absent fields preserve the row's prior value.
///
/// Saturation side effect: when either statusline window's utilization
/// hits 100, mark the agent as currently capped from
/// [`RateLimitSource::Statusline`] (a *soft* cap). The 5-hour window
/// wins the scope label when both are saturated — it's the shorter
/// wall the user is most likely watching. State is intentionally not
/// flipped to `Error` here: the LIMITS column's red ⛔ badge is a
/// stronger visual than crowding the State column too, and Heartbeat
/// changing `state` would break the convention that only discrete
/// lifecycle events drive state transitions.
///
/// Desaturation side effect: when neither window is saturated AND the
/// active cap is soft, clear it. Hard caps (`StopFailure` /
/// `Transcript`) are left intact and only `Started` clears them — a
/// 429-confirmed cap still holds even if Claude Code's percentage
/// reading later drops.
fn apply_heartbeat(agent: &mut Agent, ev: &AgentEvent) {
    let AgentEvent::Heartbeat {
        model,
        context_used_pct,
        cost_usd,
        rate_limit_5h_pct,
        rate_limit_5h_resets_at,
        rate_limit_7d_pct,
        rate_limit_7d_resets_at,
        ..
    } = ev
    else {
        return;
    };
    if let Some(m) = model {
        agent.model = Some(m.clone());
    }
    if let Some(p) = context_used_pct {
        agent.context_used_pct = Some(*p);
    }
    if let Some(c) = cost_usd {
        agent.cost_usd = Some(*c);
    }
    if let Some(p) = rate_limit_5h_pct {
        agent.rate_limit_5h_pct = Some(*p);
    }
    if let Some(t) = rate_limit_5h_resets_at {
        agent.rate_limit_5h_resets_at = Some(*t);
    }
    if let Some(p) = rate_limit_7d_pct {
        agent.rate_limit_7d_pct = Some(*p);
    }
    if let Some(t) = rate_limit_7d_resets_at {
        agent.rate_limit_7d_resets_at = Some(*t);
    }

    // Codex rollout heartbeats contain complete quota snapshots. Clear
    // missing windows too, including a formerly misclassified weekly primary
    // that older tend stored in the five-hour fields.
    // Only an explicit RateLimited event can mark Codex as blocked.
    if agent.kind == AgentKind::Codex {
        agent.rate_limit_5h_pct = *rate_limit_5h_pct;
        agent.rate_limit_5h_resets_at = *rate_limit_5h_resets_at;
        agent.rate_limit_7d_pct = *rate_limit_7d_pct;
        agent.rate_limit_7d_resets_at = *rate_limit_7d_resets_at;
        return;
    }

    let five_hour_saturated = rate_limit_5h_pct.is_some_and(|p| p >= 100.0);
    let seven_day_saturated = rate_limit_7d_pct.is_some_and(|p| p >= 100.0);
    if agent.kind == AgentKind::ClaudeCode
        && agent.rate_limit_scope == Some(RateLimitScope::SevenDay)
        && is_hard_source(agent.rate_limit_source)
    {
        if seven_day_saturated {
            agent.rate_limited_until = agent.rate_limited_until.max(*rate_limit_7d_resets_at);
        }
        return;
    }
    if five_hour_saturated || seven_day_saturated {
        let (scope, until) = if five_hour_saturated {
            (RateLimitScope::FiveHour, *rate_limit_5h_resets_at)
        } else {
            (RateLimitScope::SevenDay, *rate_limit_7d_resets_at)
        };
        // Saturation always picks a specific scope, so a plain assignment
        // can never regress an existing scope here.
        agent.rate_limit_scope = Some(scope);
        if until.is_some() {
            agent.rate_limited_until = until;
        }
        // Don't downgrade a hard cap (StopFailure / Transcript) to the
        // softer Statusline source — `Started` is the one and only
        // signal that should clear those, even if the percentage on
        // this heartbeat happens to confirm them.
        if !is_hard_source(agent.rate_limit_source) {
            agent.rate_limit_source = Some(RateLimitSource::Statusline);
        }
        tracing::debug!(
            source = ?RateLimitSource::Statusline,
            scope = ?scope,
            resets_at = ?until,
            "statusline saturation marked agent as rate-limited",
        );
    } else if agent.rate_limit_source == Some(RateLimitSource::Statusline) {
        // Soft cap auto-clears the moment the percentage drops back
        // below saturation — the only path that prevents a long-running
        // session from glowing red forever after the window rolls over.
        agent.rate_limit_scope = None;
        agent.rate_limited_until = None;
        agent.rate_limit_source = None;
        tracing::debug!("statusline desaturation cleared soft rate-limit cap");
    }
}

/// True for sources that should persist until the next `Started` —
/// `StopFailure` is a confirmed upstream 429, `Transcript` observed Claude
/// Code's own synthetic message, and `CodexRollout` saw codex stamp
/// `rate_limit_reached_type` on disk. All three are stronger evidence than
/// statusline saturation alone, which is just a reading off a local counter.
fn is_hard_source(s: Option<RateLimitSource>) -> bool {
    matches!(
        s,
        Some(
            RateLimitSource::StopFailure
                | RateLimitSource::Transcript
                | RateLimitSource::CodexRollout
        )
    )
}

/// Mark the agent as currently capped. `resets_at = None` means the
/// source (e.g., `StopFailure` 429) didn't carry a reset time — keep
/// any prior value learned from a richer source rather than blanking it.
fn apply_rate_limited(agent: &mut Agent, ev: &AgentEvent) {
    let AgentEvent::RateLimited {
        scope,
        source,
        resets_at,
        message,
        at,
        ..
    } = ev
    else {
        return;
    };
    // Don't let an `Unknown` scope from a coarse source (StopFailure 429)
    // clobber a richer scope already learned from statusline / transcript
    // — that would make the watch badge regress from `5h …` to a bare
    // `rate limited` label.
    let regressing_scope = matches!(scope, RateLimitScope::Unknown)
        && matches!(
            agent.rate_limit_scope,
            Some(RateLimitScope::FiveHour | RateLimitScope::SevenDay)
        );
    if *scope == RateLimitScope::SevenDay
        && agent.rate_limit_scope != Some(RateLimitScope::SevenDay)
    {
        // A previous five-hour deadline cannot authorize a weekly resume.
        agent.rate_limited_until = agent.rate_limit_7d_resets_at.filter(|reset| {
            *reset >= *at && agent.rate_limit_7d_pct.is_some_and(|pct| pct >= 100.0)
        });
    }
    if !regressing_scope {
        agent.rate_limit_scope = Some(*scope);
    }
    // Source precedence: hard signals (StopFailure / Transcript /
    // CodexRollout) must not be downgraded to soft (Statusline) by a later,
    // weaker event.
    let new_is_hard = matches!(
        source,
        RateLimitSource::StopFailure | RateLimitSource::Transcript | RateLimitSource::CodexRollout
    );
    if !is_hard_source(agent.rate_limit_source) || new_is_hard {
        agent.rate_limit_source = Some(*source);
    }
    if *scope == RateLimitScope::SevenDay && agent.kind == AgentKind::ClaudeCode {
        agent.rate_limited_until = agent.rate_limited_until.max(*resets_at);
    } else if resets_at.is_some() {
        agent.rate_limited_until = *resets_at;
    }
    if let Some(m) = message {
        agent.last_notification = Some(m.clone());
    }
    tracing::debug!(
        source = ?source,
        scope = ?scope,
        resets_at = ?resets_at,
        "rate_limited event applied",
    );
    agent.state = AgentState::Error;
}

/// Adopt the hook's pane when the row has none, or when the session has moved
/// (see [`hook_moved_session`]): a multiplexer restart renumbers panes and the
/// agent resumes in a new one, while the old id may already belong to another
/// agent. Keeping it would route this session's identity, wakes and replies
/// there. A moved row drops its endpoint so `refresh_endpoint` re-adopts the
/// hook's.
fn refresh_pane(agent: &mut Agent, id: &AgentId, new_agent: bool) {
    if agent.pane.is_none() {
        agent.pane.clone_from(&id.pane);
    } else if !new_agent && hook_moved_session(agent, id) {
        agent.pane.clone_from(&id.pane);
        agent.tmux_socket = None;
    }
}

/// Whether a hook for a known session reports it in a different pane, from a
/// source trustworthy enough to move it. The hook reads `$TMUX_PANE` inside the
/// agent's own process, except for Codex: its TUIs share one app-server whose
/// hooks inherit the *first* pane's `$TMUX_PANE`, so Codex pane bindings come
/// from `codex_binding` (resume argv, cwd, visible prompt) instead.
fn hook_moved_session(agent: &Agent, id: &AgentId) -> bool {
    id.pane.is_some()
        && agent.pane != id.pane
        && !is_synthetic(&id.session_id)
        && id.kind != AgentKind::Codex
        && agent.kind != AgentKind::Codex
}

/// The newest deterministic observation of `row`'s state, the watermark
/// the precedence rule holds daemon observations to. Rows from older
/// snapshots have no recorded watermark; a real session's row then counts
/// as deterministically described at its last activity (or at its own
/// deterministic stamp, if later), and a synthetic placeholder only at its
/// own deterministic stamp.
pub(crate) fn deterministic_watermark(row: &Agent) -> Option<OffsetDateTime> {
    let real = !is_synthetic(&row.session_id);
    match row.state_source {
        Some(StateProvenance {
            deterministic_at: Some(at),
            ..
        }) => Some(at),
        // A #480 row: its lineage was not recorded, and a real session may
        // have been hook- or rollout-described before a heuristic refined it.
        // Hold it, conservatively, to its last activity.
        Some(provenance) => {
            let own = provenance
                .source
                .is_deterministic()
                .then_some(provenance.at);
            if real {
                Some(own.map_or(row.last_activity_at, |own| own.max(row.last_activity_at)))
            } else {
                own
            }
        }
        None => real.then_some(row.last_activity_at),
    }
}

/// `row`'s provenance once `source` sets its state at `at`, carrying the
/// row's deterministic watermark (including one inferred for an older
/// snapshot's row) across a heuristic stamp.
fn advance_state(row: &Agent, source: StateSource, at: OffsetDateTime) -> StateProvenance {
    let carried = deterministic_watermark(row);
    StateProvenance {
        source,
        at,
        deterministic_at: if source.is_deterministic() {
            Some(carried.map_or(at, |carried| carried.max(at)))
        } else {
            carried
        },
    }
}

/// How an event is admitted to the registry.
#[derive(Debug, Clone, Copy)]
enum Admission {
    /// An ingested hook event: the authority, applied as it arrives.
    Ingested,
    /// A daemon observation, held to `provenance::admit`.
    Rule,
    /// A deterministic repair of a row still exactly as it was read.
    RepairIfUnchanged { last_activity_at: OffsetDateTime },
    /// A daemon observation made from an earlier read of a row: held to
    /// `provenance::admit`, and only while that row still exists in one of
    /// these states, so stale work cannot recreate a forgotten row.
    ExistingIn(&'static [AgentState]),
}

/// What a `Started` for a synthetic id means for the row already under it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PlaceholderStart {
    /// The row is that same agent, still running, or no placeholder at all
    /// (a task may carry any name): leave it.
    Keeps,
    /// The row is about another agent, which left.
    Replaces,
    /// Keep the row, which only its screen had named, and give it the kind of
    /// the process found there.
    Names,
    /// Mint or revive as any start does.
    Starts,
}

/// Judge a placeholder `Started`. Process discovery announces what runs in a
/// pane, not a session's state: resetting the live row of the same agent to
/// `Idle` would hide a question or a running turn until the screen detector's
/// next tick. A row of another agent is minted again; kept, it would hold that
/// agent's question, and its kind would make discovery announce this one on
/// every pass.
fn placeholder_start(agents: &HashMap<String, Agent>, id: &AgentId) -> PlaceholderStart {
    if !is_synthetic(&id.session_id) {
        return PlaceholderStart::Starts;
    }
    let same_pane = |row: &Agent| {
        id.pane
            .as_deref()
            .is_some_and(|pane| same_pane_identity(row, pane, id.tmux_socket.as_deref()))
    };
    match agents.get(&id.session_id) {
        None => PlaceholderStart::Starts,
        Some(row) if row.kind == AgentKind::Task || !same_pane(row) => PlaceholderStart::Keeps,
        Some(row) if !crate::discovery::row_is_agent(row, id.kind) => PlaceholderStart::Replaces,
        Some(row) if row.state == AgentState::Stopped => PlaceholderStart::Starts,
        Some(row) if row.kind != id.kind => PlaceholderStart::Names,
        Some(_) => PlaceholderStart::Keeps,
    }
}

/// Reconcile pane occupants for an incoming `Started` event.
///
/// Returns `false` when the event should be dropped (re-running `tend sync`
/// against a pane that's already represented by a live session).
/// Otherwise the map has been updated to make room for the new agent:
///
/// * Synthetic placeholders are rejected only when a *live* session
///   (real or synthetic, non-`Stopped`) already owns the pane. A
///   `Stopped` predecessor does **not** block the synthetic — that's
///   the exact "user restarted claude in the same pane" case `tend
///   sync` is meant to recover from. The stale `Stopped` record is
///   evicted so the pane carries a single entry. When a real hook
///   later fires for the new session, the real Started event wins via
///   the branch below.
/// * Real `Started` events drop any synthetic placeholders for the same
///   pane outright, since the real session is now authoritative.
/// * Other active sessions sharing the pane are flipped to `Stopped` (the
///   user launched a fresh agent in the same pane and the previous session
///   never emitted `SessionEnd`). Stopped predecessors that aren't
///   evicted above are left alone here; the periodic reconciler
///   collapses them later.
fn reconcile_pane_for_started(
    agents: &mut HashMap<String, Agent>,
    incoming_session: &str,
    pane: &str,
    tmux_socket: Option<&str>,
    at: OffsetDateTime,
    source: StateSource,
) -> bool {
    if is_synthetic(incoming_session) {
        let live_owner_exists = agents.values().any(|a| {
            a.session_id != incoming_session
                && same_pane_identity(a, pane, tmux_socket)
                && a.state != AgentState::Stopped
        });
        if live_owner_exists {
            return false;
        }
        // Evict the stale Stopped predecessor(s) — keeping them would
        // leave two rows for the same pane (one Stopped real, one
        // synthetic-Idle) and surface the older "stopped" timestamp in
        // `tend status` even though the pane is alive again.
        agents.retain(|_, a| {
            !(same_pane_identity(a, pane, tmux_socket)
                && a.session_id != incoming_session
                && a.state == AgentState::Stopped)
        });
    } else {
        // Real Started — drop synthetic placeholders for this pane outright.
        agents.retain(|_, a| {
            !(same_pane_identity(a, pane, tmux_socket) && is_synthetic(&a.session_id))
        });
    }

    for other in agents.values_mut() {
        if other.session_id != incoming_session
            && same_pane_identity(other, pane, tmux_socket)
            && other.state != AgentState::Stopped
        {
            other.state = AgentState::Stopped;
            other.state_source = Some(advance_state(other, source, at));
            other.last_activity_at = at;
        }
    }
    true
}

/// Keep an agent row's endpoint in step with the hook that reports it.
///
/// tmux scan rows carry short socket names; rmux needs the native full
/// endpoint for `rmux -S`. Normalize according to the pane's namespace rather
/// than treating every host endpoint as tmux. A row with no endpoint adopts
/// the incoming one. A row whose endpoint disagrees with a hook naming the
/// *same* pane is re-attributed: the hook reads `$TMUX` from inside the pane,
/// so it is the authority on which server owns it, and a row stamped with the
/// wrong endpoint (older hook binaries recorded a `%N` pane inside a cmux tab
/// with the cmux socket) would otherwise never match a pane scan and stay
/// invisible to collaboration until the agent restarted. A socket-less event
/// never clears an endpoint, and a respelling of the same endpoint is not a
/// change.
fn refresh_endpoint(agent: &mut Agent, id: &AgentId) {
    let incoming = id
        .tmux_socket
        .as_deref()
        .map(|endpoint| crate::backend::pane_endpoint_identity(id.pane.as_deref(), endpoint));
    match (agent.tmux_socket.as_deref(), incoming) {
        (None, socket) => agent.tmux_socket = socket,
        (Some(current), Some(incoming))
            if agent.pane.is_some()
                && agent.pane == id.pane
                && !crate::backend::pane_endpoints_match(
                    id.pane.as_deref(),
                    current,
                    &incoming,
                ) =>
        {
            agent.tmux_socket = Some(incoming);
        }
        _ => {}
    }
}

/// Replace the pid-tracked placeholder created for a tend-owned PTY once the
/// real agent runtime claims that same execution surface.
fn remove_surface_task_placeholder(agents: &mut HashMap<String, Agent>, id: &AgentId) {
    if id.kind == AgentKind::Task {
        return;
    }
    let Some(surface) = id.surface.as_ref() else {
        return;
    };
    agents.retain(|_, agent| {
        !(agent.kind == AgentKind::Task && agent.surface.as_ref() == Some(surface))
    });
}

impl Store {
    /// E1 for a `SessionEnded` hook; E2 for a `Started` hook in a pane that
    /// another session was bound to. The predecessor is still unchanged in
    /// `agents` here.
    fn record_subject_facts(
        &self,
        agents: &HashMap<String, Agent>,
        ev: &AgentEvent,
        id: &crate::event::AgentId,
    ) {
        use crate::subject_evidence::{FactKind, SubjectFact};
        let now = OffsetDateTime::now_utc();
        match ev {
            AgentEvent::SessionEnded { .. } => {
                let row = agents.get(&id.session_id);
                let pane = id.pane.as_deref().or(row.and_then(|r| r.pane.as_deref()));
                let endpoint = row
                    .and_then(|r| r.tmux_socket.as_deref())
                    .or(id.tmux_socket.as_deref());
                let incarnation = self
                    .subject
                    .binding(&id.session_id)
                    .and_then(|binding| binding.incarnation);
                self.subject.record(SubjectFact::new(
                    FactKind::Ended,
                    &id.session_id,
                    pane,
                    endpoint,
                    incarnation,
                    now,
                ));
            }
            AgentEvent::Started { .. } => {
                let Some(pane) = id.pane.as_deref() else {
                    return;
                };
                for predecessor in agents.values().filter(|agent| {
                    agent.session_id != id.session_id
                        && !is_synthetic(&agent.session_id)
                        && same_pane_identity(agent, pane, id.tmux_socket.as_deref())
                }) {
                    let binding = self
                        .subject
                        .binding(&predecessor.session_id)
                        .filter(|binding| binding.pane == pane);
                    let mut fact = SubjectFact::new(
                        FactKind::Replaced,
                        &predecessor.session_id,
                        Some(pane),
                        binding
                            .as_ref()
                            .map(|binding| binding.endpoint.as_str())
                            .or(predecessor.tmux_socket.as_deref()),
                        binding.as_ref().and_then(|binding| binding.incarnation),
                        now,
                    );
                    fact.replaced_by = Some(id.session_id.clone());
                    // Whether the server is still the one the predecessor
                    // was bound on is settled by the first scan after this
                    // hook, never by an older one.
                    self.subject.record_unverified(fact);
                }
                // A fresh start binds anew; the next scan stamps it.
                self.subject.forget_binding(&id.session_id);
            }
            _ => {}
        }
    }

    pub fn shared() -> SharedStore {
        Arc::new(Self::default())
    }

    /// Subscribe to in-process state transitions.
    ///
    /// Returns a fresh receiver; each subscriber has an independent cursor.
    /// Callers should handle `broadcast::error::RecvError::Lagged` by
    /// resyncing from `snapshot()` rather than treating it as fatal.
    pub fn subscribe(&self) -> broadcast::Receiver<Transition> {
        self.transitions.subscribe()
    }

    /// Subscribe to registry invalidations. Bursts occupy one pending slot.
    pub fn subscribe_changes(&self) -> watch::Receiver<()> {
        self.changes.subscribe()
    }

    /// Subscribe to in-process prompt events.
    ///
    /// One [`PromptRecord`] is broadcast per `PromptSubmitted` event the
    /// store accepts as fresh; stale/retried prompts are excluded. Independent
    /// of the state-transition channel so sinks see prompts that don't change
    /// the agent's state field. Same `Lagged` semantics as
    /// [`Self::subscribe`].
    pub fn subscribe_prompts(&self) -> broadcast::Receiver<PromptRecord> {
        self.prompts.subscribe()
    }

    /// The number of the last prompt hook accepted, live: a record whose
    /// `seq` is above a value read from it came after that read.
    #[must_use]
    /// Registers a prompt tend is about to type into `pane`, so the hook
    /// that reports it is stamped with `origin`. Bound to the one agent
    /// session tend tracks on that pane and endpoint; with none or several,
    /// nothing is registered (None) and the prompt stays of unknown origin.
    /// Register before typing; call [`Self::forget_expected_prompt`] with
    /// the token when typing failed. Each registration matches one prompt at
    /// most: from that session, with that exact text, reported no earlier
    /// than the registration, within a minute.
    pub async fn expect_prompt(
        &self,
        pane: &str,
        socket: Option<&str>,
        text: &str,
        origin: PromptOrigin,
    ) -> Option<u64> {
        let candidates: Vec<String> = self
            .agents
            .read()
            .await
            .values()
            .filter(|agent| {
                agent.pane.as_deref() == Some(pane)
                    && crate::prompt_delivery::same_endpoint(
                        Some(pane),
                        agent.tmux_socket.as_deref(),
                        socket,
                    )
            })
            .map(|agent| agent.session_id.clone())
            .collect();
        let [session] = candidates.as_slice() else {
            return None;
        };
        let token = self
            .expected_prompt_token
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst)
            + 1;
        let mut expected = self.expected_prompts.lock().unwrap();
        let now = OffsetDateTime::now_utc();
        expected.retain(|entry| entry.until > now);
        expected.push(ExpectedPrompt {
            token,
            session: session.clone(),
            pane: pane.to_string(),
            socket: socket.map(str::to_string),
            text: text.to_string(),
            origin,
            registered_at: now,
            until: now + EXPECTED_PROMPT_TTL,
        });
        Some(token)
    }

    /// Whether a prompt hook consumed the registration `token` named: the
    /// store matched it to that very prompt. An expired or forgotten
    /// registration was not consumed. Read-only; the last 256 are kept.
    #[must_use]
    pub fn expected_prompt_consumed(&self, token: u64) -> bool {
        self.consumed_prompts.lock().unwrap().contains(&token)
    }

    /// Drops the registration `token` named, after typing failed.
    pub fn forget_expected_prompt(&self, token: u64) {
        self.expected_prompts
            .lock()
            .unwrap()
            .retain(|entry| entry.token != token);
    }

    /// The origin of a prompt `agent` just reported at `at`: the oldest live
    /// registration for this session, pane, endpoint and exact text, made no
    /// later than the
    /// hook's own time, consumed; else unknown. A hook stamped before the
    /// registration is an older prompt and never takes it.
    pub(crate) fn take_expected_prompt(
        &self,
        agent: &Agent,
        prompt: &str,
        at: OffsetDateTime,
    ) -> PromptOrigin {
        let mut expected = self.expected_prompts.lock().unwrap();
        let now = OffsetDateTime::now_utc();
        expected.retain(|entry| entry.until > now);
        let found = expected.iter().position(|entry| {
            entry.session == agent.session_id
                && agent.pane.as_deref() == Some(entry.pane.as_str())
                && crate::prompt_delivery::reports_prompt(agent.kind, prompt, &entry.text)
                && at >= entry.registered_at
                && crate::prompt_delivery::same_endpoint(
                    Some(&entry.pane),
                    agent.tmux_socket.as_deref(),
                    entry.socket.as_deref(),
                )
        });
        found.map_or(PromptOrigin::Unknown, |index| {
            let entry = expected.remove(index);
            let mut consumed = self.consumed_prompts.lock().unwrap();
            consumed.push_back(entry.token);
            while consumed.len() > 256 {
                consumed.pop_front();
            }
            entry.origin
        })
    }

    pub fn prompt_sequence(&self) -> Arc<std::sync::atomic::AtomicU64> {
        Arc::clone(&self.prompt_seq)
    }

    pub async fn begin_ask_execution(
        &self,
        run: &str,
        kind: AgentKind,
        cwd: &str,
        resume: Option<&str>,
    ) {
        self.ask_executions.lock().unwrap().insert(
            run.into(),
            AskExecutionScope {
                kind,
                cwd: cwd.into(),
                session: resume.map(str::to_owned),
            },
        );
        if let Some(session) = resume {
            self.mark_ask_owned(session, run, kind, cwd).await;
        }
        self.changes.send_replace(());
    }

    pub async fn mark_ask_owned(&self, session: &str, run: &str, kind: AgentKind, cwd: &str) {
        // Keep the unknown-session gate in place until the row is tagged.
        let mut agents = self.agents.write().await;
        let row = agents.entry(session.into()).or_insert_with(|| {
            let now = OffsetDateTime::now_utc();
            let mut row = Agent::new(kind, session.into(), None, None, Some(cwd.into()), now);
            // tend is starting this Ask run itself.
            row.state_source = Some(advance_state(&row, StateSource::Control, now));
            row
        });
        // A conversation may have been opened interactively since the last
        // Ask turn. Headless reuse must preserve its trusted live binding.
        let interactive = row.ask_origin.is_none() && (row.pane.is_some() || row.surface.is_some());
        if !interactive {
            row.ask_origin = Some(AskOrigin {
                execution_id: run.into(),
                awaiting_interactive_binding: false,
            });
            row.pane = None;
            row.surface = None;
            row.tmux_socket = None;
            row.tmux_session = None;
        }
        drop(agents);
        if let Some(scope) = self.ask_executions.lock().unwrap().get_mut(run) {
            scope.session = Some(session.into());
        }
        self.dirty.notify_one();
        self.changes.send_replace(());
    }

    pub async fn end_ask_execution(&self, run: &str) {
        // Retire the owned child, including one that never emitted hooks.
        let mut agents = self.agents.write().await;
        for row in agents.values_mut().filter(|row| {
            row.ask_origin
                .as_ref()
                .is_some_and(|o| o.execution_id == run)
        }) {
            row.state = AgentState::Stopped;
            row.state_source = Some(advance_state(
                row,
                StateSource::Control,
                OffsetDateTime::now_utc(),
            ));
            row.state_entered_at = OffsetDateTime::now_utc();
        }
        drop(agents);
        self.ask_executions.lock().unwrap().remove(run);
        self.dirty.notify_one();
        self.changes.send_replace(());
    }

    fn ask_is_active(&self, row: &Agent) -> bool {
        self.ask_executions
            .lock()
            .unwrap()
            .iter()
            .any(|(run, scope)| {
                row.ask_origin
                    .as_ref()
                    .is_some_and(|origin| &origin.execution_id == run)
                    || scope.session.as_deref() == Some(&row.session_id)
            })
    }

    fn ask_session_pending(&self, row: &Agent) -> bool {
        row.pane.is_none()
            && row.surface.is_none()
            && row.pid.is_none()
            && self.ask_executions.lock().unwrap().values().any(|scope| {
                scope.session.is_none()
                    && scope.kind == row.kind
                    && row.cwd.as_deref() == Some(scope.cwd.as_str())
            })
    }

    pub async fn apply(&self, ev: &AgentEvent) {
        self.apply_with_ask(ev, None).await;
    }

    /// Apply a daemon observation (screen, rollout, host report, …) without
    /// advancing adapter time. `source` names the kind of signal it is.
    pub async fn apply_observed(&self, ev: &AgentEvent, source: StateSource) {
        self.apply_event(ev, None, false, source, Admission::Rule)
            .await;
    }

    /// [`Self::apply_observed`] for an observation made from an earlier read
    /// of the row: a no-op unless the row still exists in one of `states`
    /// when the event is applied (checked under the registry's write lock).
    pub async fn apply_observed_if_in(
        &self,
        ev: &AgentEvent,
        source: StateSource,
        states: &'static [AgentState],
    ) {
        self.apply_event(ev, None, false, source, Admission::ExistingIn(states))
            .await;
    }

    /// Apply a deterministic repair stamped at the row's own last activity,
    /// only if the row still has that last activity and is in `Error`. The
    /// check runs under the registry's write lock together with the apply,
    /// so a hook landing in between makes the repair a no-op instead of
    /// being overwritten by it.
    pub async fn apply_observed_repair_if_unchanged(
        &self,
        ev: &AgentEvent,
        source: StateSource,
        last_activity_at: OffsetDateTime,
    ) {
        debug_assert!(source.is_deterministic());
        self.apply_event(
            ev,
            None,
            false,
            source,
            Admission::RepairIfUnchanged { last_activity_at },
        )
        .await;
    }

    /// Apply an ingested adapter event. A real session's event is a hook; a
    /// `synthetic-*` row is only ever minted by process discovery.
    pub async fn apply_with_ask(&self, ev: &AgentEvent, ask_entry: Option<&str>) {
        let source = if is_synthetic(&ev.id().session_id) {
            StateSource::ProcessName
        } else {
            StateSource::Hook
        };
        self.apply_event(ev, ask_entry, true, source, Admission::Ingested)
            .await;
    }

    #[allow(clippy::too_many_lines)] // one event transaction, with provenance checked before pane reconciliation
    #[tracing::instrument(level = "debug", skip(self, ev), fields(event_type))]
    async fn apply_event(
        &self,
        ev: &AgentEvent,
        ask_entry: Option<&str>,
        ingested: bool,
        source: StateSource,
        admission: Admission,
    ) {
        let mut sanitized;
        let ev = if ask_entry.is_some() {
            sanitized = ev.clone();
            sanitized.id_mut().pane = None;
            sanitized.id_mut().surface = None;
            &sanitized
        } else {
            ev
        };
        // Wall-clock start of the apply, used for the elapsed-time
        // emit at the bottom. Cheap monotonic clock read; no syscall on
        // Linux, just a `vDSO` call.
        let t = Instant::now();
        // Bump the events-received counter as early as possible so a
        // panic mid-apply still reflects in the metric. Lock-free atomic
        // add — invisible on the hot path.
        self.metrics.record_event();
        let mut agents = self.agents.write().await;
        let id = ev.id();
        if agents.get(&id.session_id).is_some_and(|row| {
            row.ask_origin.is_none()
                && (row.pane.is_some() || row.surface.is_some())
                && (ask_entry.is_some()
                    || (id.pane.is_none() && id.surface.is_none() && self.ask_is_active(row)))
        }) {
            return;
        }
        // Shared provider servers may deliver trailing hooks after their
        // headless child has exited. They cannot resurrect that child.
        if agents.get(&id.session_id).is_some_and(|row| {
            row.ask_origin.is_some()
                && row.state == AgentState::Stopped
                && !self.ask_is_active(row)
                && id.pane.is_none()
                && id.surface.is_none()
                && !matches!(ev, AgentEvent::PromptSubmitted { .. })
        }) {
            return;
        }
        let at = ev.at();
        // One precedence rule for every daemon observation of state (see
        // `provenance::admit`). Ingested hook events are the authority it
        // protects and are not filtered; a heartbeat carries no state, only
        // telemetry, and is never held back by it.
        let row = agents.get(&id.session_id);
        let verdict = match (admission, row) {
            // A repair whose row has since been forgotten must not recreate it.
            (Admission::RepairIfUnchanged { .. } | Admission::ExistingIn(_), None) => {
                Err(crate::provenance::Refusal::Superseded)
            }
            (Admission::ExistingIn(states), Some(row)) if !states.contains(&row.state) => {
                Err(crate::provenance::Refusal::Superseded)
            }
            (_, None) | (Admission::Ingested, _) => Ok(()),
            (_, Some(_)) if matches!(ev, AgentEvent::Heartbeat { .. }) => Ok(()),
            (Admission::Rule | Admission::ExistingIn(_), Some(row)) => crate::provenance::admit(
                deterministic_watermark(row),
                source,
                at,
                matches!(ev, AgentEvent::SessionEnded { .. }),
            ),
            (Admission::RepairIfUnchanged { last_activity_at }, Some(row)) => {
                if row.state == AgentState::Error && row.last_activity_at == last_activity_at {
                    Ok(())
                } else {
                    Err(crate::provenance::Refusal::Superseded)
                }
            }
        };
        if let Err(refusal) = verdict {
            tracing::debug!(
                session = %id.session_id,
                ?refusal,
                incoming = %source,
                incoming_at = %at,
                current = ?row.and_then(|row| row.state_source),
                "observation refused by state precedence"
            );
            return;
        }
        // Tag the span with a stable string identifier for the variant
        // so trace consumers can group without leaking large fields
        // (prompts, response bodies). `tracing::Span::current` is cheap
        // when the span is disabled because the macro short-circuits.
        let event_type = match ev {
            AgentEvent::Started { .. } => "started",
            AgentEvent::PromptSubmitted { .. } => "prompt_submitted",
            AgentEvent::ToolStarted { .. } => "tool_started",
            AgentEvent::ToolCompleted { .. } => "tool_completed",
            AgentEvent::NotificationFired { .. } => "notification_fired",
            AgentEvent::TurnStopped { .. } => "turn_stopped",
            AgentEvent::SessionEnded { .. } => "session_ended",
            AgentEvent::Heartbeat { .. } => "heartbeat",
            AgentEvent::RateLimited { .. } => "rate_limited",
        };
        tracing::Span::current().record("event_type", event_type);

        // Evidence a question's subject check may count later, recorded
        // only from a real provider hook and before this event changes any
        // row (`subject_evidence.rs`).
        if ingested && source == StateSource::Hook && !is_synthetic(&id.session_id) {
            self.record_subject_facts(&agents, ev, id);
        }

        // A tend-owned PTY is surfaced immediately as a pid-tracked Task so
        // users can attach/control it before an agent's first hook. The hook's
        // runtime session id is deliberately different from the PTY id, so a
        // plain session-id upsert would leave duplicate Task + Agent rows.
        // Surface identity is the shared execution binding: once a real agent
        // claims it, remove only the temporary Task placeholder.
        remove_surface_task_placeholder(&mut agents, id);

        if let Some(pane) = id.pane.as_deref() {
            if matches!(ev, AgentEvent::Started { .. }) {
                let start = placeholder_start(&agents, id);
                if start == PlaceholderStart::Keeps {
                    return;
                }
                if start == PlaceholderStart::Names {
                    if let Some(row) = agents.get_mut(&id.session_id) {
                        row.kind = id.kind;
                    }
                    drop(agents);
                    self.dirty.notify_one();
                    self.changes.send_replace(());
                    return;
                }
                if !reconcile_pane_for_started(
                    &mut agents,
                    &id.session_id,
                    pane,
                    id.tmux_socket.as_deref(),
                    at,
                    source,
                ) {
                    return;
                }
                if start == PlaceholderStart::Replaces {
                    agents.remove(&id.session_id);
                }
            } else if !is_synthetic(&id.session_id) {
                // A session may have started paneless when the agent hook
                // subprocess did not inherit TMUX_PANE. If a later prompt or
                // tool event recovers the pane through process ancestry, that
                // event is authoritative too: remove discovery's idle
                // placeholder immediately instead of keeping a duplicate
                // synthetic row until the next SessionStart.
                agents.retain(|_, agent| {
                    !(same_pane_identity(agent, pane, id.tmux_socket.as_deref())
                        && is_synthetic(&agent.session_id))
                });
            }
        }

        let new_agent = !agents.contains_key(&id.session_id);
        let agent = agents.entry(id.session_id.clone()).or_insert_with(|| {
            Agent::new(
                id.kind,
                id.session_id.clone(),
                id.surface.clone(),
                id.pane.clone(),
                id.cwd.clone(),
                at,
            )
        });

        if let Some(run) = ask_entry {
            agent.ask_origin = Some(AskOrigin {
                execution_id: run.into(),
                awaiting_interactive_binding: false,
            });
        }
        if ask_entry.is_none() && agent.ask_origin.is_some() && !self.ask_is_active(agent) {
            if id.pane.is_some() || id.surface.is_some() {
                agent.ask_origin = None;
            } else if let AgentEvent::PromptSubmitted { prompt, .. } = ev {
                if agent.last_prompt.as_deref() != Some(prompt.as_str()) {
                    agent
                        .ask_origin
                        .as_mut()
                        .unwrap()
                        .awaiting_interactive_binding = true;
                }
            }
        }
        // Keep identity fields fresh — adapters may re-send with more info.
        refresh_pane(agent, id, new_agent);
        refresh_endpoint(agent, id);
        if agent.surface.is_none() {
            agent.surface.clone_from(&id.surface);
        } else if let (Some(existing), Some(incoming)) = (&mut agent.surface, &id.surface) {
            if existing.kind == incoming.kind
                && existing.id == incoming.id
                && existing.workspace.is_none()
            {
                existing.workspace.clone_from(&incoming.workspace);
            }
        }
        if agent.ask_origin.is_some() {
            agent.pane = None;
            agent.surface = None;
            agent.tmux_socket = None;
            agent.tmux_session = None;
        }
        if agent.cwd.is_none() {
            agent.cwd.clone_from(&id.cwd);
        }
        let metrics_changed = heartbeat_changes_metrics(agent, ev);
        let prev_state = agent.state;
        let prev_question = agent.awaiting_reply().map(|marker| marker.question.clone());
        let prev_prompt_at = agent.last_prompt_at;
        let duplicate_prompt = if let AgentEvent::PromptSubmitted { prompt, .. } = ev {
            !self.history.claim_live_prompt(&id.session_id, at, prompt)
        } else {
            false
        };
        let EventEffect {
            mut prompt_record,
            history_entry,
            touches_activity,
            asserted,
        } = mutate_for_event(agent, ev, id, at, duplicate_prompt);
        // The end of a turn or session, as the agent itself told it. The
        // daemon's own guess carries its clock and is no proof.
        let ends = match ev {
            // A turn that failed shows its error past its end.
            AgentEvent::TurnStopped { .. } => {
                matches!(agent.state, AgentState::Idle | AgentState::Error)
            }
            AgentEvent::SessionEnded { .. } => true,
            _ => false,
        };
        // Kept even when empty: a row without them is from an older version.
        let times = agent.stop_times.get_or_insert_default();
        if ends && reported(source) {
            times.ended = times.ended.max(Some(at));
        }
        // Only an event that set or confirmed the state owns it: an Info
        // notification, a stale prompt or an ignored tool call does not.
        if asserted {
            agent.state_source = Some(advance_state(agent, source, at));
        }
        if ingested {
            agent.last_event_at = Some(agent.last_event_at.map_or(at, |last| last.max(at)));
            // An event is the agent speaking: tend vouches for it again.
            agent.working_unverified_since = None;
        }
        if let Some(record) = prompt_record.as_mut() {
            // Stamped as the prompt is recorded, under the registry's guard:
            // a delivery can only describe the prompt that consumed it.
            let origin = self.take_expected_prompt(agent, &record.prompt, at);
            record.origin = origin;
            let kept_back = agent.last_prompt_origin.is_some_and(asked_by_agent)
                || agent
                    .stop_times
                    .is_some_and(|times| times.agent_prompt.is_some());
            agent.last_prompt_origin = Some(origin);
            // Its turn can have ended already: what it asked was the peer's,
            // or is the person's after all.
            if asked_by_agent(origin) {
                agent.awaiting_reply = None;
            } else if kept_back {
                // A provider's record can tell its end first, and says nothing
                // of the prompts still missing.
                if agent.ended_at().max(agent.last_response_at) >= Some(at) {
                    let times = agent.stop_times.get_or_insert_default();
                    times.person_prompt = times.person_prompt.max(Some(at));
                }
                agent.give_question_back(at);
            }
        } else if let AgentEvent::PromptSubmitted { prompt, .. } = ev {
            if agent.last_prompt_at != prev_prompt_at {
                // A late prompt that still began its turn.
                let origin = self.take_expected_prompt(agent, prompt, at);
                agent.last_prompt_origin = Some(origin);
                if !asked_by_agent(origin) {
                    let times = agent.stop_times.get_or_insert_default();
                    times.person_prompt = times.person_prompt.max(Some(at));
                }
            } else if !duplicate_prompt && agent.follows_held_prompt(at) {
                // Its turn is over: it answered an older question, and says
                // whose a newer one is, held now or still to come.
                if agent.last_response_at.is_some_and(|last| last < at) {
                    agent.awaiting_reply = None;
                }
                let by_agent = asked_by_agent(self.take_expected_prompt(agent, prompt, at));
                let answered = agent.last_response_at.unwrap_or(at);
                let kept_back = agent.answers_agent(answered);
                let times = agent.stop_times.get_or_insert_default();
                if by_agent {
                    times.agent_prompt = times.agent_prompt.max(Some(at));
                    if agent.answers_agent(answered) {
                        agent.awaiting_reply = None;
                    }
                } else {
                    times.person_prompt = times.person_prompt.max(Some(at));
                    if kept_back {
                        agent.give_question_back(at);
                    }
                }
            }
        }
        // Unobserved one-shot CLI executions still carry the hook marker.
        if agent.ask_origin.is_some()
            && !self.ask_is_active(agent)
            && matches!(ev, AgentEvent::TurnStopped { .. })
            && !agent.stop_is_late(at)
        {
            agent.state = AgentState::Stopped;
            agent.state_entered_at = at;
            agent.state_source = Some(advance_state(agent, source, at));
        }
        if touches_activity {
            // A stop that arrives after newer work must not make it look old.
            agent.last_activity_at = if matches!(ev, AgentEvent::TurnStopped { .. }) {
                agent.last_activity_at.max(at)
            } else {
                at
            };
        }
        // Only an idle row asks: whatever moved it on (a prompt, a tool, an
        // error, the overrides above) retires the question.
        if agent.state != AgentState::Idle {
            agent.awaiting_reply = None;
        }
        // A question asked or retired on a row that stays Idle (a Codex
        // rollout answer arriving after the stop, a second idle turn)
        // changes no state, but stream clients and the notifier must see it:
        // broadcast it as Idle → Idle.
        let new_question = agent.state == prev_state
            && prev_question.as_deref()
                != agent
                    .awaiting_reply()
                    .map(|marker| marker.question.as_str());

        let stopped_launch = (agent.state == AgentState::Stopped).then(|| id.session_id.clone());
        let visible_change = new_agent
            || metrics_changed
            || touches_activity
            // It can still bring the last answer or what was left running.
            || matches!(ev, AgentEvent::TurnStopped { .. })
            || agent.last_prompt_at != prev_prompt_at
            || agent.state != prev_state
            || new_question;
        if agent.state != prev_state || new_question {
            // Wrap the post-transition snapshot in an `Arc` exactly once
            // here; the broadcast channel then bumps the refcount per
            // subscriber instead of memcpy-ing the whole `Agent` (which
            // can hold up to ~8 KB of `String` data on a busy session).
            let transition = Transition {
                from: prev_state,
                to: agent.state,
                agent: Arc::new(agent.clone()),
            };
            // `send` errors only when there are zero subscribers — that's
            // the common case (notifier disabled) and not worth logging.
            let _ = self.transitions.send(transition);
        }

        if let Some(mut record) = prompt_record {
            // Numbered as accepted, under the registry's guard, before any
            // receiver can see it.
            record.seq = self
                .prompt_seq
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst)
                + 1;
            // Same "errors only when no subscribers" semantics as the
            // transitions channel — sinks are opt-in, so a no-subscriber
            // state is the steady-state default.
            let _ = self.prompts.send(record);
        }

        // Drop the agents write guard before touching history so the two
        // locks are never held in nested order — keeps the lock-acquisition
        // graph linear and the deadlock surface zero.
        drop(agents);
        if let Some(session) = stopped_launch {
            self.launch_identities.lock().unwrap().remove(&session);
        }
        if let Some(entry) = history_entry {
            self.history.append(entry).await;
        }

        // Wake the snapshotter (if any). Lock-free atomic; no I/O on the
        // hot path — disk write happens off-path after the writer's
        // debounce window. Saturates to 1 pending wakeup so a burst of
        // events coalesces into one disk write.
        self.dirty.notify_one();
        if visible_change {
            self.changes.send_replace(());
        }

        // Emit a structured per-apply timing line. `debug!` is filtered
        // out by the default subscriber level (`info`), so this costs
        // nothing in production unless an operator opts in via
        // `RUST_LOG=tend=debug`. Field syntax keeps every value
        // structured so log scrapers can pivot without parsing.
        tracing::debug!(
            elapsed_us = u64::try_from(t.elapsed().as_micros()).unwrap_or(u64::MAX),
            session_id = %id.session_id,
            event_type,
            "store.apply",
        );
    }

    /// Retire exactly the observed row; a concurrently resumed conversation wins.
    pub(crate) async fn mark_drained_if_unchanged(&self, expected: &Agent) {
        let mut agents = self.agents.write().await;
        let Some(agent) = agents.get_mut(&expected.session_id) else {
            return;
        };
        if agent.kind != expected.kind
            || agent.pane != expected.pane
            || agent.tmux_socket != expected.tmux_socket
            || agent.last_activity_at != expected.last_activity_at
            || agent.state != expected.state
        {
            return;
        }
        let from = agent.state;
        agent.state = AgentState::Stopped;
        agent.state_source = Some(advance_state(
            agent,
            StateSource::Control,
            OffsetDateTime::now_utc(),
        ));
        agent.state_entered_at = OffsetDateTime::now_utc();
        let _ = self.transitions.send(Transition {
            from,
            to: agent.state,
            agent: Arc::new(agent.clone()),
        });
        drop(agents);
        self.dirty.notify_one();
        self.changes.send_replace(());
    }
    /// Borrow only synthetic row fields for diagnostics; no prompt cloning.
    pub async fn synthetic_health(
        &self,
        directory: &crate::agent_directory::AgentDirectory,
        configured: &[HostKind],
    ) -> crate::agent_directory::SyntheticDiagnostics {
        let agents = self.agents.read().await;
        directory.synthetic_diagnostics(agents.values(), configured)
    }

    pub async fn directory_snapshot(&self) -> Vec<Agent> {
        self.snapshot()
            .await
            .into_iter()
            .filter(|a| a.ask_origin.is_none() && !self.ask_session_pending(a))
            .collect()
    }

    /// Display-only claims never alter operational Agent fields or emit transitions.
    pub async fn observe_launch_claim(&self, event: &AgentEvent, launch_id: Option<&str>) {
        if launch_id.is_some() && self.launch_identities.lock().unwrap().at_capacity() {
            // Rows can disappear through forget/reaping without a Stopped event.
            // Reclaim their slots before deciding whether to drop a new claim.
            let agents = self.snapshot().await;
            self.launch_identities.lock().unwrap().retain_live(&agents);
        }
        let stopped = self
            .agents
            .read()
            .await
            .get(&event.id().session_id)
            .is_none_or(|a| a.state == AgentState::Stopped);
        let mut identities = self.launch_identities.lock().unwrap();
        if stopped {
            identities.remove(&event.id().session_id);
        } else if let Some(id) = launch_id {
            identities.observe(event.id(), id, false);
        }
    }

    /// Run `then` with `session`'s row while holding the registry's read
    /// lock, so no event (a new prompt) is applied to any agent until it
    /// finishes. Keep `then` short: every hook waits on it.
    pub async fn while_reading<T, F>(
        &self,
        session: &str,
        then: impl FnOnce(Option<Agent>) -> F,
    ) -> T
    where
        F: std::future::Future<Output = T>,
    {
        let agents = self.agents.read().await;
        let row = agents.get(session).cloned();
        let out = then(row).await;
        drop(agents);
        out
    }

    /// The `Working` rows the unverified sweep should sample pane output
    /// for: those silent for [`UNVERIFIED_SAMPLE_AFTER`]
    /// ([`unverified_working_candidate`]).
    pub async fn unverified_working_candidates(
        &self,
        now: OffsetDateTime,
    ) -> Vec<UnverifiedCandidate> {
        self.agents
            .read()
            .await
            .values()
            .filter_map(|agent| unverified_working_candidate(agent, UNVERIFIED_SAMPLE_AFTER, now))
            .collect()
    }

    /// Mark the candidates silent for `threshold` whose own pane has shown
    /// the same output for as long (`output_since`: since when the sweep
    /// has seen it unchanged) as no longer vouched for, and clear the mark
    /// on every other row. Under the write lock each candidate is checked
    /// again, its server included: one that moved on, or that is no longer
    /// eligible, is left as it is. A candidate with no sample (`None`:
    /// tmux could not say) keeps its mark. Returns the rows whose shown
    /// mark changed.
    pub async fn settle_unverified_working(
        &self,
        observed: Vec<(UnverifiedCandidate, Option<OffsetDateTime>)>,
        threshold: time::Duration,
        now: OffsetDateTime,
    ) -> usize {
        let observed: HashMap<String, (UnverifiedCandidate, Option<OffsetDateTime>)> = observed
            .into_iter()
            .map(|(candidate, output_since)| {
                (candidate.session_id.clone(), (candidate, output_since))
            })
            .collect();
        let mut agents = self.agents.write().await;
        let mut changed = 0_usize;
        for agent in agents.values_mut() {
            let next = match observed.get(&agent.session_id) {
                Some((candidate, output_since)) => {
                    let current = unverified_working_candidate(agent, UNVERIFIED_SAMPLE_AFTER, now);
                    if current.as_ref().map(|c| {
                        (
                            &c.pane,
                            &c.tmux_socket,
                            &c.launch,
                            c.state_entered_at,
                            c.last_event_at,
                        )
                    }) != Some((
                        &candidate.pane,
                        &candidate.tmux_socket,
                        &candidate.launch,
                        candidate.state_entered_at,
                        candidate.last_event_at,
                    )) {
                        // Moved on, or another pane, server or launch now:
                        // the sample is not this row's. The next sweep decides.
                        continue;
                    }
                    let Some(output_since) = output_since else {
                        continue;
                    };
                    let quiet = now - candidate.quiet_since >= threshold
                        && now - *output_since >= threshold;
                    quiet.then(|| agent.working_unverified().unwrap_or(now))
                }
                None => None,
            };
            if agent.working_unverified_since == next {
                continue;
            }
            let shown_before = agent.working_unverified().is_some();
            agent.working_unverified_since = next;
            if shown_before == agent.working_unverified().is_some() {
                // A stale mark on a row that moved on: nobody read it.
                continue;
            }
            changed += 1;
            // The state is unchanged; subscribers re-read the row.
            let _ = self.transitions.send(Transition {
                from: agent.state,
                to: agent.state,
                agent: Arc::new(agent.clone()),
            });
        }
        if changed > 0 {
            drop(agents);
            self.dirty.notify_one();
            self.changes.send_replace(());
        }
        changed
    }

    /// Whether a writer (an event being applied) is queued on the
    /// registry lock behind a reader: tokio's lock is fair, so a queued
    /// writer makes a new read attempt fail. Tests use it as a handshake
    /// instead of sleeping and hoping the writer got there.
    #[cfg(test)]
    pub(crate) fn registry_writer_queued(&self) -> bool {
        self.agents.try_read().is_err()
    }

    /// The Work `session`'s recorded launch started it for
    /// ([`crate::launch_identity::LaunchIdentities::bound_work`]).
    pub async fn launch_bound_work(
        &self,
        session: &str,
    ) -> Option<crate::launch_identity::LaunchBinding> {
        let agent = self
            .agents
            .read()
            .await
            .get(session)
            .filter(|agent| agent.state != AgentState::Stopped)
            .cloned()?;
        let identities = self.launch_identities.lock().unwrap().clone();
        tokio::task::spawn_blocking(move || {
            let directory = crate::launch_identity::archive_directory()?;
            if agent.kind == AgentKind::Codex {
                crate::launch_identity::codex_bound_work(&agent, &directory)
            } else {
                identities.bound_work(&agent.session_id, &directory)
            }
        })
        .await
        .ok()
        .flatten()
    }

    /// Launch claims remain protected even if their receipt no longer matches a row.
    pub fn protected_launch_archives(&self) -> std::collections::BTreeSet<String> {
        self.launch_identities.lock().unwrap().protected_launches()
    }

    pub async fn launch_identity_snapshot(
        &self,
        agents: &[Agent],
    ) -> std::collections::BTreeMap<String, crate::launch_identity::LaunchIdentity> {
        let mut identities = {
            let mut shared = self.launch_identities.lock().unwrap();
            shared.retain_live(agents);
            shared.clone()
        };
        let agents = agents.to_vec();
        tokio::task::spawn_blocking(move || {
            crate::launch_identity::archive_directory()
                .map_or_else(std::collections::BTreeMap::new, |directory| {
                    identities.snapshot(&agents, &directory)
                })
        })
        .await
        .unwrap_or_default()
    }

    /// Check on the existing prompt round trip, without copying any transcripts.
    pub(crate) async fn parallel_prompt(&self, session: &str) -> bool {
        let agents = self.agents.read().await;
        let Some(current) = agents.get(session) else {
            return false;
        };
        let now = OffsetDateTime::now_utc();
        agents
            .values()
            .any(|other| parallel_work(current, other, now))
    }

    pub async fn snapshot(&self) -> Vec<Agent> {
        self.agents.read().await.values().cloned().collect()
    }

    /// Rows that can contribute an agent item to the decision queue.
    /// Filter while borrowing the registry so periodic decision reads do not
    /// clone prompts, responses and process lists for unrelated agents.
    pub async fn decision_agents(&self) -> Vec<Agent> {
        self.agents
            .read()
            .await
            .values()
            .filter(|agent| crate::decision_queue::agent_needs_person(agent))
            .cloned()
            .collect()
    }

    /// `(session, pane, tmux socket)` of every row that is not stopped and has
    /// both a pane and a socket. Only these strings are cloned, never prompts,
    /// responses or process lists.
    #[cfg(feature = "dashboard")]
    pub(crate) async fn live_pane_bindings(&self) -> Vec<(String, String, String)> {
        self.agents
            .read()
            .await
            .values()
            .filter_map(Agent::live_pane_binding)
            .map(|(session, pane, socket)| (session.to_owned(), pane.to_owned(), socket.to_owned()))
            .collect()
    }

    pub async fn by_pane(&self, pane: &str) -> Vec<Agent> {
        self.agents
            .read()
            .await
            .values()
            .filter(|a| a.pane.as_deref() == Some(pane))
            .cloned()
            .collect()
    }

    pub async fn by_surface(&self, surface_id: &str) -> Vec<Agent> {
        self.agents
            .read()
            .await
            .values()
            .filter(|a| a.surface.as_ref().is_some_and(|s| s.id == surface_id))
            .cloned()
            .collect()
    }

    pub async fn by_session(&self, session_id: &str) -> Option<Agent> {
        self.agents.read().await.get(session_id).cloned()
    }

    /// Persist a best-effort recap observed outside the hook event stream.
    ///
    /// Codex's compacted rollout item is opaque, but its TUI renders a
    /// plaintext `Conversation recap`. The screen detector feeds that text
    /// here. Metadata-only observations deliberately do not advance
    /// `last_activity_at`, alter agent state, or emit a transition; they only
    /// wake snapshot persistence when the value actually changes.
    pub async fn update_recap_if_changed(&self, session_id: &str, recap: String) -> bool {
        if recap.trim().is_empty() {
            return false;
        }
        let mut agents = self.agents.write().await;
        let Some(agent) = agents.get_mut(session_id) else {
            return false;
        };
        if agent.recap.as_deref() == Some(recap.as_str()) {
            return false;
        }
        agent.recap = Some(recap);
        agent.stop_times.get_or_insert_default().recap = Some(OffsetDateTime::now_utc());
        drop(agents);
        self.dirty.notify_one();
        self.changes.send_replace(());
        true
    }

    /// Most-recent-first prompt history. `pane = None` returns prompts
    /// across all panes; `limit = 0` returns everything available. The
    /// store always has a [`PromptHistory`] (default: in-memory only), so
    /// this is safe to call regardless of `[history]` config.
    pub async fn recent_prompts(&self, pane: Option<&str>, limit: usize) -> Vec<HistoryEntry> {
        match pane {
            Some(p) => self.history.recent_for_pane(p, limit).await,
            None => self.history.recent_all(limit).await,
        }
    }

    /// Borrow the [`PromptHistory`] handle. The daemon uses this to drive
    /// the periodic compaction task without re-plumbing the registry.
    pub fn history(&self) -> &Arc<PromptHistory> {
        &self.history
    }

    /// Remove agents that ended more than `max_age` ago. Caller decides
    /// cadence; daemon runs this on a timer. Stopped orphan rows (no pane,
    /// surface or pid) go after `ORPHAN_STOPPED_TTL` at most: no view shows
    /// them, and a flood of headless runs would otherwise keep an hour of
    /// them in memory, the snapshot and every full IPC reply.
    pub async fn gc(&self, max_age: time::Duration) -> usize {
        let now = OffsetDateTime::now_utc();
        let cutoff = now - max_age;
        let orphan_cutoff = now - max_age.min(ORPHAN_STOPPED_TTL);
        let removed = {
            let mut agents = self.agents.write().await;
            let before = agents.len();
            agents.retain(|_, a| {
                a.state != AgentState::Stopped
                    || a.last_activity_at >= if is_orphan(a) { orphan_cutoff } else { cutoff }
            });
            before - agents.len()
        };
        if removed > 0 {
            self.dirty.notify_one();
            self.changes.send_replace(());
        }
        removed
    }

    /// Reconcile native PTY ownership with an authoritative session lookup.
    /// `None` means the surface no longer exists; `Some(false)` means its
    /// process exited but output is still available. A failed lookup is a no-op.
    /// Lookups run under the registry lock, so a new hook cannot race cleanup.
    /// Pid liveness is read before the lock is taken; a row re-registered or
    /// re-pidded in between is left for the next pass.
    pub async fn reconcile_native_surfaces<F>(&self, lookup: F) -> usize
    where
        F: Fn(&str) -> Result<Option<bool>, crate::session::SessionError> + Send,
    {
        let probes = self.probe_pids(is_native_surface_row).await;
        self.apply_native_surfaces(&probes, lookup).await
    }

    async fn apply_native_surfaces<F>(&self, probes: &HashMap<String, PidProbe>, lookup: F) -> usize
    where
        F: Fn(&str) -> Result<Option<bool>, crate::session::SessionError> + Send,
    {
        let mut agents = self.agents.write().await;
        let mut changed = 0;
        for (key, agent) in agents.iter_mut() {
            if !is_native_surface_row(agent) {
                continue;
            }
            let pid_live = match agent.pid {
                None => false,
                Some(_) => match probes.get(key) {
                    Some(probe) if probe.describes(agent) => probe.alive,
                    // Registered or re-pidded since the probe: next pass.
                    _ => continue,
                },
            };
            let Some(surface) = agent.surface.as_ref() else {
                continue;
            };
            let running = match lookup(&surface.id) {
                Ok(Some(true)) | Err(_) => continue,
                Ok(other) => other,
            };
            let missing = running.is_none();
            if missing {
                agent.surface = None;
            }
            // A surviving pid after daemon restart still owns its task row.
            // Detach the stale surface, but leave pid liveness to its own sweep.
            if missing && pid_live {
                changed += 1;
                continue;
            }
            let previous = agent.state;
            if previous != AgentState::Stopped {
                agent.state = AgentState::Stopped;
                agent.state_source = Some(advance_state(
                    agent,
                    StateSource::LaunchMark,
                    OffsetDateTime::now_utc(),
                ));
                agent.state_entered_at = OffsetDateTime::now_utc();
                agent.subagents.clear();
                let _ = self.transitions.send(Transition {
                    from: previous,
                    to: agent.state,
                    agent: Arc::new(agent.clone()),
                });
            }
            if missing || previous != AgentState::Stopped {
                // Reconciliation is not new agent activity: retain its age so
                // an old ghost is immediately eligible for prune and GC.
                changed += 1;
            }
        }
        drop(agents);
        if changed > 0 {
            self.dirty.notify_one();
            self.changes.send_replace(());
        }
        changed
    }

    /// Forget one exact agent session, including rows on partially observed
    /// hosts. This only changes the registry: no process or pane is stopped.
    /// A later hook or inventory scan can register the agent again.
    pub async fn forget_agent(&self, session_id: &str) -> bool {
        let removed = self.agents.write().await.remove(session_id).is_some();
        if removed {
            self.dirty.notify_one();
            self.changes.send_replace(());
        }
        removed
    }

    /// Immediately delete fully orphaned rows (no pane, surface, or pid)
    /// whose last activity predates `cutoff`. The on-demand analogue of the
    /// reconciler's `mark_stale_paneless_stopped` age-out — backs `tend
    /// prune`, so a user can clear accumulated remote/detached ghost rows
    /// now instead of waiting for the 24h sweep plus the GC's Stopped-row
    /// TTL. Returns the number removed.
    ///
    /// A pane, surface, or pid each disqualifies a row (some other liveness
    /// path owns it), so this can never remove a live tmux pane agent, a
    /// tend PTY session, or a pid-tracked task — only truly ownerless rows.
    pub async fn prune_orphans(&self, cutoff: OffsetDateTime) -> usize {
        let removed = {
            let mut agents = self.agents.write().await;
            let before = agents.len();
            agents.retain(|_, a| {
                let orphan = a.kind != AgentKind::Task
                    && a.pane.is_none()
                    && a.surface.is_none()
                    && a.pid.is_none();
                !(orphan && a.last_activity_at < cutoff)
            });
            before - agents.len()
        };
        if removed > 0 {
            self.dirty.notify_one();
            self.changes.send_replace(());
        }
        removed
    }

    /// Auto-downgrade agents in `from` to `Idle` if they've been
    /// sitting in that state past `threshold` since their
    /// `last_activity_at`. Returns the number of agents flipped.
    ///
    /// Used by the reconciler to recover rows that a missed hook
    /// would otherwise leave stuck:
    /// - `from = Working` covers a missed `Stop`/`TurnStopped`
    ///   (Claude/Codex)
    /// - `from = WaitingInput` covers Codex's permission-grant gap:
    ///   `permission_request` flips the row to `WaitingInput`, the
    ///   user grants permission, Codex resumes — but Codex never
    ///   fires another hook to flip the state back, so the row
    ///   stays yellow indefinitely.
    ///
    /// Every flip emits a synthetic `Transition` so IPC subscribers
    /// (`tend watch`) see the correction live.
    ///
    /// Off when `threshold == Duration::ZERO` to preserve the
    /// "state changes only on explicit events" guarantee. The
    /// reconciler turns each variant on independently via the
    /// `stuck_working_timeout_secs` / `stuck_waiting_timeout_secs`
    /// config keys.
    pub async fn mark_stuck_idle_from(&self, from: AgentState, threshold: Duration) -> usize {
        if threshold.is_zero() {
            return 0;
        }
        let now = OffsetDateTime::now_utc();
        let cutoff = now - threshold;
        let mut agents = self.agents.write().await;
        let mut flipped = 0_usize;
        for agent in agents.values_mut() {
            // Background tasks have no attention states — they're Working
            // while alive and Stopped when dead (governed by pid liveness),
            // and never emit activity, so the stuck-idle sweep must not
            // demote a live task to Idle.
            if agent.kind == AgentKind::Task {
                continue;
            }
            if agent.state != from {
                continue;
            }
            if agent.last_activity_at > cutoff {
                continue;
            }
            let prev = agent.state;
            agent.state = AgentState::Idle;
            agent.state_source = Some(advance_state(agent, StateSource::Timing, now));
            agent.state_entered_at = now;
            agent.last_activity_at = now;
            flipped += 1;
            // Broadcast for IPC subscribers and in-process sinks.
            // Identical shape to the broadcast in `apply` so consumers
            // can't tell a sweep from a real event — they just see an
            // Idle row. Same `Arc::new(agent.clone())` discipline as
            // `apply` — see the `Transition::agent` doc comment.
            let _ = self.transitions.send(Transition {
                from: prev,
                to: agent.state,
                agent: Arc::new(agent.clone()),
            });
        }
        if flipped > 0 {
            drop(agents);
            self.dirty.notify_one();
            self.changes.send_replace(());
        }
        flipped
    }

    /// A screen observer may clear a resolved Claude dialog only if no hook,
    /// move or process replacement changed the exact row during capture.
    /// This is state evidence, not new model activity.
    pub async fn recover_claude_wait_from_screen(
        &self,
        expected: &Agent,
        at: OffsetDateTime,
    ) -> bool {
        let mut agents = self.agents.write().await;
        let Some(agent) = agents.get_mut(&expected.session_id) else {
            return false;
        };
        if agent.kind != AgentKind::ClaudeCode
            || !matches!(
                agent.state,
                AgentState::WaitingInput | AgentState::WaitingChoice
            )
            || agent.state != expected.state
            || agent.last_activity_at != expected.last_activity_at
            || agent.state_entered_at != expected.state_entered_at
            || agent.pane != expected.pane
            || agent.tmux_socket != expected.tmux_socket
            || agent.workload.primary_pid != expected.workload.primary_pid
            || agent.rate_limit_scope.is_some()
        {
            return false;
        }
        let from = agent.state;
        agent.state = AgentState::Idle;
        agent.state_source = Some(advance_state(agent, StateSource::Screen, at));
        agent.state_entered_at = at;
        agent.last_notification = None;
        let _ = self.transitions.send(Transition {
            from,
            to: agent.state,
            agent: Arc::new(agent.clone()),
        });
        drop(agents);
        self.dirty.notify_one();
        self.changes.send_replace(());
        true
    }

    /// Flip agent rows to `Stopped` whose pane has run no agent process for
    /// `min_idle`. Pane ids are only unique per server lifetime: after a
    /// multiplexer restart a dead session's old id can name an unrelated pane
    /// (a shell, a test service), where the row looked alive forever and
    /// collaboration could type into it. The idle floor keeps a launching or
    /// briefly-hidden agent safe; a live agent's next hook revives its row.
    /// Only panes this tick actually scanned count, only on complete hosts,
    /// and only for kinds whose process the scan recognizes.
    ///
    /// `dead_panes` are the `(pane, socket)` pairs the multiplexer itself
    /// reported dead (`#{pane_dead}` = 1): the pane's process exited and
    /// `remain-on-exit` only keeps its output on screen. That is the
    /// multiplexer's own word that nothing runs there, so it stands in for
    /// the workload and foreground checks; the idle floor still applies.
    pub async fn stop_rows_without_agent_process(
        &self,
        by_pane: &HashMap<String, WorkloadSummary>,
        foreground: &HashMap<String, String>,
        dead_panes: &[(String, Option<String>)],
        complete_kinds: &[HostKind],
        min_idle: Duration,
    ) -> usize {
        let now = OffsetDateTime::now_utc();
        let mut agents = self.agents.write().await;
        let mut stopped = 0_usize;
        for agent in agents.values_mut() {
            if agent.state == AgentState::Stopped
                || is_synthetic(&agent.session_id)
                || agent.pid.is_some()
                || agent.surface.is_some()
                || !matches!(
                    agent.kind,
                    AgentKind::ClaudeCode
                        | AgentKind::Codex
                        | AgentKind::Antigravity
                        | AgentKind::Copilot
                )
                || now - agent.last_activity_at < min_idle
            {
                continue;
            }
            let Some(pane_id) = agent.pane.as_deref() else {
                continue;
            };
            if crate::backend::pane_id_host_kind(pane_id)
                .is_some_and(|host| !complete_kinds.contains(&host))
            {
                continue;
            }
            let dead = dead_panes
                .iter()
                .any(|(pane, socket)| same_pane_identity(agent, pane, socket.as_deref()));
            if !dead {
                let Some(workload) = by_pane.get(pane_id) else {
                    continue;
                };
                if workload.primary_pid.is_some() {
                    continue;
                }
                // Finding no process *named* like an agent is a heuristic, and
                // a heuristic alone never stops a hooked row: under a wrapper
                // (`aas`, `node`) that walk once stopped live agents (#242).
                // The stop needs the multiplexer itself to report a shell in
                // the foreground, where no agent TUI can be running.
                if !foreground
                    .get(pane_id)
                    .is_some_and(|command| crate::shell::is_shell_program(command))
                {
                    continue;
                }
            }
            let prev = agent.state;
            agent.state = AgentState::Stopped;
            agent.state_source = Some(advance_state(agent, StateSource::PaneInventory, now));
            agent.state_entered_at = now;
            stopped += 1;
            let _ = self.transitions.send(Transition {
                from: prev,
                to: agent.state,
                agent: Arc::new(agent.clone()),
            });
        }
        if stopped > 0 {
            drop(agents);
            self.dirty.notify_one();
            self.changes.send_replace(());
        }
        stopped
    }

    /// Probe the pid of every row `select` picks. The registry is read, then
    /// released before any liveness check runs.
    async fn probe_pids(&self, select: impl Fn(&Agent) -> bool) -> HashMap<String, PidProbe> {
        let tracked: Vec<(String, u32, OffsetDateTime)> = self
            .agents
            .read()
            .await
            .iter()
            .filter(|(_, agent)| select(agent))
            .filter_map(|(key, agent)| agent.pid.map(|pid| (key.clone(), pid, agent.started_at)))
            .collect();
        tracked
            .into_iter()
            .map(|(key, pid, started_at)| {
                let alive = pid_alive(pid);
                (
                    key,
                    PidProbe {
                        pid,
                        started_at,
                        alive,
                    },
                )
            })
            .collect()
    }

    /// Flip pid-tracked rows (`AgentKind::Task`) whose process has exited to
    /// `Stopped`. Run every reconciler tick. Conservative by design: it only
    /// changes state, never deletes — the regular GC reaps `Stopped` rows
    /// after their inactivity TTL. Returns the number of rows flipped.
    pub async fn reap_dead_pids(&self) -> usize {
        // Liveness is checked with no registry lock held.
        let probes = self
            .probe_pids(|agent| agent.state != AgentState::Stopped)
            .await;
        self.apply_dead_pids(&probes).await
    }

    /// Flip the rows whose probe found the pid dead, but only the row
    /// incarnation that was probed: a task re-registered meanwhile under the
    /// same key, even with a reused pid, is a new process and is left alone.
    async fn apply_dead_pids(&self, probes: &HashMap<String, PidProbe>) -> usize {
        if probes.values().all(|probe| probe.alive) {
            return 0;
        }
        let mut agents = self.agents.write().await;
        let mut flipped = 0_usize;
        for (key, probe) in probes.iter().filter(|(_, probe)| !probe.alive) {
            let Some(agent) = agents.get_mut(key) else {
                continue;
            };
            if !probe.describes(agent) || agent.state == AgentState::Stopped {
                continue;
            }
            let prev = agent.state;
            let now = OffsetDateTime::now_utc();
            agent.state = AgentState::Stopped;
            agent.state_source = Some(advance_state(agent, StateSource::ProcessExact, now));
            agent.state_entered_at = now;
            // Touch last_activity_at so the GC's Stopped-row TTL is measured
            // from when the task died, not from registration — otherwise a
            // task that ran longer than the TTL is evicted on the next sweep
            // instead of lingering as Stopped for the window.
            agent.last_activity_at = now;
            flipped += 1;
            // Same broadcast shape as `apply`/`mark_stuck_idle_from` so live
            // subscribers see the row go Stopped immediately.
            let _ = self.transitions.send(Transition {
                from: prev,
                to: agent.state,
                agent: Arc::new(agent.clone()),
            });
        }
        if flipped > 0 {
            drop(agents);
            self.dirty.notify_one();
            self.changes.send_replace(());
        }
        flipped
    }

    /// Flip stale paneless agents to `Stopped` so the regular GC can reap
    /// them. Returns the number of rows flipped.
    ///
    /// This closes a liveness hole: an agent that is paneless **and** has no
    /// surface **and** no pid is governed by none of the other converge
    /// paths — `reconcile` reaps only pane-dead rows, `reap_dead_pids` reaps
    /// only pid-tracked rows, and `gc` deletes only `Stopped` rows. A codex
    /// session driven through a detached `app-server` / remote bridge fires
    /// hooks with no `TMUX_PANE` and an ancestry that terminates at launchd,
    /// so it lands paneless and never transitions to `Stopped` on its own —
    /// the row lingers forever and `tend watch`'s `+N paneless` count creeps
    /// up. Flipping to `Stopped` (rather than deleting) keeps the shape
    /// consistent with `reap_dead_pids` and lets `gc`'s TTL make the final
    /// call.
    ///
    /// Conservative by construction:
    /// - `threshold == Duration::ZERO` disables the sweep (matching
    ///   `mark_stuck_idle_from`), so the historical "no age-based reaping"
    ///   behaviour is one config key away.
    /// - Only truly orphan rows qualify (`pane`, `surface`, and `pid` all
    ///   absent). A live-but-idle remote session is spared by a generous
    ///   default threshold; if it really is dead it stops emitting activity
    ///   and ages out.
    /// - `Task` rows are excluded explicitly (belt-and-suspenders on top of
    ///   the `pid` check — a registered task may momentarily carry no pid).
    pub async fn mark_stale_paneless_stopped(&self, threshold: Duration) -> usize {
        if threshold.is_zero() {
            return 0;
        }
        let cutoff = OffsetDateTime::now_utc() - threshold;
        let mut agents = self.agents.write().await;
        let mut flipped = 0_usize;
        for agent in agents.values_mut() {
            if agent.kind == AgentKind::Task {
                continue;
            }
            // Only orphan rows: a pane, a surface, or a pid each means some
            // other liveness path owns this row's lifecycle.
            if agent.pane.is_some() || agent.surface.is_some() || agent.pid.is_some() {
                continue;
            }
            if agent.state == AgentState::Stopped {
                continue;
            }
            if agent.last_activity_at > cutoff {
                continue;
            }
            let prev = agent.state;
            let now = OffsetDateTime::now_utc();
            agent.state = AgentState::Stopped;
            agent.state_source = Some(advance_state(agent, StateSource::Timing, now));
            agent.state_entered_at = now;
            // Measure the GC's Stopped-row TTL from when we gave up on the
            // row, not from its last real activity — otherwise a row already
            // older than the TTL is deleted on the very next GC sweep instead
            // of lingering as `Stopped` for the intended window.
            agent.last_activity_at = now;
            flipped += 1;
            // Same broadcast shape as `apply`/`reap_dead_pids` so live
            // subscribers see the row go Stopped immediately.
            let _ = self.transitions.send(Transition {
                from: prev,
                to: agent.state,
                agent: Arc::new(agent.clone()),
            });
        }
        if flipped > 0 {
            drop(agents);
            self.dirty.notify_one();
            self.changes.send_replace(());
        }
        flipped
    }

    /// Keep at most `max` live orphan rows (no pane, surface or pid): the
    /// most recently active stay, the rest flip to `Stopped` for the GC.
    /// The idle timeout above spares a person's quiet remote session for a
    /// day; this bounds what a script launching agent CLIs headlessly can
    /// pile up meanwhile (thousands an hour pushed full IPC replies past
    /// their size limit). `max == 0` disables it. Returns the number flipped.
    pub async fn cap_live_orphans(&self, max: usize) -> usize {
        if max == 0 {
            return 0;
        }
        let mut agents = self.agents.write().await;
        let mut live: Vec<(OffsetDateTime, String)> = agents
            .iter()
            .filter(|(_, a)| is_orphan(a) && a.state != AgentState::Stopped)
            .map(|(key, a)| (a.last_activity_at, key.clone()))
            .collect();
        if live.len() <= max {
            return 0;
        }
        live.sort_by_key(|(at, _)| std::cmp::Reverse(*at));
        let now = OffsetDateTime::now_utc();
        let mut flipped = 0_usize;
        for (_, key) in live.into_iter().skip(max) {
            let Some(agent) = agents.get_mut(&key) else {
                continue;
            };
            let prev = agent.state;
            agent.state = AgentState::Stopped;
            agent.state_source = Some(advance_state(agent, StateSource::Timing, now));
            agent.state_entered_at = now;
            agent.last_activity_at = now;
            flipped += 1;
            let _ = self.transitions.send(Transition {
                from: prev,
                to: agent.state,
                agent: Arc::new(agent.clone()),
            });
        }
        drop(agents);
        self.dirty.notify_one();
        self.changes.send_replace(());
        flipped
    }

    /// Age out rows whose pane belongs to a host **no active observation
    /// governs**, flipping them to `Stopped` after `threshold` of inactivity
    /// so the regular GC can reap them. Returns the number flipped.
    ///
    /// This closes the flip side of the cross-host reaping guard. That guard
    /// (see [`pane_is_live`]) deliberately exempts a foreign-host row from
    /// *immediate* reaping — a tmux-backend daemon physically cannot see a
    /// `herdr:`/`zellij:` pane, so its absence from a tmux scan is not death.
    /// But a single-backend daemon never observes those panes at all, and the
    /// GC only evicts `Stopped` rows — so without an age-out a foreign-host
    /// row (e.g. a `herdr:` row left in `state.json` after the operator
    /// switched the daemon back to tmux) would ghost forever. Flipping to
    /// `Stopped` after the same inactivity window as
    /// [`Self::mark_stale_paneless_stopped`] lets a genuinely-live remote row
    /// keep itself alive by emitting activity, while a truly dead one ages out.
    ///
    /// `observing_kinds` is the set of hosts whose observation was *complete*
    /// this pass — the hosts that actually answered, not merely the ones in the
    /// backend set. A host that answers governs its own rows via reaping, so it
    /// must be spared here; a host that *can't* answer for longer than the
    /// inactivity window is, for our purposes, indistinguishable from a host
    /// outside the set — its rows are never reaped by any observation, so they
    /// must age out here or they ghost forever. Passing the complete-this-tick
    /// set (rather than every kind in the backend set) is what closes that gap:
    /// a chronically-incomplete host's stale rows age out, while a transiently
    /// incomplete tick is harmless because the threshold is the (24h-default)
    /// paneless window on `last_activity_at`, not a single tick. A row is a
    /// candidate only when its pane id classifies to a known host
    /// ([`crate::backend::pane_id_host_kind`]) that is *not* in this set.
    /// Same-host rows (governed by `reconcile`) and unclassifiable/paneless
    /// rows (governed by the normal reap / `mark_stale_paneless_stopped`
    /// paths) are left untouched.
    ///
    /// Conservative by construction, mirroring [`Self::mark_stale_paneless_stopped`]:
    /// `threshold == Duration::ZERO` disables the sweep; `Task` and
    /// pid-tracked rows are excluded (process liveness owns them); already
    /// `Stopped` rows are skipped.
    pub async fn mark_stale_cross_host_stopped(
        &self,
        observing_kinds: &[HostKind],
        threshold: Duration,
    ) -> usize {
        if threshold.is_zero() {
            return 0;
        }
        let cutoff = OffsetDateTime::now_utc() - threshold;
        let mut agents = self.agents.write().await;
        let mut flipped = 0_usize;
        for agent in agents.values_mut() {
            if agent.kind == AgentKind::Task || agent.pid.is_some() {
                continue;
            }
            if agent.state == AgentState::Stopped {
                continue;
            }
            // Only rows whose pane classifies to a host NOT currently
            // observed — those are the ones no live observation can reap.
            let Some(pane_id) = agent.pane.as_deref() else {
                continue;
            };
            let Some(host) = crate::backend::pane_id_host_kind(pane_id) else {
                continue;
            };
            if observing_kinds.contains(&host) {
                continue;
            }
            if agent.last_activity_at > cutoff {
                continue;
            }
            let prev = agent.state;
            let now = OffsetDateTime::now_utc();
            agent.state = AgentState::Stopped;
            agent.state_source = Some(advance_state(agent, StateSource::Timing, now));
            agent.state_entered_at = now;
            // Measure the GC's Stopped-row TTL from when we gave up on the
            // row, not from its last real activity — same rationale as
            // `mark_stale_paneless_stopped`.
            agent.last_activity_at = now;
            flipped += 1;
            // Same broadcast shape as `apply`/`mark_stale_paneless_stopped`
            // so live subscribers see the row go Stopped immediately.
            let _ = self.transitions.send(Transition {
                from: prev,
                to: agent.state,
                agent: Arc::new(agent.clone()),
            });
        }
        if flipped > 0 {
            drop(agents);
            self.dirty.notify_one();
            self.changes.send_replace(());
        }
        flipped
    }

    /// Refresh pane-backed workload summaries from the latest OS
    /// process-tree scan. This is metadata enrichment only: it must not
    /// touch `last_activity_at`, `state_entered_at`, or emit transitions,
    /// because a shell child appearing below an agent is not itself an
    /// agent lifecycle transition.
    ///
    /// `complete_kinds` is the set of hosts whose pane observation was
    /// *complete* this tick. Because the process-tree scan is store-global —
    /// it clears the workload of any pane absent from its map — a row is only
    /// governed (reset/updated) when its pane-id namespace classifies to a host
    /// in that set. A row on a host observed *incompletely* (or not at all)
    /// keeps its previous workload metadata rather than being wrongly reset to
    /// the default from a scan that never covered its host. Rows whose pane id
    /// doesn't classify to a known host (paneless / legacy) are governed as
    /// before — they never carry a scan workload anyway, so the outcome matches
    /// the pre-multi-host single-observation behavior byte-for-byte.
    pub async fn update_workloads(
        &self,
        by_pane: &HashMap<String, WorkloadSummary>,
        complete_kinds: &[HostKind],
    ) -> usize {
        let mut agents = self.agents.write().await;
        let mut changed = 0_usize;
        for agent in agents.values_mut() {
            if agent.pid.is_some() {
                continue;
            }
            // Skip rows namespaced to a host whose scan didn't run this tick.
            if let Some(pane_id) = agent.pane.as_deref() {
                if let Some(host) = crate::backend::pane_id_host_kind(pane_id) {
                    if !complete_kinds.contains(&host) {
                        continue;
                    }
                }
            }
            let next = agent
                .pane
                .as_ref()
                .and_then(|pane| by_pane.get(pane))
                .cloned()
                .unwrap_or_default();
            if agent.workload != next {
                agent.workload = next;
                changed += 1;
            }
        }
        if changed > 0 {
            drop(agents);
            self.dirty.notify_one();
            self.changes.send_replace(());
        }
        changed
    }

    /// Backfills tmux session/socket names from the pane scan so agent rows
    /// carry them on the wire (clients join workspaces by session name).
    /// Deliberately silent — no state transition is broadcast for a name
    /// refresh. Ambiguous untagged rows (same pane id on several servers,
    /// agent without `$TMUX` info) prefer the default server.
    fn backfill_tmux_names(
        agents: &mut HashMap<String, Agent>,
        panes_by_id: &HashMap<&str, Vec<&PaneInfo>>,
    ) {
        for a in agents.values_mut() {
            if a.pid.is_some() {
                continue;
            }
            let Some(pane_id) = a.pane.as_deref() else {
                continue;
            };
            let Some(cands) = panes_by_id.get(pane_id) else {
                continue;
            };
            // Among a grouped session's `~view~` listings of the pane, name
            // it by the base session, whatever order the scan listed them in.
            let chosen = match a.tmux_socket.as_deref() {
                Some(sock) => best_listing(
                    cands
                        .iter()
                        .copied()
                        .filter(|p| p.socket.as_deref() == Some(sock)),
                ),
                None => match cands.len() {
                    1 => cands.first().copied(),
                    _ => best_listing(
                        cands
                            .iter()
                            .copied()
                            .filter(|p| p.socket.as_deref() == Some("default")),
                    )
                    .or_else(|| best_listing(cands.iter().copied())),
                },
            };
            if let Some(p) = chosen {
                a.tmux_session = Some(p.session.clone());
                if a.tmux_socket.is_none() {
                    a.tmux_socket.clone_from(&p.socket);
                }
            }
        }
    }

    /// Correlate paneless codex hook rows to the tmux pane they are actually
    /// running in, by working-directory match. Returns the number adopted.
    ///
    /// A `features.code_mode_host` codex runs its turns — and fires its hooks —
    /// from a shared, detached `app-server` (parent PID 1, no `TMUX_PANE`), so
    /// the real hook row lands paneless even when the session lives in a tmux
    /// pane. Meanwhile discovery has planted a *synthetic* codex placeholder on
    /// that pane. The two describe one session but never merge, because the
    /// hook never learned the pane. This bridges them: the synthetic row is the
    /// "codex runs in this pane" evidence, and the pane's `current_path` joined
    /// against the paneless row's `cwd` recovers the pairing. Once the real row
    /// adopts the pane, the dedup pass demotes the synthetic.
    ///
    /// Deliberately conservative — a wrong pane is worse than none:
    /// - Only unambiguous 1:1 pairings act (exactly one paneless row and one
    ///   candidate pane share a cwd). Any many-to-one is skipped.
    /// - A pane already owned by a *real* codex row is never stolen.
    /// - Rows/panes without a usable cwd/path contribute nothing.
    fn correlate_paneless_codex(
        agents: &mut HashMap<String, Agent>,
        panes_by_id: &HashMap<&str, Vec<&PaneInfo>>,
        codex_hosts: &[PaneInfo],
        pending: &[(AgentKind, String)],
    ) -> usize {
        // A pane's cwd, resolved the same way `backfill_tmux_names` picks the
        // right candidate when a pane id repeats across tmux servers.
        let resolve_path = |pane_id: &str, socket: Option<&str>| -> Option<String> {
            let cands = panes_by_id.get(pane_id)?;
            let chosen = match socket {
                Some(sock) => cands.iter().find(|p| p.socket.as_deref() == Some(sock)),
                None => match cands.len() {
                    1 => cands.first(),
                    _ => cands
                        .iter()
                        .find(|p| p.socket.as_deref() == Some("default"))
                        .or(cands.first()),
                },
            }?;
            let path = chosen.current_path.trim();
            (!path.is_empty()).then(|| path.to_string())
        };

        // Panes already owned by a real codex row — off-limits.
        let real_codex_panes: HashSet<(String, Option<String>)> = agents
            .iter()
            .filter(|(sid, a)| a.kind == AgentKind::Codex && !is_synthetic(sid) && a.pane.is_some())
            .filter_map(|(_, a)| Some((a.pane.clone()?, a.tmux_socket.clone())))
            .collect();

        // cwd -> candidate codex panes (those carrying a synthetic codex row).
        let mut panes_by_cwd: HashMap<String, Vec<(String, Option<String>)>> = HashMap::new();
        for (sid, a) in agents.iter() {
            // A stopped placeholder is about an agent that left the pane.
            if a.kind != AgentKind::Codex || !is_synthetic(sid) || a.state == AgentState::Stopped {
                continue;
            }
            let Some(pane_id) = a.pane.clone() else {
                continue;
            };
            if real_codex_panes.contains(&(pane_id.clone(), a.tmux_socket.clone())) {
                continue;
            }
            if let Some(path) = resolve_path(&pane_id, a.tmux_socket.as_deref()) {
                panes_by_cwd
                    .entry(path)
                    .or_default()
                    .push((pane_id, a.tmux_socket.clone()));
            }
        }

        // Panes whose live process tree runs an interactive Codex count too:
        // the screen detector may own the pane's placeholder as `Unknown`.
        for host in codex_hosts {
            let key = (host.pane_id.clone(), host.socket.clone());
            if real_codex_panes.contains(&key) {
                continue;
            }
            let path = host.current_path.trim();
            if path.is_empty() {
                continue;
            }
            let candidates = panes_by_cwd.entry(path.to_string()).or_default();
            if !candidates.contains(&key) {
                candidates.push(key);
            }
        }

        // cwd -> paneless real codex rows.
        let mut rows_by_cwd: HashMap<String, Vec<String>> = HashMap::new();
        for (sid, a) in agents.iter() {
            if a.kind != AgentKind::Codex
                || is_synthetic(sid)
                || a.pane.is_some()
                || a.pid.is_some()
                || a.ask_origin.is_some()
                || pending
                    .iter()
                    .any(|(kind, cwd)| *kind == a.kind && a.cwd.as_ref() == Some(cwd))
            {
                continue;
            }
            let Some(cwd) = a.cwd.as_deref().map(str::trim).filter(|c| !c.is_empty()) else {
                continue;
            };
            rows_by_cwd
                .entry(cwd.to_string())
                .or_default()
                .push(sid.clone());
        }

        // Collect unambiguous adoptions first, then apply (avoids holding an
        // immutable borrow of `agents` across the mutable `get_mut`).
        let mut adoptions: Vec<(String, String, Option<String>)> = Vec::new();
        for (cwd, sids) in &rows_by_cwd {
            let Some(panes) = panes_by_cwd.get(cwd) else {
                continue;
            };
            if sids.len() != 1 || panes.len() != 1 {
                continue;
            }
            adoptions.push((sids[0].clone(), panes[0].0.clone(), panes[0].1.clone()));
        }

        let adopted = adoptions.len();
        for (sid, pane_id, socket) in adoptions {
            if let Some(a) = agents.get_mut(&sid) {
                a.pane = Some(pane_id);
                a.tmux_socket = socket;
            }
        }
        adopted
    }

    /// Converge the registry against ground truth from tmux.
    ///
    /// This is the periodic control-loop pass — analogous to a Kubernetes
    /// controller's reconcile step. It consumes a snapshot of currently
    /// live tmux panes and drives the registry toward an invariant state:
    ///
    /// 1. **Reap stale**: any agent whose pane no longer exists in the
    ///    snapshot is dropped. Without this the registry accumulates
    ///    forever as users close panes.
    /// 2. **Demote synthetic**: synthetic placeholders for panes that also
    ///    have a real session are dropped — the real entry is always the
    ///    authoritative one.
    /// 3. **Collapse duplicates**: when more than one record points at the
    ///    same live pane, pick a single canonical winner and drop the rest.
    ///    Priority: real beats synthetic, alive beats stopped, then most
    ///    recent activity. The losers' history is already published on the
    ///    `prompts` and `transitions` broadcast channels for any sink that
    ///    needs to persist it — keeping them in the live registry just
    ///    pollutes the picker view.
    ///
    /// Idempotent and safe to run on a timer regardless of event traffic.
    /// Returns counts so callers can log non-trivial sweeps without spamming.
    pub async fn reconcile_observation(
        &self,
        observation: &PaneObservation,
        observing_kind: HostKind,
    ) -> ReconcileReport {
        if !observation.is_complete() {
            return ReconcileReport::default();
        }
        self.reconcile_hosted(&observation.panes, observing_kind)
            .await
    }

    /// Converge against a pane set already known to be complete, assuming the
    /// panes were observed by the **tmux** backend.
    ///
    /// Most runtime callers should use [`Self::reconcile_observation`], which
    /// threads the real observing [`HostKind`] through so the cross-host
    /// reaping guard can exempt other hosts' rows. This slice-based entry point
    /// remains for focused store tests and callers that obtain their complete
    /// pane inventory without a [`PaneBackend`](crate::backend::PaneBackend);
    /// every such caller today observes tmux, so it defaults to
    /// [`HostKind::Tmux`]. Tests exercising cross-host behavior call
    /// [`Self::reconcile_hosted`] directly.
    ///
    /// Composes the two halves the multi-host reconciler now runs separately —
    /// the paneless-codex correlation ([`Self::correlate_paneless_codex_union`])
    /// then the tmux reap/dedup pass — so a single-host caller (and every store
    /// test) sees the exact same adopt-then-demote-in-one-pass behavior as
    /// before the correlation was lifted out of [`Self::reconcile_hosted`].
    pub async fn reconcile(&self, live_panes: &[PaneInfo]) -> ReconcileReport {
        let paneless_correlated = self.correlate_paneless_codex_union(live_panes, &[]).await;
        let mut report = self.reconcile_hosted(live_panes, HostKind::Tmux).await;
        report.paneless_correlated = paneless_correlated;
        report
    }

    /// Refresh physical session names after a live pane move. A partial scan
    /// can update names, but must never reap agents or manufacture activity.
    pub async fn refresh_pane_locations(&self, live_panes: &[PaneInfo]) {
        let mut agents = self.agents.write().await;
        let before: HashMap<_, _> = agents
            .iter()
            .map(|(id, a)| (id.clone(), (a.tmux_session.clone(), a.tmux_socket.clone())))
            .collect();
        let mut by_id: HashMap<&str, Vec<&PaneInfo>> = HashMap::new();
        for pane in live_panes {
            by_id.entry(&pane.pane_id).or_default().push(pane);
        }
        Self::backfill_tmux_names(&mut agents, &by_id);
        let changed = agents.iter().any(|(id, a)| {
            before.get(id) != Some(&(a.tmux_session.clone(), a.tmux_socket.clone()))
        });
        drop(agents);
        if changed {
            self.dirty.notify_one();
            self.changes.send_replace(());
        }
    }

    /// Repair a binding using an explicit running resume (`codex resume
    /// <session>`, `claude --resume <session>`) beneath a known pane. This does
    /// not manufacture user activity.
    pub(crate) async fn rebind_resumes(
        &self,
        bindings: &[crate::process_tree::ResumeBinding],
    ) -> usize {
        let mut agents = self.agents.write().await;
        let mut changed = 0;
        for binding in bindings {
            let pane = &binding.pane;
            let Some(agent) = agents.get_mut(&binding.session_id) else {
                continue;
            };
            if !matches!(agent.kind, AgentKind::Codex | AgentKind::ClaudeCode)
                || agent.surface.is_some()
                || self.ask_is_active(agent)
            {
                continue;
            }
            if agent.ask_origin.is_none()
                && agent.pane.as_deref() == Some(&pane.pane_id)
                && agent.tmux_socket == pane.socket
            {
                continue;
            }
            if agent.ask_origin.is_some() && agent.state == AgentState::Stopped {
                agent.state = AgentState::Starting;
                agent.state_source = Some(advance_state(
                    agent,
                    StateSource::ProcessExact,
                    OffsetDateTime::now_utc(),
                ));
                agent.state_entered_at = OffsetDateTime::now_utc();
            }
            agent.ask_origin = None;
            agent.pane = Some(pane.pane_id.clone());
            agent.tmux_socket.clone_from(&pane.socket);
            agent.tmux_session = Some(pane.session.clone());
            changed += 1;
        }
        if changed > 0 {
            drop(agents);
            self.dirty.notify_one();
            self.changes.send_replace(());
        }
        changed
    }

    /// Register a running resumed agent that has no row at all. A multiplexer
    /// restart reaps the rows of panes that disappeared, and the agents that
    /// `tend reload` relaunched by resume id then have nothing for
    /// [`Self::rebind_resumes`] to move: until their next hook they show only
    /// as uncorrelated placeholders, and collaboration cannot identify them.
    /// The explicit resume id is the session's own id, so the row is minted
    /// under it (a real `Started`, which also retires the pane's placeholder).
    /// A pane that a live real session already holds is left alone.
    pub(crate) async fn adopt_unrowed_resumes(
        &self,
        bindings: &[crate::process_tree::ResumeBinding],
    ) -> usize {
        let adoptable: Vec<&crate::process_tree::ResumeBinding> = {
            let agents = self.agents.read().await;
            bindings
                .iter()
                .filter(|b| matches!(b.kind, AgentKind::Codex | AgentKind::ClaudeCode))
                .filter(|b| !agents.contains_key(&b.session_id))
                .filter(|b| {
                    !agents.values().any(|a| {
                        a.state != AgentState::Stopped
                            && !is_synthetic(&a.session_id)
                            && same_pane_identity(a, &b.pane.pane_id, b.pane.socket.as_deref())
                    })
                })
                .collect()
        };
        let at = OffsetDateTime::now_utc();
        for binding in &adoptable {
            let cwd =
                (!binding.pane.current_path.is_empty()).then(|| binding.pane.current_path.clone());
            self.apply_observed(
                &AgentEvent::Started {
                    id: AgentId {
                        kind: binding.kind,
                        session_id: binding.session_id.clone(),
                        surface: None,
                        pane: Some(binding.pane.pane_id.clone()),
                        tmux_socket: binding.pane.socket.clone(),
                        cwd,
                    },
                    at,
                },
                StateSource::ProcessExact,
            )
            .await;
        }
        adoptable.len()
    }

    /// Adopt paneless codex hook rows onto the tmux/herdr pane they actually
    /// run in, by working-directory match, across the **union** of live panes
    /// from every complete observation this tick. Returns the number adopted.
    ///
    /// This is the multi-host-safe home of [`Self::correlate_paneless_codex`]:
    /// a `code_mode_host` codex fires its hooks from a shared, detached
    /// `app-server` (no `TMUX_PANE`), so its real row lands paneless while
    /// discovery plants a synthetic placeholder on its pane. Correlating over
    /// the union — rather than per host inside [`Self::reconcile_hosted`] — lets
    /// the many-to-one cwd ambiguity guard see candidate panes on *both* hosts,
    /// so it won't mis-adopt a row whose codex lives in a herdr pane sharing a
    /// cwd with a tmux pane. The reconciler calls this before its per-host
    /// reap/dedup passes so those passes still demote the redundant synthetic
    /// in the same tick.
    pub async fn correlate_paneless_codex_union(
        &self,
        live_panes: &[PaneInfo],
        codex_hosts: &[PaneInfo],
    ) -> usize {
        let mut agents = self.agents.write().await;
        let mut panes_by_id: HashMap<&str, Vec<&PaneInfo>> = HashMap::new();
        for p in live_panes {
            panes_by_id.entry(p.pane_id.as_str()).or_default().push(p);
        }
        let adopted = Self::correlate_paneless_codex(
            &mut agents,
            &panes_by_id,
            codex_hosts,
            &self
                .ask_executions
                .lock()
                .unwrap()
                .values()
                .filter(|scope| scope.session.is_none())
                .map(|scope| (scope.kind, scope.cwd.clone()))
                .collect::<Vec<_>>(),
        );
        if adopted > 0 {
            drop(agents);
            self.dirty.notify_one();
            self.changes.send_replace(());
        }
        adopted
    }

    /// Whether `session_id` is a real Codex thread still waiting for a pane.
    pub(crate) async fn is_unplaced_codex(&self, session_id: &str) -> bool {
        self.agents.read().await.get(session_id).is_some_and(|a| {
            crate::codex_binding::is_prompt_binding_candidate(a) && !self.ask_session_pending(a)
        })
    }

    /// Live Codex hosts at the cwd of a still-unbound Codex thread that no
    /// other thread owns — the panes whose screens can settle an ambiguous
    /// cwd. Empty when nothing is contested, so callers capture nothing.
    pub(crate) async fn contested_codex_hosts(&self, codex_hosts: &[PaneInfo]) -> Vec<PaneInfo> {
        let agents = self.agents.read().await;
        let unbound_cwds: HashSet<&str> = agents
            .values()
            .filter(|agent| {
                crate::codex_binding::is_prompt_binding_candidate(agent)
                    && !self.ask_session_pending(agent)
            })
            .filter_map(|agent| agent.cwd.as_deref().map(str::trim))
            .filter(|cwd| !cwd.is_empty())
            .collect();
        if unbound_cwds.is_empty() {
            return Vec::new();
        }
        // Owned panes stay in: after `/new` the unbound thread runs in a pane
        // its predecessor still owns.
        codex_hosts
            .iter()
            .filter(|host| unbound_cwds.contains(host.current_path.trim()))
            .cloned()
            .collect()
    }

    /// Bind unbound Codex threads to the one contested pane whose `screens`
    /// text shows the thread's latest prompt (see
    /// [`crate::codex_binding::prompt_pairs`]). Returns the number bound.
    pub(crate) async fn correlate_paneless_codex_by_prompt(
        &self,
        screens: &[(PaneInfo, String)],
    ) -> usize {
        if screens.is_empty() {
            return 0;
        }
        let mut agents = self.agents.write().await;
        let rows: Vec<(String, String, String)> = agents
            .values()
            .filter(|agent| {
                crate::codex_binding::is_prompt_binding_candidate(agent)
                    && !self.ask_session_pending(agent)
            })
            .filter_map(|agent| {
                let cwd = agent.cwd.as_deref()?.trim();
                let needle = crate::codex_binding::prompt_needle(agent.last_prompt.as_deref()?)?;
                (!cwd.is_empty()).then(|| (agent.session_id.clone(), cwd.to_owned(), needle))
            })
            .collect();
        let pairs = crate::codex_binding::prompt_pairs(&rows, screens);
        let mut bound = 0;
        for (session, pane) in pairs {
            let Some(prompted_at) = agents.get(&session).and_then(|a| a.last_prompt_at) else {
                continue;
            };
            // A pane owned by an older thread changed threads (`/new`); one
            // owned by a thread prompted since then is not this thread's.
            let owners: Vec<String> = agents
                .values()
                .filter(|agent| {
                    agent.kind == AgentKind::Codex
                        && !is_synthetic(&agent.session_id)
                        && agent.pane.as_deref() == Some(pane.pane_id.as_str())
                        && agent.tmux_socket == pane.socket
                })
                .map(|agent| agent.session_id.clone())
                .collect();
            if owners.iter().any(|owner| {
                agents[owner]
                    .last_prompt_at
                    .is_some_and(|owner_at| owner_at >= prompted_at)
            }) {
                continue;
            }
            // Known exception to "a heuristic alone never stops a row": the
            // pane now shows another thread (`/new`), so the older owner is
            // stopped on screen-text evidence alone. Leaving it running and
            // paneless would let the next pass rebind it to the scrollback
            // that still shows its prompt. Its source says `correlation`, and
            // the deterministic replacement is the Codex app-server thread id.
            for owner in owners {
                if let Some(previous) = agents.get_mut(&owner) {
                    previous.pane = None;
                    previous.state = AgentState::Stopped;
                    previous.state_source = Some(advance_state(
                        previous,
                        StateSource::Correlation,
                        OffsetDateTime::now_utc(),
                    ));
                }
            }
            if let Some(agent) = agents.get_mut(&session) {
                agent.ask_origin = None;
                agent.pane = Some(pane.pane_id.clone());
                agent.tmux_socket.clone_from(&pane.socket);
                bound += 1;
            }
        }
        if bound > 0 {
            drop(agents);
            self.dirty.notify_one();
            self.changes.send_replace(());
        }
        bound
    }

    /// The rmux endpoints that live, pane-bound rows name.
    pub(crate) async fn rmux_endpoints(&self) -> HashSet<String> {
        let agents = self.agents.read().await;
        agents
            .values()
            .filter_map(|agent| rmux_row_endpoint(agent).map(str::to_owned))
            .collect()
    }

    /// Drop the rows of rmux servers that no longer exist. A pane list only
    /// speaks for the servers it reached ([`pane_is_live`]), and on Windows a
    /// restarted server has a new endpoint, so nothing else ends these rows:
    /// their questions would stay in Your turn for good.
    pub(crate) async fn reap_ended_rmux_servers(&self, gone: &HashSet<String>) -> usize {
        if gone.is_empty() {
            return 0;
        }
        let mut agents = self.agents.write().await;
        let (reaped, transitions) = reap_rows(&mut agents, |agent| {
            rmux_row_endpoint(agent).is_none_or(|endpoint| !gone.contains(endpoint))
        });
        drop(agents);
        for transition in transitions {
            let _ = self.transitions.send(transition);
        }
        if reaped > 0 {
            self.dirty.notify_one();
            self.changes.send_replace(());
        }
        reaped
    }

    /// Converge against a complete pane set observed by `observing_kind`.
    ///
    /// The `observing_kind` is the host that produced `live_panes`. It gates
    /// the stale-pane reap so an observation only governs rows whose pane id
    /// belongs to that host (see [`pane_is_live`] and
    /// [`crate::backend::pane_id_host_kind`]).
    pub async fn reconcile_hosted(
        &self,
        live_panes: &[PaneInfo],
        observing_kind: HostKind,
    ) -> ReconcileReport {
        let mut agents = self.agents.write().await;
        let mut report = ReconcileReport::default();

        // Sweep 1: drop agents whose pane is gone. Done as a single retain
        // pass to avoid building an intermediate Vec of doomed session ids.
        // Candidate panes per pane id: the scan spans every tmux server
        // socket, and pane ids are only unique per server, so one id can
        // map to several panes. Liveness and the session-name backfill both
        // use the agent's `tmux_socket` (when known) to pick the right one.
        let mut panes_by_id: HashMap<&str, Vec<&PaneInfo>> = HashMap::new();
        let mut observed_endpoints = HashSet::new();
        for p in live_panes {
            panes_by_id.entry(p.pane_id.as_str()).or_default().push(p);
            if let Some(endpoint) = p.socket.as_deref() {
                observed_endpoints.insert(endpoint);
            }
        }

        let (reaped, stale_transitions) = reap_rows(&mut agents, |a| {
            pane_is_live(a, &panes_by_id, &observed_endpoints, observing_kind)
        });
        report.stale_panes_reaped = reaped;

        // NOTE: paneless-codex correlation is NOT done here. In a multi-host
        // daemon each backend's observation reconciles separately, and a
        // per-host correlation would only see one host's panes — its
        // many-to-one cwd ambiguity guard couldn't tell that a cwd is also
        // claimed by a pane on the *other* host, so the tmux pass could adopt a
        // row whose codex actually lives in a herdr pane at the same cwd. The
        // correlation runs ONCE per tick over the union of complete
        // observations via [`Self::correlate_paneless_codex_union`], which the
        // reconciler invokes *before* the per-host passes so this reconcile's
        // dedup still demotes the now-redundant synthetic in the same tick.
        // The single-host [`Self::reconcile`] entry point composes the two so
        // its behavior is unchanged.
        Self::backfill_tmux_names(&mut agents, &panes_by_id);

        // Sweeps 2 & 3: per-pane dedup. Group surviving agents by pane id
        // AND server socket — pane ids repeat across tmux servers, and two
        // agents on same-numbered panes of different servers are different
        // agents, never duplicates. (The backfill above just stamped every
        // pane-bearing agent's socket, so the key is populated.)
        // pid-tracked rows (Task) are excluded entirely — they're governed
        // by process liveness, never by pane ownership, so a task that
        // carries a `--pane` must not be deduped against the pane's real
        // agent (that would delete one of them).
        let mut by_pane: HashMap<(&str, Option<&str>), Vec<String>> = HashMap::new();
        for (sid, a) in agents.iter() {
            if a.pid.is_some() {
                continue;
            }
            if let Some(p) = a.pane.as_deref() {
                by_pane
                    .entry((p, a.tmux_socket.as_deref()))
                    .or_default()
                    .push(sid.clone());
            }
        }

        let mut to_remove: Vec<(String, RemovalReason)> = Vec::new();
        for sids in by_pane.values() {
            if sids.len() <= 1 {
                continue;
            }
            // Build comparable rank tuples. Higher tuple = better.
            let mut ranked: Vec<(String, (u8, u8), OffsetDateTime, bool)> = sids
                .iter()
                .filter_map(|sid| {
                    let a = agents.get(sid)?;
                    let real = !is_synthetic(sid);
                    let alive = a.state != AgentState::Stopped;
                    Some((
                        sid.clone(),
                        (u8::from(real), u8::from(alive)),
                        a.last_activity_at,
                        real,
                    ))
                })
                .collect();
            // Sort so the canonical winner is at index 0:
            //   primary: (real, alive) tuple descending — (1,1) > (1,0) > (0,1) > (0,0)
            //   secondary: last_activity_at descending — most recent first
            ranked.sort_by(|a, b| match b.1.cmp(&a.1) {
                Ordering::Equal => b.2.cmp(&a.2),
                other => other,
            });
            for loser in ranked.into_iter().skip(1) {
                let reason = if loser.3 {
                    RemovalReason::DuplicateCollapsed
                } else {
                    RemovalReason::SyntheticDemoted
                };
                to_remove.push((loser.0, reason));
            }
        }

        for (sid, reason) in to_remove {
            agents.remove(&sid);
            match reason {
                RemovalReason::SyntheticDemoted => report.synthetic_demoted += 1,
                RemovalReason::DuplicateCollapsed => report.duplicates_collapsed += 1,
            }
        }

        drop(agents);
        for transition in stale_transitions {
            let _ = self.transitions.send(transition);
        }
        if !report.is_noop() {
            self.dirty.notify_one();
            self.changes.send_replace(());
        }

        report
    }
}

/// Outcome of one [`Store::reconcile`] pass. Each counter tracks one
/// invariant the reconciler enforces; together they describe how far the
/// registry had drifted from ground truth before the call.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ReconcileReport {
    /// Records dropped because their pane is no longer in tmux.
    pub stale_panes_reaped: usize,
    /// Synthetic placeholders dropped because a real entry owns the same pane.
    pub synthetic_demoted: usize,
    /// Older / duplicate real records collapsed onto the canonical row.
    pub duplicates_collapsed: usize,
    /// Paneless codex hook rows adopted onto a tmux pane via cwd match.
    pub paneless_correlated: usize,
}

impl ReconcileReport {
    /// Total number of agents removed in this pass.
    pub fn total_removed(&self) -> usize {
        self.stale_panes_reaped + self.synthetic_demoted + self.duplicates_collapsed
    }

    /// True when this pass changed the registry — handy for log-on-change
    /// patterns so quiet steady-state passes don't flood the log. Correlation
    /// mutates a row without removing one, so it counts too.
    pub fn is_noop(&self) -> bool {
        self.total_removed() == 0 && self.paneless_correlated == 0
    }
}

#[derive(Debug, Clone, Copy)]
enum RemovalReason {
    SyntheticDemoted,
    DuplicateCollapsed,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::event::{AgentEvent, AgentId, AgentKind, NotificationLevel, SurfaceKind};
    use time::macros::datetime;

    #[tokio::test]
    async fn decision_agents_preserve_queue_contents_without_unrelated_rows() {
        let store = Store::shared();
        let at = datetime!(2026-11-16 00:00 UTC);
        for (index, state) in [
            AgentState::Starting,
            AgentState::Working,
            AgentState::Idle,
            AgentState::WaitingInput,
            AgentState::WaitingChoice,
            AgentState::Error,
            AgentState::Stopped,
        ]
        .into_iter()
        .enumerate()
        {
            let session = format!("decision-{index}");
            let mut identity = id(&session);
            identity.pane = Some(format!("%decision-{index}"));
            store.apply(&AgentEvent::Started { id: identity, at }).await;
            let mut agents = store.agents.write().await;
            let agent = agents.get_mut(&session).unwrap();
            agent.state = state;
            agent.last_response = Some("unused response".repeat(4096));
        }
        store
            .apply(&AgentEvent::Started {
                id: id("asked"),
                at,
            })
            .await;
        {
            let mut agents = store.agents.write().await;
            let asked = agents.get_mut("asked").unwrap();
            asked.state = AgentState::Idle;
            asked.awaiting_reply = Some(AwaitingReply {
                question: "Proceed?".into(),
                since: at,
            });
        }
        let full = store.snapshot().await;
        let scoped = store.decision_agents().await;
        assert_eq!(scoped.len(), 4);
        for limit in [1, 3, 200] {
            assert_eq!(
                crate::decision_queue::assemble_queue(&[], &full, Vec::new(), limit),
                crate::decision_queue::assemble_queue(&[], &scoped, Vec::new(), limit),
            );
        }
    }

    fn id(session: &str) -> AgentId {
        AgentId {
            tmux_socket: None,
            kind: AgentKind::ClaudeCode,
            session_id: session.into(),
            surface: None,
            pane: Some("%1".into()),
            cwd: None,
        }
    }

    #[test]
    fn parallel_prompt_requires_an_earlier_live_human_prompt_in_this_checkout() {
        let now = datetime!(2026-12-29 12:00:00 UTC);
        let mut a = stored_agent("a", AgentKind::ClaudeCode, AgentState::Working, None);
        a.last_prompt = Some("ABC-123 수정".into());
        a.cwd = Some("/project".into());
        a.last_prompt_at = Some(now);
        a.last_prompt_origin = Some(PromptOrigin::Unknown);
        let mut b = a.clone();
        b.session_id = "b".into();
        b.last_prompt = Some("다시 ABC-123 확인".into());
        assert!(parallel_work(&b, &a, now));
        assert!(!parallel_work(&a, &b, now));
        b.last_prompt = Some("ABC-123 ABC-456".into());
        assert!(!parallel_work(&b, &a, now));
        a.last_prompt = Some("UTF-8 parser".into());
        b.last_prompt = Some("UTF-8 docs".into());
        assert!(!parallel_work(&b, &a, now));
        a.last_prompt = Some("fix this particular test failure".into());
        b.last_prompt = a.last_prompt.clone();
        assert!(parallel_work(&b, &a, now));
        b.last_prompt_origin = Some(PromptOrigin::Peer);
        assert!(!parallel_work(&b, &a, now));
        b.last_prompt_origin = Some(PromptOrigin::Unknown);
        a.state = AgentState::Idle;
        assert!(!parallel_work(&b, &a, now));
    }

    fn stored_agent(
        session: &str,
        kind: AgentKind,
        state: AgentState,
        last_notification: Option<&str>,
    ) -> Agent {
        let at = datetime!(2026-05-05 12:00:00 UTC);
        Agent {
            public_omit: None,
            ask_origin: None,
            tmux_socket: None,
            tmux_session: None,
            kind,
            session_id: session.into(),
            surface: None,
            pid: None,
            workload: crate::WorkloadSummary::default(),
            subagents: Vec::new(),
            pane: Some("%1".into()),
            cwd: None,
            state,
            last_prompt: None,
            last_prompt_at: None,
            last_response: None,
            recap: None,
            ai_title: None,
            pending_command: None,
            last_notification: last_notification.map(Into::into),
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
            started_at: at,
            last_activity_at: at,
            state_entered_at: at,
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

    /// tend's wake about an external participant's work is kept as typed in
    /// the registry (pane matching, attribution and delivery receipts read
    /// it); every non-operator response leaves it out instead
    /// ([`crate::collaboration::omit_external_wake`]), whatever wording it
    /// has, this version's or an earlier one.
    #[tokio::test]
    async fn an_external_wake_prompt_is_kept_and_left_out_of_non_operator_rows() {
        let store = Store::shared();
        let at = datetime!(2026-04-24 12:00:00 UTC);
        for (n, wake) in [
            "[tend:dispatch-secret-1] An external participant posted a question on your assignment to unknown@. Read it with `tend msg list --request-id dispatch-secret-1 --after-update 1`.",
            "[tend] 2 external assignments have a new question from the participant. Read each (dispatch-secret-1 --after-update 1).",
            "2 external assignments have a new question from the participant. Read each with `tend msg list --request-id <id> --after-update <seq>` (dispatch-secret-1 --after-update 1).",
            "[tend:req_notice_1] @muse (external participant) posted 1 new update(s) on your assignment, latest #4.",
            "[tend:dispatch-secret-1] Completed reply from an external participant is ready.",
            "[tend:dispatch-secret-1] Completed reply from unknown@ is ready. Read it with tend_wait or `tend msg wait dispatch-secret-1`.",
            "[tend] 2 replies are ready: dispatch-secret-1: Completed reply from unknown@; req_2: Completed reply from codex@%2.",
        ]
        .into_iter()
        .enumerate()
        {
            store
                .apply(&AgentEvent::PromptSubmitted {
                    id: id("woken"),
                    prompt: wake.into(),
                    at: at + time::Duration::seconds(i64::try_from(n).unwrap()),
                })
                .await;
            let agent = store.by_session("woken").await.unwrap();
            assert_eq!(agent.last_prompt.as_deref(), Some(wake), "kept as typed");
            let mut rows = serde_json::to_value(store.snapshot().await).unwrap();
            crate::collaboration::omit_external_wake(&mut rows);
            assert!(rows[0].get("last_prompt").is_none(), "{wake}");
            let text = rows.to_string();
            assert!(!text.contains("secret") && !text.contains("muse"), "{text}");
        }
        for ordinary in [
            "[tend:req_1] Task from codex@%1. Claim once for instructions",
            "[tend:req_1] Completed reply from codex@%152 is ready.",
            "check the external API docs",
        ] {
            assert!(
                !crate::collaboration::external_wake_prompt(ordinary),
                "{ordinary}"
            );
        }
    }

    #[tokio::test]
    async fn prompt_retry_preserves_history_and_stopped_state() {
        let store = Store::shared();
        let at = datetime!(2026-04-24 12:00:00 UTC);
        let mut prompts = store.subscribe_prompts();
        let prompt = AgentEvent::PromptSubmitted {
            id: id("retry"),
            prompt: "hello".into(),
            at,
        };
        store.apply(&prompt).await;
        store.apply(&prompt).await;
        assert_eq!(store.history().len().await, 1);
        assert_eq!(prompts.try_recv().unwrap().prompt, "hello");
        assert!(prompts.try_recv().is_err());
        let stopped_at = at + time::Duration::seconds(1);
        store
            .apply(&AgentEvent::SessionEnded {
                id: id("retry"),
                at: stopped_at,
            })
            .await;
        store.apply(&prompt).await;
        let agent = store.by_session("retry").await.unwrap();
        assert_eq!(agent.state, AgentState::Stopped);
        assert_eq!(agent.state_entered_at, stopped_at);
        assert_eq!(agent.last_activity_at, stopped_at);
        assert_eq!(agent.last_prompt.as_deref(), Some("hello"));
        // Distinct submissions within the same coarse clock tick are valid.
        store
            .apply(&AgentEvent::PromptSubmitted {
                id: id("retry"),
                prompt: "equal timestamp".into(),
                at: stopped_at,
            })
            .await;
        assert_eq!(
            store.by_session("retry").await.unwrap().state,
            AgentState::Working
        );
        // A genuinely newer submission still starts another turn.
        store
            .apply(&AgentEvent::PromptSubmitted {
                id: id("retry"),
                prompt: "next turn".into(),
                at: stopped_at + time::Duration::seconds(1),
            })
            .await;
        assert_eq!(
            store.by_session("retry").await.unwrap().state,
            AgentState::Working
        );
    }

    #[tokio::test]
    async fn prompt_ordering_ignores_daemon_clock_transitions() {
        for observed_event in [false, true] {
            let store = Store::shared();
            let at = OffsetDateTime::now_utc() - time::Duration::seconds(10);
            store
                .apply(&AgentEvent::PromptSubmitted {
                    id: id("clock"),
                    prompt: "first".into(),
                    at,
                })
                .await;
            if observed_event {
                store
                    .apply_observed(
                        &AgentEvent::SessionEnded {
                            id: id("clock"),
                            at: OffsetDateTime::now_utc(),
                        },
                        StateSource::PaneInventory,
                    )
                    .await;
            } else {
                let agent = store.by_session("clock").await.unwrap();
                store.mark_drained_if_unchanged(&agent).await;
            }
            let stopped = store.by_session("clock").await.unwrap();
            assert_eq!(stopped.state, AgentState::Stopped);
            assert_eq!(stopped.last_event_at, Some(at));
            let next_at = at + time::Duration::milliseconds(1);
            assert!(next_at < stopped.state_entered_at);
            store
                .apply(&AgentEvent::PromptSubmitted {
                    id: id("clock"),
                    prompt: "real new prompt".into(),
                    at: next_at,
                })
                .await;
            let resumed = store.by_session("clock").await.unwrap();
            assert_eq!(resumed.state, AgentState::Working);
            assert_eq!(resumed.last_event_at, Some(next_at));
        }
    }

    #[tokio::test]
    async fn equal_timestamp_replays_are_suppressed_across_intervening_prompts() {
        let store = Store::shared();
        let at = datetime!(2026-04-24 12:00:00 UTC);
        let first = AgentEvent::PromptSubmitted {
            id: id("tick"),
            prompt: "first".into(),
            at,
        };
        store.apply(&first).await;
        store
            .apply(&AgentEvent::PromptSubmitted {
                id: id("tick"),
                prompt: "second".into(),
                at,
            })
            .await;
        store
            .apply(&AgentEvent::SessionEnded { id: id("tick"), at })
            .await;
        let mut prompts = store.subscribe_prompts();
        store.apply(&first).await;
        let agent = store.by_session("tick").await.unwrap();
        assert_eq!(agent.state, AgentState::Stopped);
        assert_eq!(agent.last_prompt.as_deref(), Some("second"));
        assert!(prompts.try_recv().is_err());
        assert_eq!(store.history().len().await, 2);
    }

    #[tokio::test]
    async fn adapter_watermark_survives_snapshot_and_ignores_old_events() {
        let store = Store::shared();
        let at = datetime!(2026-04-24 12:00:00 UTC);
        store
            .apply(&AgentEvent::SessionEnded {
                id: id("snapshot"),
                at,
            })
            .await;
        // An older event must not roll back the watermark.
        store
            .apply(&AgentEvent::Started {
                id: id("snapshot"),
                at: at - time::Duration::seconds(1),
            })
            .await;
        let serialized = serde_json::to_vec(&store.snapshot().await).unwrap();
        let restored = Store::shared();
        restored
            .hydrate(serde_json::from_slice(&serialized).unwrap())
            .await;
        assert_eq!(
            restored.by_session("snapshot").await.unwrap().last_event_at,
            Some(at)
        );
        restored
            .apply(&AgentEvent::PromptSubmitted {
                id: id("snapshot"),
                prompt: "too old".into(),
                at: at - time::Duration::milliseconds(1),
            })
            .await;
        assert!(restored
            .by_session("snapshot")
            .await
            .unwrap()
            .last_prompt
            .is_none());
        let mut legacy = serde_json::to_value(&store.snapshot().await).unwrap();
        legacy[0].as_object_mut().unwrap().remove("last_event_at");
        let legacy: Vec<Agent> = serde_json::from_value(legacy).unwrap();
        assert_eq!(legacy[0].last_event_at, None);
    }

    #[test]
    fn stale_codex_prompt_preserves_quota_error_and_pending_command() {
        let at = datetime!(2026-04-24 12:00:00 UTC);
        let mut agent = stored_agent("retry", AgentKind::Codex, AgentState::Error, None);
        agent.last_event_at = Some(at + time::Duration::seconds(1));
        agent.rate_limit_source = Some(RateLimitSource::Statusline);
        agent.pending_command = Some("pending".into());
        let event = AgentEvent::PromptSubmitted {
            id: id("retry"),
            prompt: "old".into(),
            at,
        };
        let effect = mutate_for_event(&mut agent, &event, event.id(), at, false);
        assert!(effect.prompt_record.is_none());
        assert!(!effect.touches_activity);
        assert!(!effect.asserted, "a stale prompt claims no state");
        assert_eq!(agent.state, AgentState::Error);
        assert_eq!(agent.rate_limit_source, Some(RateLimitSource::Statusline));
        assert_eq!(agent.pending_command.as_deref(), Some("pending"));
    }

    #[tokio::test]
    async fn older_prompt_cannot_replace_a_newer_prompt_in_the_same_state() {
        let store = Store::shared();
        let at = datetime!(2026-04-24 12:00:00 UTC);
        for (prompt, seconds) in [("first", 0), ("latest", 2), ("delayed", 1)] {
            store
                .apply(&AgentEvent::PromptSubmitted {
                    id: id("retry"),
                    prompt: prompt.into(),
                    at: at + time::Duration::seconds(seconds),
                })
                .await;
        }
        let agent = store.by_session("retry").await.unwrap();
        assert_eq!(agent.last_prompt.as_deref(), Some("latest"));
        assert_eq!(agent.last_activity_at, at + time::Duration::seconds(2));
        assert_eq!(store.history().len().await, 3);
    }

    #[tokio::test]
    async fn same_state_activity_invalidates_without_synthetic_transitions() {
        let store = Store::shared();
        let now = OffsetDateTime::now_utc();
        store
            .apply(&AgentEvent::Started {
                id: id("updates"),
                at: now,
            })
            .await;
        let event = AgentEvent::PromptSubmitted {
            id: id("updates"),
            at: now,
            prompt: "first".into(),
        };
        store.apply(&event).await;
        let mut changes = store.subscribe_changes();
        let mut transitions = store.subscribe();
        store
            .apply(&AgentEvent::PromptSubmitted {
                id: id("updates"),
                at: now + time::Duration::seconds(1),
                prompt: "second".into(),
            })
            .await;
        assert!(changes.has_changed().unwrap());
        changes.borrow_and_update();
        assert!(matches!(
            transitions.try_recv(),
            Err(broadcast::error::TryRecvError::Empty)
        ));
        assert_eq!(
            store.by_session("updates").await.unwrap().last_activity_at,
            now + time::Duration::seconds(1)
        );
        let heartbeat: AgentEvent = serde_json::from_value(serde_json::json!({
            "type": "heartbeat", "id": id("updates"), "at": "2026-09-09T00:00:00Z"
        }))
        .unwrap();
        store.apply(&heartbeat).await;
        assert!(
            !changes.has_changed().unwrap(),
            "liveness-only heartbeat must not trigger activity refresh"
        );
        let metrics: AgentEvent = serde_json::from_value(serde_json::json!({
            "type": "heartbeat", "id": id("updates"), "at": "2026-09-09T00:00:01Z", "cost_usd": 1.5
        }))
        .unwrap();
        store.apply(&metrics).await;
        assert!(changes.has_changed().unwrap());
        changes.borrow_and_update();
        store.apply(&metrics).await;
        assert!(
            !changes.has_changed().unwrap(),
            "unchanged metrics must not invalidate"
        );
    }

    #[tokio::test]
    async fn register_task_inserts_working_pid_tracked_row() {
        let store = Store::shared();
        let sid = store
            .register_task(
                "game".into(),
                Some(4242),
                Some("/home/u/game".into()),
                None,
                Some("./play.sh".into()),
            )
            .await
            .unwrap();
        assert_eq!(sid, "game");
        let agent = store.by_session("game").await.unwrap();
        assert_eq!(agent.kind, AgentKind::Task);
        assert_eq!(agent.state, AgentState::Working);
        assert_eq!(agent.pid, Some(4242));
        assert_eq!(agent.last_prompt.as_deref(), Some("./play.sh"));
    }

    #[tokio::test]
    async fn real_hook_replaces_surface_bound_task_placeholder() {
        let store = Store::shared();
        let surface = SurfaceRef {
            kind: SurfaceKind::Pty,
            id: "pty-7".into(),
            workspace: None,
        };
        store
            .register_surface_task(
                "codex".into(),
                Some(std::process::id()),
                Some("/repo".into()),
                surface.clone(),
                None,
            )
            .await
            .unwrap();

        store
            .apply(&AgentEvent::Started {
                id: AgentId {
                    tmux_socket: None,
                    kind: AgentKind::Codex,
                    session_id: "codex-runtime-session".into(),
                    surface: Some(surface.clone()),
                    pane: None,
                    cwd: Some("/repo".into()),
                },
                at: OffsetDateTime::now_utc(),
            })
            .await;

        let snapshot = store.snapshot().await;
        assert_eq!(snapshot.len(), 1);
        assert_eq!(snapshot[0].kind, AgentKind::Codex);
        assert_eq!(snapshot[0].session_id, "codex-runtime-session");
        assert_eq!(snapshot[0].surface.as_ref(), Some(&surface));
        assert!(snapshot[0].pid.is_none());
    }

    #[tokio::test]
    async fn register_task_empty_name_falls_back_to_task_pid() {
        let store = Store::shared();
        let sid = store
            .register_task(String::new(), Some(99), None, None, None)
            .await
            .unwrap();
        assert_eq!(sid, "task-99");
    }

    #[tokio::test]
    async fn register_task_refuses_to_clobber_real_agent() {
        let store = Store::shared();
        store
            .apply(&AgentEvent::Started {
                id: AgentId {
                    tmux_socket: None,
                    kind: AgentKind::ClaudeCode,
                    session_id: "claude-1".into(),
                    surface: None,
                    pane: Some("%1".into()),
                    cwd: None,
                },
                at: OffsetDateTime::now_utc(),
            })
            .await;
        // A task registration that collides with the real agent's id is
        // rejected — the real row (kind + pane) must be preserved.
        let err = store
            .register_task("claude-1".into(), Some(123), None, None, None)
            .await;
        assert!(err.is_err());
        let agent = store.by_session("claude-1").await.unwrap();
        assert_eq!(agent.kind, AgentKind::ClaudeCode);
        assert_eq!(agent.pid, None);
    }

    #[tokio::test]
    async fn register_task_disambiguates_duplicate_names() {
        let store = Store::shared();
        // Two `tend run sleep` with distinct pids must coexist, not clobber.
        let a = store
            .register_task("sleep".into(), Some(111), None, None, None)
            .await
            .unwrap();
        let b = store
            .register_task("sleep".into(), Some(222), None, None, None)
            .await
            .unwrap();
        assert_eq!(a, "sleep");
        assert_ne!(a, b);
        assert!(store.by_session(&a).await.is_some());
        assert!(store.by_session(&b).await.is_some());
        // Same pid re-registering is idempotent (same key).
        let a2 = store
            .register_task("sleep".into(), Some(111), None, None, None)
            .await
            .unwrap();
        assert_eq!(a2, "sleep");
    }

    #[tokio::test]
    async fn reap_dead_pids_stops_dead_keeps_alive() {
        let store = Store::shared();
        // A pid that cannot exist (max u32) is dead; our own pid is alive.
        store
            .register_task("dead".into(), Some(u32::MAX), None, None, None)
            .await
            .unwrap();
        store
            .register_task("alive".into(), Some(std::process::id()), None, None, None)
            .await
            .unwrap();
        let flipped = store.reap_dead_pids().await;
        assert_eq!(flipped, 1);
        let dead = store.by_session("dead").await.unwrap();
        assert_eq!(dead.state, AgentState::Stopped);
        // last_activity_at is refreshed so GC measures the TTL from death.
        assert!(dead.last_activity_at >= dead.started_at);
        assert_eq!(
            store.by_session("alive").await.unwrap().state,
            AgentState::Working
        );
        // Idempotent: a second pass flips nothing new.
        assert_eq!(store.reap_dead_pids().await, 0);
    }

    #[cfg(all(unix, not(target_os = "linux")))]
    #[tokio::test]
    async fn reap_dead_pids_keeps_another_users_live_process() {
        let store = Store::shared();
        // pid 1 is root's: signal 0 answers EPERM, which is a live process.
        store
            .register_task("root".into(), Some(1), None, None, None)
            .await
            .unwrap();
        assert_eq!(store.reap_dead_pids().await, 0);
        assert_eq!(
            store.by_session("root").await.unwrap().state,
            AgentState::Working
        );
    }

    #[tokio::test]
    async fn live_orphans_are_capped_newest_first_and_owned_rows_are_spared() {
        let store = Store::shared();
        let base = OffsetDateTime::now_utc() - Duration::from_secs(600);
        let started = |sid: &str, pane: Option<&str>, secs: u64| AgentEvent::Started {
            id: AgentId {
                tmux_socket: None,
                kind: AgentKind::ClaudeCode,
                session_id: sid.into(),
                surface: None,
                pane: pane.map(Into::into),
                cwd: None,
            },
            at: base + Duration::from_secs(secs),
        };
        for (i, sid) in ["h1", "h2", "h3", "h4", "h5"].iter().enumerate() {
            store.apply(&started(sid, None, i as u64 * 10)).await;
        }
        store.apply(&started("paned-old", Some("%1"), 0)).await;

        assert_eq!(store.cap_live_orphans(0).await, 0, "0 disables the cap");
        assert_eq!(store.cap_live_orphans(2).await, 3);
        for sid in ["h1", "h2", "h3"] {
            assert_eq!(
                store.by_session(sid).await.unwrap().state,
                AgentState::Stopped,
                "{sid}"
            );
        }
        for sid in ["h4", "h5", "paned-old"] {
            assert_ne!(
                store.by_session(sid).await.unwrap().state,
                AgentState::Stopped,
                "{sid}"
            );
        }
        assert_eq!(store.cap_live_orphans(2).await, 0, "idempotent");
    }

    #[tokio::test]
    async fn stopped_orphans_are_collected_sooner_than_owned_stopped_rows() {
        let store = Store::shared();
        let at = OffsetDateTime::now_utc();
        for (sid, pane) in [("orphan", None), ("paned", Some("%1".to_owned()))] {
            store
                .apply(&AgentEvent::Started {
                    id: AgentId {
                        tmux_socket: None,
                        kind: AgentKind::Codex,
                        session_id: sid.into(),
                        surface: None,
                        pane,
                        cwd: None,
                    },
                    at,
                })
                .await;
        }
        // Both stopped ten minutes ago: past the orphan TTL, inside the
        // regular one.
        {
            let mut agents = store.agents.write().await;
            for agent in agents.values_mut() {
                agent.state = AgentState::Stopped;
                agent.last_activity_at = at - time::Duration::minutes(10);
            }
        }
        assert_eq!(store.gc(time::Duration::minutes(60)).await, 1);
        assert!(store.by_session("orphan").await.is_none());
        assert!(store.by_session("paned").await.is_some());
    }

    #[tokio::test]
    async fn mark_stale_paneless_stopped_reaps_only_orphan_stale_rows() {
        use crate::event::{SurfaceKind, SurfaceRef};
        let store = Store::shared();
        let old = datetime!(2026-04-24 12:00:00 UTC); // long before "now"
        let fresh = OffsetDateTime::now_utc();

        let started = |sid: &str, pane: Option<String>, surface: Option<SurfaceRef>, at| {
            AgentEvent::Started {
                id: AgentId {
                    tmux_socket: None,
                    kind: AgentKind::Codex,
                    session_id: sid.into(),
                    surface,
                    pane,
                    cwd: None,
                },
                at,
            }
        };

        // Orphan + stale → should flip.
        store.apply(&started("orphan", None, None, old)).await;
        // Orphan but fresh → spared by the age gate.
        store
            .apply(&started("orphan-fresh", None, None, fresh))
            .await;
        // Paneless but surface-tracked → not an orphan, spared.
        store
            .apply(&started(
                "surface",
                None,
                Some(SurfaceRef {
                    kind: SurfaceKind::Pty,
                    id: "s1".into(),
                    workspace: None,
                }),
                old,
            ))
            .await;
        // Has a pane → governed by tmux liveness, spared.
        store
            .apply(&started("paned", Some("%1".into()), None, old))
            .await;

        let flipped = store
            .mark_stale_paneless_stopped(Duration::from_secs(86_400))
            .await;
        assert_eq!(flipped, 1, "only the stale orphan should flip");
        assert_eq!(
            store.by_session("orphan").await.unwrap().state,
            AgentState::Stopped
        );
        assert_ne!(
            store.by_session("orphan-fresh").await.unwrap().state,
            AgentState::Stopped
        );
        assert_ne!(
            store.by_session("surface").await.unwrap().state,
            AgentState::Stopped
        );
        assert_ne!(
            store.by_session("paned").await.unwrap().state,
            AgentState::Stopped
        );

        // Idempotent, and a zero threshold disables the sweep entirely.
        assert_eq!(
            store
                .mark_stale_paneless_stopped(Duration::from_secs(86_400))
                .await,
            0
        );
        store.apply(&started("orphan2", None, None, old)).await;
        assert_eq!(store.mark_stale_paneless_stopped(Duration::ZERO).await, 0);
        assert_ne!(
            store.by_session("orphan2").await.unwrap().state,
            AgentState::Stopped
        );
    }

    #[tokio::test]
    async fn mark_stale_cross_host_ages_out_only_foreign_host_stale_rows() {
        let store = Store::shared();
        let old = datetime!(2026-04-24 12:00:00 UTC); // long before "now"
        let fresh = OffsetDateTime::now_utc();

        let started = |sid: &str, pane: &str, at| AgentEvent::Started {
            id: AgentId {
                tmux_socket: None,
                kind: AgentKind::ClaudeCode,
                session_id: sid.into(),
                surface: None,
                pane: Some(pane.into()),
                cwd: None,
            },
            at,
        };

        // A tmux daemon observing tmux. A stale `herdr:` row is foreign and
        // unobservable ⇒ must age out. A fresh `herdr:` row is spared by the
        // age gate. A stale tmux `%N` row is same-host (governed by reconcile)
        // ⇒ untouched here.
        store.apply(&started("herdr-stale", "herdr:p1", old)).await;
        store
            .apply(&started("herdr-fresh", "herdr:p2", fresh))
            .await;
        store.apply(&started("tmux-stale", "%1", old)).await;

        let flipped = store
            .mark_stale_cross_host_stopped(&[HostKind::Tmux], Duration::from_secs(86_400))
            .await;
        assert_eq!(flipped, 1, "only the stale foreign-host row should flip");
        assert_eq!(
            store.by_session("herdr-stale").await.unwrap().state,
            AgentState::Stopped,
        );
        assert_ne!(
            store.by_session("herdr-fresh").await.unwrap().state,
            AgentState::Stopped,
            "a fresh foreign-host row keeps itself alive via activity",
        );
        assert_ne!(
            store.by_session("tmux-stale").await.unwrap().state,
            AgentState::Stopped,
            "same-host reaping is unchanged — reconcile governs it, not this sweep",
        );

        // Idempotent, and a zero threshold disables the sweep.
        assert_eq!(
            store
                .mark_stale_cross_host_stopped(&[HostKind::Tmux], Duration::from_secs(86_400))
                .await,
            0,
        );
        assert_eq!(
            store
                .mark_stale_cross_host_stopped(&[HostKind::Tmux], Duration::ZERO)
                .await,
            0,
        );
    }

    #[tokio::test]
    async fn mark_stale_cross_host_spares_rows_of_an_observed_host() {
        // A herdr daemon observing herdr must NOT age out its own `herdr:`
        // rows even when stale — reconcile governs same-host liveness.
        let store = Store::shared();
        let old = datetime!(2026-04-24 12:00:00 UTC);
        store
            .apply(&AgentEvent::Started {
                id: AgentId {
                    tmux_socket: None,
                    kind: AgentKind::ClaudeCode,
                    session_id: "herdr-own".into(),
                    surface: None,
                    pane: Some("herdr:p9".into()),
                    cwd: None,
                },
                at: old,
            })
            .await;
        let flipped = store
            .mark_stale_cross_host_stopped(&[HostKind::Herdr], Duration::from_secs(86_400))
            .await;
        assert_eq!(flipped, 0);
        assert_ne!(
            store.by_session("herdr-own").await.unwrap().state,
            AgentState::Stopped,
        );
    }

    #[tokio::test]
    async fn native_surface_reconciliation_distinguishes_missing_exited_and_failed_lookups() {
        let store = Store::shared();
        let old = OffsetDateTime::now_utc() - time::Duration::days(2);
        let mut rows = Vec::new();
        for sid in ["missing", "exited", "running", "failed", "foreign", "paned"] {
            let mut row = stored_agent(sid, AgentKind::Codex, AgentState::Idle, None);
            row.last_activity_at = old;
            row.pane = (sid == "paned").then(|| "%123".into());
            row.surface = Some(SurfaceRef {
                kind: if sid == "foreign" {
                    crate::event::SurfaceKind::Tmux
                } else {
                    crate::event::SurfaceKind::Pty
                },
                id: sid.into(),
                workspace: None,
            });
            rows.push(row);
        }
        store.hydrate(rows).await;
        let lookup = |id: &str| match id {
            "missing" => Ok(None),
            "exited" => Ok(Some(false)),
            "running" => Ok(Some(true)),
            "failed" => Err(crate::session::SessionError::Pty("unavailable".into())),
            other => panic!("must not observe another owner's surface: {other}"),
        };
        assert_eq!(store.reconcile_native_surfaces(lookup).await, 2);
        let missing = store.by_session("missing").await.unwrap();
        assert_eq!(missing.state, AgentState::Stopped);
        assert!(missing.surface.is_none());
        assert_eq!(missing.last_activity_at, old);
        let exited = store.by_session("exited").await.unwrap();
        assert_eq!(exited.state, AgentState::Stopped);
        assert!(
            exited.surface.is_some(),
            "retained output remains accessible"
        );
        for sid in ["running", "failed", "foreign", "paned"] {
            let row = store.by_session(sid).await.unwrap();
            assert_eq!(row.state, AgentState::Idle);
            assert!(row.surface.is_some());
        }
        assert_eq!(store.reconcile_native_surfaces(lookup).await, 0);
        assert_eq!(store.prune_orphans(OffsetDateTime::now_utc()).await, 1);
        assert!(store.by_session("missing").await.is_none());
        assert!(store.by_session("failed").await.is_some());
    }

    #[tokio::test]
    async fn missing_native_surface_keeps_a_surviving_pid_task_alive() {
        let store = Store::shared();
        let mut row = stored_agent("survivor", AgentKind::Task, AgentState::Idle, None);
        row.pane = None;
        row.pid = Some(std::process::id());
        row.surface = Some(SurfaceRef {
            kind: crate::event::SurfaceKind::Pty,
            id: "pty:old-daemon".into(),
            workspace: None,
        });
        store.hydrate(vec![row]).await;
        assert_eq!(store.reconcile_native_surfaces(|_| Ok(None)).await, 1);
        let row = store.by_session("survivor").await.unwrap();
        assert_eq!(row.state, AgentState::Idle);
        assert!(row.surface.is_none());
        assert_eq!(store.prune_orphans(OffsetDateTime::now_utc()).await, 0);
    }

    /// Replace `key`'s row with a new incarnation on the same pid, as a
    /// re-registration after the OS reused the pid would.
    async fn reregister_same_pid(store: &Store, key: &str) {
        let mut agents = store.agents.write().await;
        let mut row = agents.get(key).unwrap().clone();
        row.started_at += time::Duration::seconds(1);
        row.state = AgentState::Working;
        agents.insert(key.into(), row);
    }

    #[tokio::test]
    async fn reaping_skips_a_row_re_registered_on_a_reused_pid_after_the_probe() {
        let store = Store::shared();
        store
            .register_task("task".into(), Some(u32::MAX), None, None, None)
            .await
            .unwrap();
        let probes = store
            .probe_pids(|agent| agent.state != AgentState::Stopped)
            .await;
        assert!(!probes["task"].alive);
        // Between probe and apply, a new process takes the pid and the key.
        reregister_same_pid(&store, "task").await;
        assert_eq!(store.apply_dead_pids(&probes).await, 0);
        assert_eq!(
            store.by_session("task").await.unwrap().state,
            AgentState::Working
        );
        // Its own probe still reaps it once its pid is gone.
        assert_eq!(store.reap_dead_pids().await, 1);
    }

    #[tokio::test]
    async fn native_reconciliation_skips_a_row_re_registered_on_a_reused_pid() {
        let store = Store::shared();
        let mut row = stored_agent("pty-task", AgentKind::Task, AgentState::Idle, None);
        row.pane = None;
        row.pid = Some(u32::MAX);
        row.surface = Some(SurfaceRef {
            kind: crate::event::SurfaceKind::Pty,
            id: "pty:gone".into(),
            workspace: None,
        });
        store.hydrate(vec![row]).await;
        let probes = store.probe_pids(is_native_surface_row).await;
        assert!(!probes["pty-task"].alive);
        reregister_same_pid(&store, "pty-task").await;
        assert_eq!(store.apply_native_surfaces(&probes, |_| Ok(None)).await, 0);
        let row = store.by_session("pty-task").await.unwrap();
        assert_eq!(row.state, AgentState::Working);
        assert!(row.surface.is_some());
    }

    #[tokio::test]
    async fn prune_orphans_deletes_only_stale_ownerless_rows() {
        let store = Store::shared();
        let old = datetime!(2026-04-24 12:00:00 UTC);
        let fresh = OffsetDateTime::now_utc();
        let codex = |sid: &str, pane: Option<String>, at| AgentEvent::Started {
            id: AgentId {
                tmux_socket: None,
                kind: AgentKind::Codex,
                session_id: sid.into(),
                surface: None,
                pane,
                cwd: None,
            },
            at,
        };
        store.apply(&codex("ghost", None, old)).await; // orphan + stale → gone
        store.apply(&codex("live", None, fresh)).await; // orphan but fresh → kept
        store.apply(&codex("paned", Some("%1".into()), old)).await; // has pane → kept

        // Cutoff one hour ago: deletes the stale orphan, spares the fresh one.
        let cutoff = OffsetDateTime::now_utc() - Duration::from_secs(3600);
        let removed = store.prune_orphans(cutoff).await;
        assert_eq!(removed, 1);
        assert!(store.by_session("ghost").await.is_none());
        assert!(store.by_session("live").await.is_some());
        assert!(store.by_session("paned").await.is_some());
    }

    #[tokio::test]
    async fn reconcile_never_reaps_pid_tracked_rows() {
        let store = Store::shared();
        // Pid-tracked task carrying a pane id that is NOT in the live set.
        store
            .register_task(
                "task".into(),
                Some(std::process::id()),
                None,
                Some("%999".into()),
                None,
            )
            .await
            .unwrap();
        // Reconcile against an empty live-pane set — a normal pane agent
        // would be reaped, but the pid-tracked row must survive.
        let report = store.reconcile(&[]).await;
        assert_eq!(report.stale_panes_reaped, 0);
        assert!(store.by_session("task").await.is_some());
    }

    /// After a multiplexer restart a dead session's old pane id can name an
    /// unrelated pane. A row whose scanned pane has run no agent process for
    /// the idle floor is stopped; everything short of that evidence is kept.
    #[tokio::test]
    async fn rows_on_panes_without_an_agent_process_are_stopped_after_the_idle_floor() {
        let store = Store::shared();
        let long_ago = OffsetDateTime::now_utc() - time::Duration::hours(3);
        let recent = OffsetDateTime::now_utc() - time::Duration::minutes(5);
        let started = |sid: &str, pane: &str, at| AgentEvent::Started {
            id: AgentId {
                tmux_socket: None,
                kind: AgentKind::ClaudeCode,
                session_id: sid.into(),
                surface: None,
                pane: Some(pane.into()),
                cwd: None,
            },
            at,
        };
        store.apply(&started("dead", "rmux:%67", long_ago)).await;
        store.apply(&started("alive", "rmux:%68", long_ago)).await;
        store.apply(&started("fresh", "rmux:%69", recent)).await;
        store
            .apply(&started("unscanned", "rmux:%70", long_ago))
            .await;
        // #242: a live agent behind a wrapper has no process *named* like
        // an agent, but the multiplexer reports the wrapper, not a shell.
        store.apply(&started("wrapped", "rmux:%71", long_ago)).await;
        let shell_only = WorkloadSummary {
            shell_count: 1,
            ..WorkloadSummary::default()
        };
        let with_agent = WorkloadSummary {
            primary_pid: Some(42),
            ..WorkloadSummary::default()
        };
        let by_pane = HashMap::from([
            ("rmux:%67".to_string(), shell_only.clone()),
            ("rmux:%68".to_string(), with_agent),
            ("rmux:%69".to_string(), shell_only.clone()),
            ("rmux:%71".to_string(), shell_only),
        ]);
        let foreground = HashMap::from([
            ("rmux:%67".to_string(), "zsh".to_string()),
            ("rmux:%68".to_string(), "claude".to_string()),
            ("rmux:%69".to_string(), "zsh".to_string()),
            ("rmux:%71".to_string(), "aas".to_string()),
        ]);
        let floor = Duration::from_secs(60 * 60);
        let complete = [HostKind::Rmux];
        assert_eq!(
            store
                .stop_rows_without_agent_process(&by_pane, &foreground, &[], &complete, floor)
                .await,
            1
        );
        let snap = store.snapshot().await;
        let of = |sid: &str| snap.iter().find(|a| a.session_id == sid).unwrap().state;
        assert_eq!(of("dead"), AgentState::Stopped);
        assert_ne!(
            of("alive"),
            AgentState::Stopped,
            "an agent process runs there"
        );
        assert_ne!(of("fresh"), AgentState::Stopped, "inside the idle floor");
        assert_ne!(
            of("unscanned"),
            AgentState::Stopped,
            "no evidence this tick"
        );
        assert_ne!(
            of("wrapped"),
            AgentState::Stopped,
            "a heuristic alone never stops a hooked row"
        );
        assert_eq!(
            snap.iter()
                .find(|a| a.session_id == "dead")
                .unwrap()
                .state_source
                .unwrap()
                .source,
            crate::provenance::StateSource::PaneInventory
        );
        // Not repeated once stopped, and an incomplete host is left alone.
        assert_eq!(
            store
                .stop_rows_without_agent_process(
                    &by_pane,
                    &foreground,
                    &[],
                    &[HostKind::Tmux],
                    floor
                )
                .await,
            0
        );
    }

    /// A pane the multiplexer reports dead (`remain-on-exit` kept it after
    /// the agent quit) ran no agent: its row stops even though the pane's
    /// foreground is the launcher (`env`, `export`), not a shell, and a stale
    /// or reused pid left a workload behind. Only that exact pane on that
    /// exact socket counts, and the idle floor still holds.
    #[tokio::test]
    async fn a_row_on_a_dead_pane_stops_as_an_exited_agent() {
        let store = Store::shared();
        let long_ago = OffsetDateTime::now_utc() - time::Duration::hours(3);
        let recent = OffsetDateTime::now_utc() - time::Duration::minutes(5);
        let socket = "/tmp/rmux-test/default";
        let started = |sid: &str, pane: &str, socket: Option<&str>, at| AgentEvent::Started {
            id: AgentId {
                tmux_socket: socket.map(Into::into),
                kind: AgentKind::Codex,
                session_id: sid.into(),
                surface: None,
                pane: Some(pane.into()),
                cwd: None,
            },
            at,
        };
        for (sid, pane, socket, at) in [
            ("quit", "rmux:%419", socket, long_ago),
            ("just-quit", "rmux:%420", socket, recent),
            (
                "other-server",
                "rmux:%421",
                "/tmp/rmux-test/other",
                long_ago,
            ),
            ("live", "rmux:%422", socket, long_ago),
        ] {
            store.apply(&started(sid, pane, Some(socket), at)).await;
        }
        let reused = WorkloadSummary {
            primary_pid: Some(42),
            ..WorkloadSummary::default()
        };
        let by_pane = HashMap::from([
            ("rmux:%419".to_string(), reused.clone()),
            ("rmux:%420".to_string(), WorkloadSummary::default()),
            ("rmux:%421".to_string(), WorkloadSummary::default()),
            ("rmux:%422".to_string(), WorkloadSummary::default()),
        ]);
        let foreground = HashMap::from([
            ("rmux:%419".to_string(), "export".to_string()),
            ("rmux:%420".to_string(), "export".to_string()),
            ("rmux:%421".to_string(), "env".to_string()),
            ("rmux:%422".to_string(), "env".to_string()),
        ]);
        let dead = vec![
            ("rmux:%419".to_string(), Some(socket.to_string())),
            ("rmux:%420".to_string(), Some(socket.to_string())),
            // The same id on another server is a different pane.
            ("rmux:%421".to_string(), Some(socket.to_string())),
        ];
        let floor = Duration::from_secs(60 * 60);
        // Not dead: without the multiplexer's word, `env` in the foreground
        // is no evidence, as before.
        assert_eq!(
            store
                .stop_rows_without_agent_process(
                    &by_pane,
                    &foreground,
                    &[],
                    &[HostKind::Rmux],
                    floor
                )
                .await,
            0
        );
        // A host that did not answer completely governs nothing.
        assert_eq!(
            store
                .stop_rows_without_agent_process(
                    &by_pane,
                    &foreground,
                    &dead,
                    &[HostKind::Tmux],
                    floor
                )
                .await,
            0
        );
        assert_eq!(
            store
                .stop_rows_without_agent_process(
                    &by_pane,
                    &foreground,
                    &dead,
                    &[HostKind::Rmux],
                    floor
                )
                .await,
            1
        );
        let snap = store.snapshot().await;
        let of = |sid: &str| snap.iter().find(|a| a.session_id == sid).unwrap();
        assert_eq!(of("quit").state, AgentState::Stopped);
        assert_eq!(
            of("quit").state_source.unwrap().source,
            crate::provenance::StateSource::PaneInventory
        );
        assert_eq!(of("quit").pane.as_deref(), Some("rmux:%419"), "pane kept");
        assert_ne!(of("just-quit").state, AgentState::Stopped, "idle floor");
        assert_ne!(of("other-server").state, AgentState::Stopped);
        assert_ne!(of("live").state, AgentState::Stopped);
    }

    #[tokio::test]
    async fn update_workloads_refreshes_metadata_without_touching_activity() {
        let store = Store::shared();
        let at = datetime!(2026-05-10 12:00:00 UTC);
        store
            .apply(&AgentEvent::Started {
                id: AgentId {
                    tmux_socket: None,
                    kind: AgentKind::ClaudeCode,
                    session_id: "agent".into(),
                    surface: None,
                    pane: Some("%1".into()),
                    cwd: None,
                },
                at,
            })
            .await;

        let mut by_pane = HashMap::new();
        by_pane.insert(
            "%1".to_string(),
            WorkloadSummary {
                primary_pid: Some(20),
                process_count: 2,
                shell_count: 1,
                subagent_count: 0,
                helper_count: 1,
                preview: Vec::new(),
            },
        );

        assert_eq!(store.update_workloads(&by_pane, &[HostKind::Tmux]).await, 1);
        let snap = store.snapshot().await;
        assert_eq!(snap[0].workload.shell_count, 1);
        assert_eq!(snap[0].workload.process_count, 2);
        assert_eq!(snap[0].last_activity_at, at);

        assert_eq!(store.update_workloads(&by_pane, &[HostKind::Tmux]).await, 0);
        assert_eq!(
            store
                .update_workloads(&HashMap::new(), &[HostKind::Tmux])
                .await,
            1
        );
        assert!(store.snapshot().await[0].workload.is_empty());
    }

    /// Fix 3: when only some hosts are observed complete this tick, the
    /// workload update must govern only the complete hosts' rows. A tmux row
    /// (complete) updates from the scan; a herdr row (incomplete this tick, so
    /// `Herdr` absent from `complete_kinds`) keeps its previous workload
    /// instead of being reset to the default by a scan that never covered herdr.
    #[tokio::test]
    async fn update_workloads_governs_only_complete_hosts() {
        let store = Store::shared();
        let at = datetime!(2026-05-10 12:00:00 UTC);
        let started = |sid: &str, pane: &str| AgentEvent::Started {
            id: AgentId {
                tmux_socket: None,
                kind: AgentKind::ClaudeCode,
                session_id: sid.into(),
                surface: None,
                pane: Some(pane.into()),
                cwd: None,
            },
            at,
        };
        store.apply(&started("tmux-row", "%1")).await;
        store.apply(&started("herdr-row", "herdr:p1")).await;

        let wl = |n: u16| WorkloadSummary {
            primary_pid: Some(20),
            process_count: n,
            shell_count: 1,
            subagent_count: 0,
            helper_count: 0,
            preview: Vec::new(),
        };

        // Seed both rows with a non-default workload (as a prior complete tick
        // would have), so a wrongful reset is observable.
        let mut seed = HashMap::new();
        seed.insert("%1".to_string(), wl(2));
        seed.insert("herdr:p1".to_string(), wl(3));
        assert_eq!(
            store
                .update_workloads(&seed, &[HostKind::Tmux, HostKind::Herdr])
                .await,
            2
        );

        // Now only tmux is complete; the scan map covers only tmux panes.
        let mut tmux_scan = HashMap::new();
        tmux_scan.insert("%1".to_string(), wl(5));
        let changed = store.update_workloads(&tmux_scan, &[HostKind::Tmux]).await;

        assert_eq!(changed, 1, "only the tmux row's workload changes");
        let snap = store.snapshot().await;
        let tmux = snap.iter().find(|a| a.session_id == "tmux-row").unwrap();
        let herdr = snap.iter().find(|a| a.session_id == "herdr-row").unwrap();
        assert_eq!(tmux.workload.process_count, 5, "tmux row updated");
        assert_eq!(
            herdr.workload.process_count, 3,
            "herdr row (incomplete this tick) keeps its previous workload",
        );
    }

    #[tokio::test]
    async fn reconcile_keeps_task_and_agent_sharing_a_pane() {
        // Regression: a Task that carries a `--pane` must NOT be deduped
        // against the real agent owning that pane — both must survive.
        let store = Store::shared();
        store
            .apply(&AgentEvent::Started {
                id: AgentId {
                    tmux_socket: None,
                    kind: AgentKind::ClaudeCode,
                    session_id: "agent".into(),
                    surface: None,
                    pane: Some("%1".into()),
                    cwd: None,
                },
                at: OffsetDateTime::now_utc(),
            })
            .await;
        store
            .register_task(
                "task".into(),
                Some(std::process::id()),
                None,
                Some("%1".into()),
                None,
            )
            .await
            .unwrap();
        let pane = PaneInfo {
            dead: None,
            server_started_at: None,
            session_group: None,
            agent_program: None,
            worker_launch_id: None,
            worker_input_readiness: None,
            agent_role: None,
            agent_alias: None,
            workspace_id: None,
            work_id: None,
            socket: None,
            pane_id: "%1".into(),
            session_id: String::new(),
            session: "s".into(),
            window_id: String::new(),
            window_name: String::new(),
            window_index: "0".into(),
            pane_index: "0".into(),
            tty: String::new(),
            current_command: "claude".into(),
            title: String::new(),
            pane_pid: 0,
            current_path: String::new(),
        };
        store.reconcile(std::slice::from_ref(&pane)).await;
        assert!(store.by_session("agent").await.is_some());
        assert!(store.by_session("task").await.is_some());
    }

    #[tokio::test]
    async fn stuck_idle_sweep_never_demotes_tasks() {
        let store = Store::shared();
        store
            .register_task("task".into(), Some(std::process::id()), None, None, None)
            .await
            .unwrap();
        // A 1ns threshold makes everything "stuck"; the task must stay Working.
        let flipped = store
            .mark_stuck_idle_from(AgentState::Working, std::time::Duration::from_nanos(1))
            .await;
        assert_eq!(flipped, 0);
        assert_eq!(
            store.by_session("task").await.unwrap().state,
            AgentState::Working
        );
    }

    #[tokio::test]
    async fn hydrate_downgrades_legacy_claude_idle_prompt_waiting_input() {
        let store = Store::shared();
        store
            .hydrate(vec![stored_agent(
                "legacy-idle",
                AgentKind::ClaudeCode,
                AgentState::WaitingInput,
                Some(CLAUDE_IDLE_PROMPT_NOTIFICATION),
            )])
            .await;

        let agent = store.by_session("legacy-idle").await.unwrap();
        assert_eq!(agent.state, AgentState::Idle);
        assert_eq!(
            agent.last_notification.as_deref(),
            Some(CLAUDE_IDLE_PROMPT_NOTIFICATION)
        );
    }

    #[tokio::test]
    async fn hydrate_preserves_real_waiting_input_notifications() {
        let store = Store::shared();
        store
            .hydrate(vec![stored_agent(
                "permission",
                AgentKind::ClaudeCode,
                AgentState::WaitingInput,
                Some("permission required"),
            )])
            .await;

        assert_eq!(
            store.by_session("permission").await.unwrap().state,
            AgentState::WaitingInput
        );
    }

    #[tokio::test]
    async fn a_newer_prompt_drops_a_launch_notice_but_not_other_notices() {
        let store = Store::shared();
        let now = datetime!(2026-11-23 12:00:00 UTC);
        let note = |session: &str, message: &str| AgentEvent::NotificationFired {
            id: id(session),
            level: NotificationLevel::NeedsInput,
            message: message.into(),
            at: now,
        };
        let prompt = |session: &str| AgentEvent::PromptSubmitted {
            id: id(session),
            prompt: "try again".into(),
            at: now + time::Duration::seconds(10),
        };
        for session in ["launch", "question"] {
            store
                .apply(&AgentEvent::Started {
                    id: id(session),
                    at: now,
                })
                .await;
        }
        store
            .apply(&note(
                "launch",
                "did not start: the account is not signed in",
            ))
            .await;
        store
            .apply(&note("question", "Where should it live?"))
            .await;
        store.apply(&prompt("launch")).await;
        store.apply(&prompt("question")).await;
        assert_eq!(
            store.by_session("launch").await.unwrap().last_notification,
            None
        );
        assert_eq!(
            store
                .by_session("question")
                .await
                .unwrap()
                .last_notification
                .as_deref(),
            Some("Where should it live?")
        );
    }

    #[tokio::test]
    async fn tool_started_recovers_from_waiting_input() {
        // Codex permission-grant scenario: Notification flips the row
        // to WaitingInput, user grants, the next tool runs, and
        // ToolStarted should auto-recover the row to Working without
        // needing the timeout sweep.
        let store = Store::shared();
        let now = datetime!(2026-05-05 12:00:00 UTC);
        store
            .apply(&AgentEvent::Started {
                id: id("c"),
                at: now,
            })
            .await;
        store
            .apply(&AgentEvent::NotificationFired {
                id: id("c"),
                level: NotificationLevel::NeedsInput,
                message: "permission".into(),
                at: now,
            })
            .await;
        assert_eq!(
            store.by_session("c").await.unwrap().state,
            AgentState::WaitingInput
        );

        store
            .apply(&AgentEvent::ToolStarted {
                id: id("c"),
                tool: "Bash".into(),
                subagent: None,
                command: None,
                at: now,
            })
            .await;
        assert_eq!(
            store.by_session("c").await.unwrap().state,
            AgentState::Working,
            "ToolStarted should recover WaitingInput → Working"
        );
    }

    #[tokio::test]
    async fn a_shell_call_records_its_command_until_the_call_ends() {
        let store = Store::shared();
        let now = datetime!(2026-05-05 12:00:00 UTC);
        let bash = |command: Option<&str>| AgentEvent::ToolStarted {
            id: id("p"),
            tool: "Bash".into(),
            subagent: None,
            command: command.map(str::to_string),
            at: now,
        };
        store.apply(&bash(Some("npm test"))).await;
        assert_eq!(
            store
                .by_session("p")
                .await
                .unwrap()
                .pending_command
                .as_deref(),
            Some("npm test")
        );
        // The next call replaces it, even one that reports no command.
        store.apply(&bash(None)).await;
        assert_eq!(store.by_session("p").await.unwrap().pending_command, None);
        store.apply(&bash(Some("cargo test"))).await;
        store
            .apply(&AgentEvent::ToolCompleted {
                id: id("p"),
                tool: "Bash".into(),
                success: true,
                at: now,
            })
            .await;
        assert_eq!(store.by_session("p").await.unwrap().pending_command, None);
    }

    #[tokio::test]
    async fn task_tool_tracks_subagents_as_first_class_rows() {
        let store = Store::shared();
        let now = datetime!(2026-05-05 12:00:00 UTC);
        store
            .apply(&AgentEvent::Started {
                id: id("c"),
                at: now,
            })
            .await;

        let spawn = |kind: &str| AgentEvent::ToolStarted {
            id: id("c"),
            tool: "Task".into(),
            subagent: Some(crate::event::SubagentSpec {
                kind: kind.into(),
                description: None,
            }),
            command: None,
            at: now,
        };
        store.apply(&spawn("Explore")).await;
        store.apply(&spawn("general-purpose")).await;

        let a = store.by_session("c").await.unwrap();
        assert_eq!(a.subagents.len(), 2, "both Task children are tracked");
        assert_eq!(a.subagents[0].kind, "Explore");
        assert_eq!(a.subagents[1].kind, "general-purpose");

        // A completed Task retires the oldest in-flight subagent (FIFO).
        store
            .apply(&AgentEvent::ToolCompleted {
                id: id("c"),
                tool: "Task".into(),
                success: true,
                at: now,
            })
            .await;
        let a = store.by_session("c").await.unwrap();
        assert_eq!(a.subagents.len(), 1);
        assert_eq!(a.subagents[0].kind, "general-purpose");

        // A non-Task completion leaves the subagent list untouched.
        store
            .apply(&AgentEvent::ToolCompleted {
                id: id("c"),
                tool: "Bash".into(),
                success: true,
                at: now,
            })
            .await;
        assert_eq!(store.by_session("c").await.unwrap().subagents.len(), 1);

        // Turn end clears any stragglers so an idle row never shows phantoms.
        store
            .apply(&AgentEvent::TurnStopped {
                id: id("c"),
                response: Some("done".into()),
                recap: None,
                ai_title: None,
                last_input: None,
                background: None,
                idle_confirmed: false,
                at: now,
            })
            .await;
        assert!(store.by_session("c").await.unwrap().subagents.is_empty());
    }

    #[tokio::test]
    async fn a_launched_subagent_stays_until_its_own_turn_stops() {
        let store = Store::shared();
        let start = datetime!(2026-12-30 12:00:00 UTC);
        let at = |secs| start + time::Duration::seconds(secs);
        store
            .apply(&AgentEvent::Started {
                id: id("c"),
                at: start,
            })
            .await;
        store
            .apply(&AgentEvent::PromptSubmitted {
                id: id("c"),
                prompt: "go".into(),
                at: at(20),
            })
            .await;
        store
            .apply(&AgentEvent::ToolStarted {
                id: id("c"),
                tool: "Agent".into(),
                subagent: Some(crate::event::SubagentSpec {
                    kind: "Explore".into(),
                    description: None,
                }),
                command: None,
                at: at(21),
            })
            .await;
        store
            .apply(&AgentEvent::ToolCompleted {
                id: id("c"),
                tool: crate::adapters::claude::SUBAGENT_LAUNCHED.into(),
                success: true,
                at: at(22),
            })
            .await;
        assert_eq!(store.by_session("c").await.unwrap().subagents.len(), 1);

        // The earlier turn's stop arrives late, then this turn's own.
        for (secs, agents, left) in [(10, 0, 1), (30, 1, 0)] {
            store
                .apply(&AgentEvent::TurnStopped {
                    id: id("c"),
                    response: Some("done".into()),
                    recap: None,
                    ai_title: None,
                    last_input: None,
                    background: Some(BackgroundWork {
                        agents,
                        ..Default::default()
                    }),
                    idle_confirmed: false,
                    at: at(secs),
                })
                .await;
            let row = store.by_session("c").await.unwrap();
            assert_eq!(row.subagents.len(), left, "stop at {secs}s");
        }
        // The subagent that goes on is counted, not named.
        let row = store.by_session("c").await.unwrap();
        assert_eq!(row.background.map(|work| work.agents), Some(1));
    }

    #[tokio::test]
    async fn tool_completed_recovers_from_waiting_input() {
        // Generic Notification flow (e.g., free-text permission prompt):
        // NeedsInput lands the row in WaitingInput; the matching
        // PostToolUse → ToolCompleted should flip the row back to
        // Working.
        let store = Store::shared();
        let now = datetime!(2026-05-05 12:00:00 UTC);
        store
            .apply(&AgentEvent::Started {
                id: id("c"),
                at: now,
            })
            .await;
        store
            .apply(&AgentEvent::NotificationFired {
                id: id("c"),
                level: NotificationLevel::NeedsInput,
                message: "ask".into(),
                at: now,
            })
            .await;
        assert_eq!(
            store.by_session("c").await.unwrap().state,
            AgentState::WaitingInput
        );

        store
            .apply(&AgentEvent::ToolCompleted {
                id: id("c"),
                tool: "AskUserQuestion".into(),
                success: true,
                at: now,
            })
            .await;
        assert_eq!(
            store.by_session("c").await.unwrap().state,
            AgentState::Working,
            "ToolCompleted should recover WaitingInput → Working"
        );
    }

    #[tokio::test]
    async fn tool_completed_recovers_from_waiting_choice() {
        // Claude AskUserQuestion scenario: PreToolUse routes through
        // NotificationFired { NeedsChoice } so the row reads
        // WaitingChoice while the menu is up; the matching PostToolUse
        // → ToolCompleted lands when the user picks an option and
        // should flip the row back to Working.
        let store = Store::shared();
        let now = datetime!(2026-05-05 12:00:00 UTC);
        store
            .apply(&AgentEvent::Started {
                id: id("c"),
                at: now,
            })
            .await;
        store
            .apply(&AgentEvent::NotificationFired {
                id: id("c"),
                level: NotificationLevel::NeedsChoice,
                message: "waiting on AskUserQuestion".into(),
                at: now,
            })
            .await;
        assert_eq!(
            store.by_session("c").await.unwrap().state,
            AgentState::WaitingChoice
        );

        store
            .apply(&AgentEvent::ToolCompleted {
                id: id("c"),
                tool: "AskUserQuestion".into(),
                success: true,
                at: now,
            })
            .await;
        assert_eq!(
            store.by_session("c").await.unwrap().state,
            AgentState::Working,
            "ToolCompleted should recover WaitingChoice → Working"
        );
    }

    #[tokio::test]
    async fn claudes_own_notice_keeps_the_question_until_another_dialog_opens() {
        let store = Store::shared();
        let now = datetime!(2026-05-05 12:00:00 UTC);
        let notice = |message: &str| AgentEvent::NotificationFired {
            id: id("c"),
            level: NotificationLevel::NeedsChoice,
            message: message.into(),
            at: now,
        };
        for (said, shown) in [
            (
                "Claude asks: Which database?",
                "Claude asks: Which database?",
            ),
            (
                "Claude approval required: Claude needs your permission to use AskUserQuestion",
                "Claude asks: Which database?",
            ),
            (
                "Claude approval required: Claude needs your permission",
                "Claude asks: Which database?",
            ),
            (
                "Claude approval required: Claude needs your permission to use Bash",
                "Claude approval required: Claude needs your permission to use Bash",
            ),
            ("Claude asks: And now?", "Claude asks: And now?"),
        ] {
            store.apply(&notice(said)).await;
            let row = store.by_session("c").await.unwrap();
            assert_eq!(row.last_notification.as_deref(), Some(shown), "{said}");
            assert_eq!(row.current_notice(), Some(shown), "{said}");
        }
        // `tend new` watches its agent start and notes the dialog it met.
        store
            .apply(&AgentEvent::NotificationFired {
                id: id("c"),
                level: NotificationLevel::NeedsInput,
                message: "Open the agent to answer: a dialog is waiting for an answer (esc to \
                          cancel)"
                    .into(),
                at: now,
            })
            .await;
        let row = store.by_session("c").await.unwrap();
        assert_eq!(row.current_notice(), Some("Claude asks: And now?"));
        assert_eq!(row.state, AgentState::WaitingChoice);
        // A call that ran beside the question ends; the question is open.
        let done = |tool: &str| AgentEvent::ToolCompleted {
            id: id("c"),
            tool: tool.into(),
            success: true,
            at: now,
        };
        store.apply(&done("Read")).await;
        let row = store.by_session("c").await.unwrap();
        assert_eq!(row.current_notice(), Some("Claude asks: And now?"));
        store.apply(&done("AskUserQuestion")).await;
        // Answered: the row works on and no longer asks.
        assert_eq!(store.by_session("c").await.unwrap().current_notice(), None);
        let bash = "Claude approval required: Claude needs your permission";
        store.apply(&notice(bash)).await;
        let row = store.by_session("c").await.unwrap();
        assert_eq!(row.current_notice(), Some(bash));
        // Nor does an agent that is gone wait on anyone.
        store
            .apply(&AgentEvent::SessionEnded {
                id: id("c"),
                at: now,
            })
            .await;
        assert_eq!(store.by_session("c").await.unwrap().current_notice(), None);
    }

    #[tokio::test]
    async fn response_less_turn_stopped_preserves_waiting_input() {
        let store = Store::shared();
        let now = datetime!(2026-05-05 12:00:00 UTC);
        store
            .apply(&AgentEvent::Started {
                id: id("codex"),
                at: now,
            })
            .await;
        store
            .apply(&AgentEvent::NotificationFired {
                id: id("codex"),
                level: NotificationLevel::NeedsInput,
                message: "codex permission: Bash".into(),
                at: now,
            })
            .await;

        store
            .apply(&AgentEvent::TurnStopped {
                id: id("codex"),
                response: None,
                recap: None,
                ai_title: None,
                last_input: None,
                background: None,
                idle_confirmed: false,
                at: now,
            })
            .await;

        assert_eq!(
            store.by_session("codex").await.unwrap().state,
            AgentState::WaitingInput,
            "Codex Stop without response must not hide an outstanding permission prompt"
        );
    }

    #[tokio::test]
    async fn tool_started_preserves_error_state() {
        // Errors aren't transient activity — a tool firing while a row
        // is red shouldn't silently mask the failure.
        let store = Store::shared();
        let now = datetime!(2026-05-05 12:00:00 UTC);
        store
            .apply(&AgentEvent::Started {
                id: id("e"),
                at: now,
            })
            .await;
        store
            .apply(&AgentEvent::NotificationFired {
                id: id("e"),
                level: NotificationLevel::Error,
                message: "boom".into(),
                at: now,
            })
            .await;
        assert_eq!(
            store.by_session("e").await.unwrap().state,
            AgentState::Error
        );

        store
            .apply(&AgentEvent::ToolStarted {
                id: id("e"),
                tool: "Read".into(),
                subagent: None,
                command: None,
                at: now,
            })
            .await;
        assert_eq!(
            store.by_session("e").await.unwrap().state,
            AgentState::Error,
            "ToolStarted must not clobber Error"
        );
    }

    #[tokio::test]
    async fn codex_real_work_recovers_persisted_quota_error_and_activity() {
        let t0 = datetime!(2026-05-05 12:00:00 UTC);
        let t1 = t0 + time::Duration::seconds(10);
        for source in [RateLimitSource::CodexRollout, RateLimitSource::Statusline] {
            for event_kind in ["prompt", "tool_started", "tool_completed"] {
                let store = Store::shared();
                let mut codex = id("codex-recovery");
                codex.kind = AgentKind::Codex;
                store
                    .apply(&AgentEvent::RateLimited {
                        id: codex.clone(),
                        scope: RateLimitScope::FiveHour,
                        source,
                        resets_at: Some(t0 + time::Duration::days(7)),
                        message: None,
                        at: t0,
                    })
                    .await;
                let event = match event_kind {
                    "prompt" => AgentEvent::PromptSubmitted {
                        id: codex,
                        prompt: "continue".into(),
                        at: t1,
                    },
                    "tool_started" => AgentEvent::ToolStarted {
                        id: codex,
                        tool: "exec_command".into(),
                        subagent: None,
                        command: None,
                        at: t1,
                    },
                    _ => AgentEvent::ToolCompleted {
                        id: codex,
                        tool: "exec_command".into(),
                        success: true,
                        at: t1,
                    },
                };
                store.apply(&event).await;
                let agent = store.by_session("codex-recovery").await.unwrap();
                assert_eq!(agent.state, AgentState::Working, "{event_kind}");
                assert_eq!(agent.last_activity_at, t1, "{event_kind}");
                assert_eq!(agent.state_entered_at, t1);
                assert_eq!(agent.rate_limit_source, None);
                assert_eq!(agent.rate_limit_scope, None);
                assert_eq!(agent.rate_limited_until, None);
            }
        }
    }

    #[tokio::test]
    async fn codex_tool_does_not_clear_unrelated_error() {
        let store = Store::shared();
        let now = datetime!(2026-05-05 12:00:00 UTC);
        let mut codex = id("codex-error");
        codex.kind = AgentKind::Codex;
        store
            .apply(&AgentEvent::NotificationFired {
                id: codex.clone(),
                level: NotificationLevel::Error,
                message: "failure".into(),
                at: now,
            })
            .await;
        store
            .apply(&AgentEvent::ToolStarted {
                id: codex,
                tool: "exec_command".into(),
                subagent: None,
                command: None,
                at: now,
            })
            .await;
        assert_eq!(
            store.by_session("codex-error").await.unwrap().state,
            AgentState::Error
        );
    }

    #[tokio::test]
    async fn codex_weekly_snapshot_clears_old_five_hour_metrics() {
        let store = Store::shared();
        let now = datetime!(2026-05-05 12:00:00 UTC);
        let mut codex = id("codex-quota");
        codex.kind = AgentKind::Codex;
        for (five, seven) in [(Some(100.0), None), (None, Some(100.0))] {
            store
                .apply(&AgentEvent::Heartbeat {
                    id: codex.clone(),
                    model: None,
                    context_used_pct: None,
                    cost_usd: None,
                    rate_limit_5h_pct: five,
                    rate_limit_5h_resets_at: five.map(|_| now),
                    rate_limit_7d_pct: seven,
                    rate_limit_7d_resets_at: seven.map(|_| now),
                    at: now,
                })
                .await;
        }
        let agent = store.by_session("codex-quota").await.unwrap();
        assert_eq!(agent.rate_limit_5h_pct, None);
        assert_eq!(agent.rate_limit_5h_resets_at, None);
        assert_eq!(agent.rate_limit_7d_pct, Some(100.0));
        assert_eq!(agent.rate_limit_scope, None);
    }

    #[tokio::test]
    async fn tool_completed_leaves_idle_alone() {
        // A stray ToolCompleted with no PromptSubmitted before it
        // shouldn't fake activity — only the WaitingInput → Working
        // recovery path is special.
        let store = Store::shared();
        let t0 = datetime!(2026-05-05 12:00:00 UTC);
        let t1 = datetime!(2026-05-05 12:05:00 UTC);
        store
            .apply(&AgentEvent::Started {
                id: id("i"),
                at: t0,
            })
            .await;
        assert_eq!(store.by_session("i").await.unwrap().state, AgentState::Idle);

        store
            .apply(&AgentEvent::ToolCompleted {
                id: id("i"),
                tool: "Read".into(),
                success: true,
                at: t1,
            })
            .await;
        let agent = store.by_session("i").await.unwrap();
        assert_eq!(agent.state, AgentState::Idle);
        assert_eq!(
            agent.last_activity_at, t0,
            "stray ToolCompleted must not refresh ACT for an idle row"
        );
    }

    #[tokio::test]
    async fn heartbeat_promotes_starting_to_idle() {
        // Common Claude case: a synthetic discovery placeholder (or
        // a fresh row from `or_insert_with(Agent::new)`) starts at
        // `Starting`. The first Heartbeat from the statusLine
        // doesn't carry an explicit transition — without the
        // catch-all promotion the row would paint cyan forever.
        let store = Store::shared();
        let now = datetime!(2026-05-05 12:00:00 UTC);
        store
            .apply(&AgentEvent::Heartbeat {
                id: id("hb"),
                model: Some("opus".into()),
                context_used_pct: None,
                cost_usd: None,
                rate_limit_5h_pct: None,
                rate_limit_5h_resets_at: None,
                rate_limit_7d_pct: None,
                rate_limit_7d_resets_at: None,
                at: now,
            })
            .await;
        assert_eq!(
            store.by_session("hb").await.unwrap().state,
            AgentState::Idle,
            "Heartbeat as the first event should promote Starting → Idle"
        );
    }

    #[tokio::test]
    async fn tool_completed_promotes_starting_to_idle() {
        // Out-of-order case: PostToolUse lands before we've seen the
        // matching PreToolUse / SessionStart. Without promotion the
        // row would stay `Starting` until something else fires.
        let store = Store::shared();
        let now = datetime!(2026-05-05 12:00:00 UTC);
        store
            .apply(&AgentEvent::ToolCompleted {
                id: id("tc"),
                tool: "Read".into(),
                success: true,
                at: now,
            })
            .await;
        assert_eq!(
            store.by_session("tc").await.unwrap().state,
            AgentState::Idle
        );
    }

    #[tokio::test]
    async fn rate_limited_sets_error_not_starting() {
        // RateLimited triggers `apply_rate_limited` which sets
        // state = Error. The catch-all promotion only fires for
        // `Starting`, so Error wins (and the agent reads as red,
        // which is the correct UX for a hit limit).
        let store = Store::shared();
        let now = datetime!(2026-05-05 12:00:00 UTC);
        store
            .apply(&AgentEvent::RateLimited {
                id: id("rl"),
                scope: crate::event::RateLimitScope::Unknown,
                source: crate::event::RateLimitSource::Transcript,
                resets_at: None,
                message: Some("hit".into()),
                at: now,
            })
            .await;
        assert_eq!(
            store.by_session("rl").await.unwrap().state,
            AgentState::Error,
            "RateLimited explicitly sets Error — the Starting promotion must not interfere"
        );
    }

    #[tokio::test]
    async fn promotion_does_not_clobber_explicit_states() {
        // Sanity: events that DO set a state explicitly (Started →
        // Idle, PromptSubmitted → Working, NotificationFired
        // NeedsInput → WaitingInput, etc.) win — the catch-all is a
        // no-op because the state is already non-`Starting`.
        let store = Store::shared();
        let now = datetime!(2026-05-05 12:00:00 UTC);
        store
            .apply(&AgentEvent::PromptSubmitted {
                id: id("ps"),
                prompt: "hi".into(),
                at: now,
            })
            .await;
        assert_eq!(
            store.by_session("ps").await.unwrap().state,
            AgentState::Working,
            "PromptSubmitted explicitly sets Working — promotion must not interfere"
        );
    }

    #[tokio::test]
    async fn lifecycle_transitions() {
        let store = Store::shared();
        let now = datetime!(2026-04-24 12:00:00 UTC);

        store
            .apply(&AgentEvent::Started {
                id: id("s"),
                at: now,
            })
            .await;
        assert_eq!(store.by_session("s").await.unwrap().state, AgentState::Idle);

        store
            .apply(&AgentEvent::PromptSubmitted {
                id: id("s"),
                prompt: "hi".into(),
                at: now,
            })
            .await;
        assert_eq!(
            store.by_session("s").await.unwrap().state,
            AgentState::Working
        );

        store
            .apply(&AgentEvent::NotificationFired {
                id: id("s"),
                level: NotificationLevel::NeedsInput,
                message: "?".into(),
                at: now,
            })
            .await;
        assert_eq!(
            store.by_session("s").await.unwrap().state,
            AgentState::WaitingInput
        );

        store
            .apply(&AgentEvent::TurnStopped {
                id: id("s"),
                response: None,
                recap: None,
                ai_title: None,
                last_input: None,
                background: None,
                idle_confirmed: false,
                at: now,
            })
            .await;
        assert_eq!(
            store.by_session("s").await.unwrap().state,
            AgentState::WaitingInput
        );

        store
            .apply(&AgentEvent::ToolStarted {
                id: id("s"),
                tool: "Bash".into(),
                subagent: None,
                command: None,
                at: now,
            })
            .await;
        store
            .apply(&AgentEvent::TurnStopped {
                id: id("s"),
                response: None,
                recap: None,
                ai_title: None,
                last_input: None,
                background: None,
                idle_confirmed: false,
                at: now,
            })
            .await;
        assert_eq!(store.by_session("s").await.unwrap().state, AgentState::Idle);

        store
            .apply(&AgentEvent::SessionEnded {
                id: id("s"),
                at: now,
            })
            .await;
        assert_eq!(
            store.by_session("s").await.unwrap().state,
            AgentState::Stopped
        );
    }

    #[tokio::test]
    async fn weekly_cap_does_not_reuse_or_get_overwritten_by_the_five_hour_reset() {
        let store = Store::shared();
        let now = datetime!(2026-11-26 11:00 +09:00);
        let short_reset = now + time::Duration::minutes(15);
        let weekly_reset = now + time::Duration::hours(5);
        store
            .apply(&AgentEvent::RateLimited {
                id: id("weekly"),
                scope: RateLimitScope::FiveHour,
                source: RateLimitSource::Statusline,
                resets_at: Some(short_reset),
                message: None,
                at: now,
            })
            .await;
        store
            .apply(&AgentEvent::RateLimited {
                id: id("weekly"),
                scope: RateLimitScope::SevenDay,
                source: RateLimitSource::StopFailure,
                resets_at: None,
                message: Some("You've hit your weekly limit".into()),
                at: now,
            })
            .await;
        assert_eq!(
            store.by_session("weekly").await.unwrap().rate_limited_until,
            None
        );
        store
            .apply(&AgentEvent::Heartbeat {
                id: id("weekly"),
                model: None,
                context_used_pct: None,
                cost_usd: None,
                rate_limit_5h_pct: Some(100.0),
                rate_limit_5h_resets_at: Some(short_reset),
                rate_limit_7d_pct: Some(100.0),
                rate_limit_7d_resets_at: Some(weekly_reset),
                at: now,
            })
            .await;
        let agent = store.by_session("weekly").await.unwrap();
        assert_eq!(agent.rate_limit_scope, Some(RateLimitScope::SevenDay));
        assert_eq!(agent.rate_limited_until, Some(weekly_reset));
    }

    /// End-to-end composition: walk the full rate-limit lifecycle the
    /// way the daemon would see it from the adapters, and verify the
    /// agent row mirrors the user's actual situation at each step.
    ///
    /// This catches the class of bug the original PR review flagged —
    /// where each layer's unit test passed but a `StopFailure`-only
    /// signal failed to mark the agent capped. The renderer's
    /// `is_currently_capped` rule is mirrored here as a local helper so
    /// the test fails on logic regressions in either crate.
    #[tokio::test]
    async fn rate_limit_lifecycle_end_to_end() {
        let store = Store::shared();
        let t0 = datetime!(2026-04-29 10:00:00 UTC);
        let t1 = datetime!(2026-04-29 10:30:00 UTC);
        let t2 = datetime!(2026-04-29 11:00:00 UTC);
        let t3 = datetime!(2026-04-29 14:00:00 UTC);
        let resets_at = datetime!(2026-04-29 15:00:00 UTC);

        // Mirror the renderer's "currently capped" rule.
        let is_capped = |a: &Agent, now: OffsetDateTime| -> bool {
            a.rate_limit_scope.is_some() && a.rate_limited_until.is_none_or(|until| until > now)
        };

        // 1. Session starts; no rate-limit data yet.
        store
            .apply(&AgentEvent::Started {
                id: id("s"),
                at: t0,
            })
            .await;
        let a = store.by_session("s").await.unwrap();
        assert!(!is_capped(&a, t0));

        // 2. Statusline heartbeat: 84% utilization on 5h, well under
        //    saturation. Row tracks the percentage but stays uncapped.
        store
            .apply(&AgentEvent::Heartbeat {
                id: id("s"),
                model: Some("Sonnet".into()),
                context_used_pct: None,
                cost_usd: None,
                rate_limit_5h_pct: Some(84.0),
                rate_limit_5h_resets_at: Some(resets_at),
                rate_limit_7d_pct: Some(31.0),
                rate_limit_7d_resets_at: None,
                at: t1,
            })
            .await;
        let a = store.by_session("s").await.unwrap();
        assert!(!is_capped(&a, t1));
        assert_eq!(a.rate_limit_5h_pct, Some(84.0));

        // 3. StopFailure 429 lands — coarse signal with no reset on the
        //    wire. Row must mark capped, scope must NOT regress to
        //    Unknown if a richer scope lands later, and `rate_limited_until`
        //    stays as the prior reset time learned from the heartbeat.
        store
            .apply(&AgentEvent::RateLimited {
                id: id("s"),
                scope: RateLimitScope::Unknown,
                source: RateLimitSource::StopFailure,
                resets_at: None,
                message: Some("429 Too Many Requests".into()),
                at: t2,
            })
            .await;
        let a = store.by_session("s").await.unwrap();
        assert!(is_capped(&a, t2), "StopFailure 429 must mark agent capped");
        assert_eq!(a.state, AgentState::Error);

        // 4. A subsequent statusline-derived event (richer scope) lands
        //    — must upgrade Unknown → FiveHour, not regress.
        store
            .apply(&AgentEvent::RateLimited {
                id: id("s"),
                scope: RateLimitScope::FiveHour,
                source: RateLimitSource::Statusline,
                resets_at: Some(resets_at),
                message: None,
                at: t2,
            })
            .await;
        let a = store.by_session("s").await.unwrap();
        assert_eq!(a.rate_limit_scope, Some(RateLimitScope::FiveHour));
        assert_eq!(a.rate_limited_until, Some(resets_at));

        // 5. Coarse Unknown signal arrives again — must NOT clobber the
        //    specific scope we'd learned.
        store
            .apply(&AgentEvent::RateLimited {
                id: id("s"),
                scope: RateLimitScope::Unknown,
                source: RateLimitSource::StopFailure,
                resets_at: None,
                message: None,
                at: t2,
            })
            .await;
        let a = store.by_session("s").await.unwrap();
        assert_eq!(
            a.rate_limit_scope,
            Some(RateLimitScope::FiveHour),
            "Unknown must not regress a specific scope"
        );

        // 6. Wall-clock crosses the reset time — renderer rule says no
        //    longer capped even though the daemon hasn't cleared yet.
        let after_reset = resets_at + time::Duration::seconds(1);
        let a = store.by_session("s").await.unwrap();
        assert!(!is_capped(&a, after_reset));

        // 7. User starts a fresh session in the same row — daemon
        //    clears the active-cap markers on Started.
        store
            .apply(&AgentEvent::Started {
                id: id("s"),
                at: t3,
            })
            .await;
        let a = store.by_session("s").await.unwrap();
        assert_eq!(a.rate_limit_scope, None);
        assert_eq!(a.rate_limited_until, None);
        assert_eq!(a.rate_limit_source, None);
        assert!(!is_capped(&a, t3));
    }

    /// Statusline saturation (≥100% on either window) must mark the
    /// agent capped without requiring a separate `RateLimited` event —
    /// that's the soft path that uses `RateLimitSource::Statusline`.
    #[tokio::test]
    async fn heartbeat_saturation_marks_agent_capped() {
        let store = Store::shared();
        let t0 = datetime!(2026-04-29 10:00:00 UTC);
        let resets_at = datetime!(2026-04-29 15:00:00 UTC);

        store
            .apply(&AgentEvent::Started {
                id: id("s"),
                at: t0,
            })
            .await;
        store
            .apply(&AgentEvent::Heartbeat {
                id: id("s"),
                model: None,
                context_used_pct: None,
                cost_usd: None,
                rate_limit_5h_pct: Some(100.0),
                rate_limit_5h_resets_at: Some(resets_at),
                rate_limit_7d_pct: Some(35.0),
                rate_limit_7d_resets_at: None,
                at: t0,
            })
            .await;

        let a = store.by_session("s").await.unwrap();
        assert_eq!(a.rate_limit_scope, Some(RateLimitScope::FiveHour));
        assert_eq!(a.rate_limited_until, Some(resets_at));
        assert_eq!(a.rate_limit_source, Some(RateLimitSource::Statusline));
        // Saturation does NOT flip state — that would break the
        // convention that only discrete lifecycle events drive state.
        // The watch row glows red via the LIMITS column gate, not via
        // a redundant State column flip.
        assert_eq!(a.state, AgentState::Idle);
    }

    /// Regression for the second-round P0: a long-running session that
    /// hit a *soft* cap (statusline saturation) and then the window
    /// rolled over must stop showing red. Without auto-clear the row
    /// would glow forever until the user happened to start a fresh
    /// session.
    #[tokio::test]
    async fn heartbeat_desaturation_clears_soft_cap() {
        let store = Store::shared();
        let t0 = datetime!(2026-04-29 10:00:00 UTC);
        let t1 = datetime!(2026-04-29 15:01:00 UTC);
        let old_reset = datetime!(2026-04-29 15:00:00 UTC);
        let new_reset = datetime!(2026-04-29 20:00:00 UTC);

        store
            .apply(&AgentEvent::Started {
                id: id("s"),
                at: t0,
            })
            .await;

        // Saturate.
        store
            .apply(&AgentEvent::Heartbeat {
                id: id("s"),
                model: None,
                context_used_pct: None,
                cost_usd: None,
                rate_limit_5h_pct: Some(100.0),
                rate_limit_5h_resets_at: Some(old_reset),
                rate_limit_7d_pct: Some(35.0),
                rate_limit_7d_resets_at: None,
                at: t0,
            })
            .await;
        let a = store.by_session("s").await.unwrap();
        assert_eq!(a.rate_limit_source, Some(RateLimitSource::Statusline));

        // Window rolls over; next heartbeat reports utilisation back below 100.
        store
            .apply(&AgentEvent::Heartbeat {
                id: id("s"),
                model: None,
                context_used_pct: None,
                cost_usd: None,
                rate_limit_5h_pct: Some(50.0),
                rate_limit_5h_resets_at: Some(new_reset),
                rate_limit_7d_pct: Some(35.0),
                rate_limit_7d_resets_at: None,
                at: t1,
            })
            .await;
        let a = store.by_session("s").await.unwrap();
        assert_eq!(a.rate_limit_scope, None, "soft cap must auto-clear");
        assert_eq!(a.rate_limited_until, None);
        assert_eq!(a.rate_limit_source, None);
        assert_eq!(a.rate_limit_5h_pct, Some(50.0), "rolling pct still tracked");
    }

    /// A *hard* cap (`StopFailure` 429 or transcript-derived) must
    /// persist across a desaturation heartbeat — only `Started` clears
    /// it. Without this the user would see the cap silently disappear
    /// the next time Claude Code's local percentage reading dropped,
    /// even though the upstream API hasn't unlocked them.
    #[tokio::test]
    async fn hard_cap_persists_across_desaturation_heartbeat() {
        let store = Store::shared();
        let t0 = datetime!(2026-04-29 10:00:00 UTC);
        let t1 = datetime!(2026-04-29 10:30:00 UTC);

        store
            .apply(&AgentEvent::Started {
                id: id("s"),
                at: t0,
            })
            .await;
        // Hard cap from StopFailure 429 — no reset on the wire, scope Unknown.
        store
            .apply(&AgentEvent::RateLimited {
                id: id("s"),
                scope: RateLimitScope::Unknown,
                source: RateLimitSource::StopFailure,
                resets_at: None,
                message: Some("429".into()),
                at: t0,
            })
            .await;
        let a = store.by_session("s").await.unwrap();
        assert_eq!(a.rate_limit_source, Some(RateLimitSource::StopFailure));

        // Heartbeat reports 50% — soft signal says no cap, but the
        // hard one is still authoritative.
        store
            .apply(&AgentEvent::Heartbeat {
                id: id("s"),
                model: None,
                context_used_pct: None,
                cost_usd: None,
                rate_limit_5h_pct: Some(50.0),
                rate_limit_5h_resets_at: None,
                rate_limit_7d_pct: None,
                rate_limit_7d_resets_at: None,
                at: t1,
            })
            .await;
        let a = store.by_session("s").await.unwrap();
        assert_eq!(
            a.rate_limit_source,
            Some(RateLimitSource::StopFailure),
            "hard source must not be cleared by desaturation",
        );
        assert!(a.rate_limit_scope.is_some(), "hard cap scope must persist");
    }

    /// Saturation arriving on top of an already-active hard cap must
    /// not downgrade the source from hard to soft — otherwise the very
    /// next desaturation would auto-clear a confirmed 429.
    #[tokio::test]
    async fn saturation_does_not_downgrade_hard_source_to_soft() {
        let store = Store::shared();
        let t0 = datetime!(2026-04-29 10:00:00 UTC);

        store
            .apply(&AgentEvent::Started {
                id: id("s"),
                at: t0,
            })
            .await;
        store
            .apply(&AgentEvent::RateLimited {
                id: id("s"),
                scope: RateLimitScope::FiveHour,
                source: RateLimitSource::Transcript,
                resets_at: None,
                message: None,
                at: t0,
            })
            .await;
        // Saturating heartbeat lands.
        store
            .apply(&AgentEvent::Heartbeat {
                id: id("s"),
                model: None,
                context_used_pct: None,
                cost_usd: None,
                rate_limit_5h_pct: Some(100.0),
                rate_limit_5h_resets_at: None,
                rate_limit_7d_pct: None,
                rate_limit_7d_resets_at: None,
                at: t0,
            })
            .await;
        let a = store.by_session("s").await.unwrap();
        assert_eq!(
            a.rate_limit_source,
            Some(RateLimitSource::Transcript),
            "hard source must not be overwritten by saturation",
        );
    }

    /// Round-3 P1 regression: a successful turn after a hard cap must
    /// clear it. Without this the recovery path for a transient
    /// `StopFailure` 429 was a full session restart — typing
    /// "continue" and getting a real response would leave the row
    /// stuck red despite empirical evidence the cap was gone.
    #[tokio::test]
    async fn successful_turn_clears_hard_cap() {
        let store = Store::shared();
        let t0 = datetime!(2026-04-29 10:00:00 UTC);
        let t1 = datetime!(2026-04-29 10:15:00 UTC);

        store
            .apply(&AgentEvent::Started {
                id: id("s"),
                at: t0,
            })
            .await;
        // Hard cap from a transient 429.
        store
            .apply(&AgentEvent::RateLimited {
                id: id("s"),
                scope: RateLimitScope::Unknown,
                source: RateLimitSource::StopFailure,
                resets_at: None,
                message: Some("429".into()),
                at: t0,
            })
            .await;
        let a = store.by_session("s").await.unwrap();
        assert_eq!(a.state, AgentState::Error);
        assert_eq!(a.rate_limit_source, Some(RateLimitSource::StopFailure));

        // User retries; Claude Code serves a real response. Stop hook
        // emits TurnStopped with the captured assistant text.
        store
            .apply(&AgentEvent::TurnStopped {
                id: id("s"),
                response: Some("recovered".into()),
                recap: None,
                ai_title: None,
                last_input: None,
                background: None,
                idle_confirmed: false,
                at: t1,
            })
            .await;
        let a = store.by_session("s").await.unwrap();
        assert_eq!(a.state, AgentState::Idle, "successful turn must lift Error");
        assert_eq!(a.rate_limit_scope, None);
        assert_eq!(a.rate_limited_until, None);
        assert_eq!(a.rate_limit_source, None);
        assert_eq!(a.last_response.as_deref(), Some("recovered"));
    }

    /// `TurnStopped` *without* a response means the adapter couldn't
    /// read the transcript — that includes the case where the turn
    /// itself was rate-limited and the synthetic message replaced the
    /// expected assistant text. We must NOT auto-clear in that case.
    #[tokio::test]
    async fn empty_turn_stopped_does_not_clear_hard_cap() {
        let store = Store::shared();
        let t0 = datetime!(2026-04-29 10:00:00 UTC);

        store
            .apply(&AgentEvent::Started {
                id: id("s"),
                at: t0,
            })
            .await;
        store
            .apply(&AgentEvent::RateLimited {
                id: id("s"),
                scope: RateLimitScope::Unknown,
                source: RateLimitSource::StopFailure,
                resets_at: None,
                message: None,
                at: t0,
            })
            .await;
        store
            .apply(&AgentEvent::TurnStopped {
                id: id("s"),
                response: None,
                recap: None,
                ai_title: None,
                last_input: None,
                background: None,
                idle_confirmed: false,
                at: t0,
            })
            .await;
        let a = store.by_session("s").await.unwrap();
        assert_eq!(
            a.rate_limit_source,
            Some(RateLimitSource::StopFailure),
            "empty turn must not clear an active hard cap",
        );
        assert_eq!(a.state, AgentState::Error);
    }

    #[tokio::test]
    async fn turn_stopped_with_response_sets_last_response() {
        let store = Store::shared();
        let now = datetime!(2026-04-24 12:00:00 UTC);

        store
            .apply(&AgentEvent::Started {
                id: id("s"),
                at: now,
            })
            .await;
        store
            .apply(&AgentEvent::TurnStopped {
                id: id("s"),
                response: Some("the assistant said hi".into()),
                recap: None,
                ai_title: None,
                last_input: None,
                background: None,
                idle_confirmed: false,
                at: now,
            })
            .await;
        let agent = store.by_session("s").await.unwrap();
        assert_eq!(
            agent.last_response.as_deref(),
            Some("the assistant said hi")
        );
        // Idle transition still happens.
        assert_eq!(agent.state, AgentState::Idle);
    }

    fn stop(session: &str, response: Option<&str>, at: OffsetDateTime) -> AgentEvent {
        AgentEvent::TurnStopped {
            id: id(session),
            response: response.map(Into::into),
            recap: None,
            ai_title: None,
            last_input: None,
            background: None,
            idle_confirmed: false,
            at,
        }
    }

    #[tokio::test]
    async fn a_turn_that_asks_is_awaiting_a_reply_until_the_next_prompt() {
        let store = Store::shared();
        let mut transitions = store.subscribe();
        let t0 = datetime!(2026-04-24 12:00:00 UTC);
        let t1 = datetime!(2026-04-24 12:01:00 UTC);
        let t2 = datetime!(2026-04-24 12:02:00 UTC);
        store
            .apply(&AgentEvent::Started {
                id: id("s"),
                at: t0,
            })
            .await;
        store
            .apply(&stop("s", Some("끝났습니다.\n\n머지해도 될까요?"), t0))
            .await;
        let agent = store.by_session("s").await.unwrap();
        let marker = agent.awaiting_reply().expect("asked");
        assert_eq!(marker.question, "머지해도 될까요?");
        assert_eq!(marker.since, t0);

        // The same question observed again keeps its first moment.
        store
            .apply(&stop("s", Some("끝났습니다.\n\n머지해도 될까요?"), t1))
            .await;
        let agent = store.by_session("s").await.unwrap();
        assert_eq!(agent.awaiting_reply().unwrap().since, t0);

        // The person answers: the question is retired.
        store
            .apply(&AgentEvent::PromptSubmitted {
                id: id("s"),
                prompt: "네".into(),
                at: t2,
            })
            .await;
        let agent = store.by_session("s").await.unwrap();
        assert_eq!(agent.state, AgentState::Working);
        assert!(agent.awaiting_reply.is_none());

        // The question is broadcast once; observing it again on the same
        // Idle row broadcasts nothing new.
        let mut seen = Vec::new();
        while let Ok(t) = transitions.try_recv() {
            seen.push((t.from, t.to, t.agent.awaiting_reply.is_some()));
        }
        let asked = seen
            .iter()
            .filter(|(_, to, asks)| *to == AgentState::Idle && *asks)
            .count();
        assert_eq!(asked, 1, "{seen:?}");
    }

    #[tokio::test]
    async fn an_answer_that_no_longer_asks_clears_the_question() {
        let store = Store::shared();
        let t0 = datetime!(2026-04-24 12:00:00 UTC);
        store
            .apply(&AgentEvent::Started {
                id: id("s"),
                at: t0,
            })
            .await;
        store.apply(&stop("s", Some("진행할까요?"), t0)).await;
        // A response-less stop says nothing about the text: kept.
        store.apply(&stop("s", None, t0)).await;
        assert!(store
            .by_session("s")
            .await
            .unwrap()
            .awaiting_reply()
            .is_some());
        let mut transitions = store.subscribe();
        store
            .apply(&stop("s", Some("배포까지 끝났습니다."), t0))
            .await;
        assert!(store
            .by_session("s")
            .await
            .unwrap()
            .awaiting_reply
            .is_none());
        // Stream clients holding the old row learn that it was retired.
        let t = transitions.try_recv().expect("broadcast");
        assert_eq!((t.from, t.to), (AgentState::Idle, AgentState::Idle));
        assert!(t.agent.awaiting_reply.is_none());
    }

    #[tokio::test]
    async fn a_new_or_resumed_session_has_asked_nothing() {
        let store = Store::shared();
        let t0 = datetime!(2026-04-24 12:00:00 UTC);
        let started = AgentEvent::Started {
            id: id("s"),
            at: t0,
        };
        store.apply(&started).await;
        store.apply(&stop("s", Some("진행할까요?"), t0)).await;
        store.apply(&started).await;
        assert!(store
            .by_session("s")
            .await
            .unwrap()
            .awaiting_reply
            .is_none());

        // A marker a direct writer left on a Stopped row does not come back.
        store.apply(&stop("s", Some("진행할까요?"), t0)).await;
        {
            let mut agents = store.agents.write().await;
            let agent = agents.values_mut().next().unwrap();
            agent.state = AgentState::Stopped;
        }
        store.apply(&started).await;
        assert!(store
            .by_session("s")
            .await
            .unwrap()
            .awaiting_reply()
            .is_none());
    }

    #[tokio::test]
    async fn a_question_arriving_on_an_idle_row_is_broadcast() {
        let store = Store::shared();
        let t0 = datetime!(2026-04-24 12:00:00 UTC);
        store
            .apply(&AgentEvent::Started {
                id: id("s"),
                at: t0,
            })
            .await;
        store.apply(&stop("s", None, t0)).await;
        let mut transitions = store.subscribe();
        store
            .apply(&stop("s", Some("Should I open the PR?"), t0))
            .await;
        let t = transitions.try_recv().expect("broadcast");
        assert_eq!((t.from, t.to), (AgentState::Idle, AgentState::Idle));
        assert_eq!(
            t.agent.awaiting_reply().map(|m| m.question.as_str()),
            Some("Should I open the PR?")
        );
    }

    #[tokio::test]
    async fn a_peer_prompt_question_is_for_the_peer() {
        let store = Store::shared();
        let t0 = datetime!(2026-04-24 12:00:00 UTC);
        store
            .apply(&AgentEvent::Started {
                id: id("s"),
                at: t0,
            })
            .await;
        {
            let mut agents = store.agents.write().await;
            let agent = agents.values_mut().next().unwrap();
            agent.last_prompt_origin = Some(PromptOrigin::Peer);
        }
        store
            .apply(&stop("s", Some("Should I also fix the tests?"), t0))
            .await;
        assert!(store
            .by_session("s")
            .await
            .unwrap()
            .awaiting_reply
            .is_none());
    }

    #[tokio::test]
    async fn hydration_keeps_a_question_only_on_an_idle_row() {
        let store = Store::shared();
        let t0 = datetime!(2026-04-24 12:00:00 UTC);
        store
            .apply(&AgentEvent::Started {
                id: id("s"),
                at: t0,
            })
            .await;
        let mut agent = store.by_session("s").await.unwrap();
        agent.awaiting_reply = Some(AwaitingReply {
            question: "진행할까요?".into(),
            since: datetime!(2026-04-24 12:00:00 UTC),
        });
        agent.state = AgentState::Idle;
        assert!(normalize_hydrated_agent(agent.clone())
            .awaiting_reply
            .is_some());
        agent.state = AgentState::Working;
        assert!(normalize_hydrated_agent(agent).awaiting_reply.is_none());
    }

    #[tokio::test]
    async fn turn_stopped_without_response_preserves_prior_value() {
        let store = Store::shared();
        let now = datetime!(2026-04-24 12:00:00 UTC);

        store
            .apply(&AgentEvent::Started {
                id: id("s"),
                at: now,
            })
            .await;
        store
            .apply(&AgentEvent::TurnStopped {
                id: id("s"),
                response: Some("first answer".into()),
                recap: None,
                ai_title: None,
                last_input: None,
                background: None,
                idle_confirmed: false,
                at: now,
            })
            .await;
        // A subsequent TurnStopped from an adapter that can't read
        // transcripts (Codex) must not blank the previously
        // captured response.
        store
            .apply(&AgentEvent::TurnStopped {
                id: id("s"),
                response: None,
                recap: None,
                ai_title: None,
                last_input: None,
                background: None,
                idle_confirmed: false,
                at: now,
            })
            .await;
        let agent = store.by_session("s").await.unwrap();
        assert_eq!(agent.last_response.as_deref(), Some("first answer"));
        // Its time stays the time of the turn that produced it, so a later
        // prompt can tell the response is older than itself.
        assert_eq!(agent.last_response_at, Some(now));
    }

    #[tokio::test]
    async fn observed_recap_updates_metadata_without_advancing_activity() {
        let store = Store::shared();
        let started_at = datetime!(2026-04-24 12:00:00 UTC);
        let active_at = datetime!(2026-04-24 12:01:00 UTC);
        store
            .apply(&AgentEvent::Started {
                id: id("s"),
                at: started_at,
            })
            .await;
        store
            .apply(&AgentEvent::ToolStarted {
                id: id("s"),
                tool: "review".into(),
                subagent: None,
                command: None,
                at: active_at,
            })
            .await;

        assert!(
            store
                .update_recap_if_changed("s", "Review is complete.".into())
                .await
        );
        let agent = store.by_session("s").await.unwrap();
        assert_eq!(agent.recap.as_deref(), Some("Review is complete."));
        assert_eq!(agent.state, AgentState::Working);
        assert_eq!(agent.last_activity_at, active_at);

        assert!(
            !store
                .update_recap_if_changed("s", "Review is complete.".into())
                .await,
            "an unchanged capture must be a no-op",
        );
        assert!(
            !store
                .update_recap_if_changed("missing", "orphan recap".into())
                .await,
        );
    }

    #[tokio::test]
    async fn responseless_stop_keeps_real_waiting_row_waiting() {
        // A REAL (hook) row waiting on a permission prompt must stay waiting on
        // a response-less TurnStopped — the Codex Stop-during-permission guard.
        let store = Store::shared();
        let now = datetime!(2026-07-20 12:00:00 UTC);
        store
            .apply(&AgentEvent::Started {
                id: id("real"),
                at: now,
            })
            .await;
        store
            .apply(&AgentEvent::NotificationFired {
                id: id("real"),
                level: NotificationLevel::NeedsInput,
                message: "approve?".into(),
                at: now,
            })
            .await;
        assert_eq!(
            store.by_session("real").await.unwrap().state,
            AgentState::WaitingInput
        );
        store
            .apply(&AgentEvent::TurnStopped {
                id: id("real"),
                response: None,
                recap: None,
                ai_title: None,
                // A bare (markerless) response-less stop — exactly the Codex
                // permission-gap quirk.
                last_input: None,
                background: None,
                idle_confirmed: false,
                at: now,
            })
            .await;
        assert_eq!(
            store.by_session("real").await.unwrap().state,
            AgentState::WaitingInput,
            "a real waiting row stays waiting on a markerless response-less stop",
        );
    }

    #[tokio::test]
    async fn idle_confirmed_stop_clears_waiting_row_to_idle() {
        // A SYNTHETIC detection producer (screen inference / herdr bridge) that
        // was WaitingInput and now OBSERVES the pane go idle emits a response-
        // less TurnStopped with `idle_confirmed = true`. That marker is positive
        // proof the wait cleared, so the row must fall through to Idle — this is
        // what lets a screen `blocked -> idle` transition land.
        let store = Store::shared();
        let now = datetime!(2026-07-20 12:00:00 UTC);
        store
            .apply(&AgentEvent::NotificationFired {
                id: id("synthetic-%1"),
                level: NotificationLevel::NeedsInput,
                message: "approve?".into(),
                at: now,
            })
            .await;
        assert_eq!(
            store.by_session("synthetic-%1").await.unwrap().state,
            AgentState::WaitingInput,
        );
        store
            .apply(&AgentEvent::TurnStopped {
                id: id("synthetic-%1"),
                response: None,
                recap: None,
                ai_title: None,
                last_input: None,
                background: None,
                idle_confirmed: true,
                at: now,
            })
            .await;
        assert_eq!(
            store.by_session("synthetic-%1").await.unwrap().state,
            AgentState::Idle,
            "an idle-confirmed stop clears a waiting row to Idle",
        );
    }

    #[tokio::test]
    async fn markerless_stop_keeps_synthetic_waiting_row_waiting() {
        // The invariant guarding against transient/jitter idle: a SYNTHETIC row
        // that is genuinely blocked must NOT be cleared by a bare, markerless
        // response-less stop. Only an `idle_confirmed` stop (the producer
        // actually observed the prompt disappear) may clear it. The distinction
        // keys on the marker, NOT on the session being synthetic.
        let store = Store::shared();
        let now = datetime!(2026-07-20 12:00:00 UTC);
        store
            .apply(&AgentEvent::NotificationFired {
                id: id("synthetic-%1"),
                level: NotificationLevel::NeedsInput,
                message: "approve?".into(),
                at: now,
            })
            .await;
        assert_eq!(
            store.by_session("synthetic-%1").await.unwrap().state,
            AgentState::WaitingInput,
        );
        store
            .apply(&AgentEvent::TurnStopped {
                id: id("synthetic-%1"),
                response: None,
                recap: None,
                ai_title: None,
                last_input: None,
                background: None,
                idle_confirmed: false,
                at: now,
            })
            .await;
        assert_eq!(
            store.by_session("synthetic-%1").await.unwrap().state,
            AgentState::WaitingInput,
            "a synthetic waiting row stays waiting on a markerless stop",
        );
    }

    #[tokio::test]
    async fn mark_stuck_idle_flips_old_working_to_idle() {
        let store = Store::shared();
        // Drive an agent into Working with a stale last_activity_at
        // so it crosses the timeout cutoff.
        let stale_at = OffsetDateTime::now_utc() - time::Duration::hours(1);
        store
            .apply(&AgentEvent::Started {
                id: id("s"),
                at: stale_at,
            })
            .await;
        store
            .apply(&AgentEvent::PromptSubmitted {
                id: id("s"),
                prompt: "long-running".into(),
                at: stale_at,
            })
            .await;
        assert_eq!(
            store.by_session("s").await.unwrap().state,
            AgentState::Working
        );

        // Subscribe before the sweep so we can observe the broadcast.
        let mut rx = store.subscribe();
        let flipped = store
            .mark_stuck_idle_from(AgentState::Working, Duration::from_secs(60))
            .await;
        assert_eq!(flipped, 1);
        assert_eq!(store.by_session("s").await.unwrap().state, AgentState::Idle);

        // Sweep emits a Transition matching the synthesized flip.
        let t = rx.try_recv().expect("transition broadcast");
        assert_eq!(t.from, AgentState::Working);
        assert_eq!(t.to, AgentState::Idle);
        assert!(t.agent.state_entered_at > stale_at);
        assert_eq!(t.agent.state_entered_at, t.agent.last_activity_at);
    }

    /// A Working row silent for `hours`, whose state a screen read set
    /// (no provider hook): what a hookless or wrapper pane looks like.
    async fn hookless_working(store: &Store, session: &str, pane: &str, hours: i64) {
        let at = OffsetDateTime::now_utc() - time::Duration::hours(hours);
        let id = AgentId {
            pane: Some(pane.into()),
            ..id(session)
        };
        store
            .apply(&AgentEvent::Started { id: id.clone(), at })
            .await;
        store
            .apply(&AgentEvent::PromptSubmitted {
                id,
                prompt: "resume".into(),
                at,
            })
            .await;
        let mut agents = store.agents.write().await;
        let row = agents.get_mut(session).unwrap();
        assert_eq!(row.state, AgentState::Working);
        row.state_source = Some(crate::provenance::StateProvenance::new(
            crate::provenance::StateSource::Screen,
            at,
        ));
    }

    #[tokio::test]
    async fn a_silent_hookless_working_row_turns_unknown_until_it_speaks() {
        let store = Store::shared();
        let now = OffsetDateTime::now_utc();
        hookless_working(&store, "quiet", "%1", 4).await;
        hookless_working(&store, "printing", "%2", 4).await;
        hookless_working(&store, "recent", "%3", 1).await;
        hookless_working(&store, "fresh", "%4", 0).await;
        let candidates = store.unverified_working_candidates(now).await;
        let mut sessions: Vec<_> = candidates.iter().map(|c| c.session_id.clone()).collect();
        sessions.sort();
        // Sampling starts after half an hour of silence.
        assert_eq!(sessions, ["printing", "quiet", "recent"]);
        let unchanged_for = |session: &str| match session {
            "quiet" | "recent" => Some(now - time::Duration::hours(5)),
            _ => Some(now - time::Duration::minutes(2)),
        };
        let observed = candidates
            .into_iter()
            .map(|candidate| {
                let since = unchanged_for(&candidate.session_id);
                (candidate, since)
            })
            .collect();
        let mut rx = store.subscribe();
        let changed = store
            .settle_unverified_working(observed, STALE_WORKING_AFTER, now)
            .await;
        // "recent" printed nothing, but its events are an hour old: kept.
        assert_eq!(changed, 1, "only the row silent in events and output");
        let quiet = store.by_session("quiet").await.unwrap();
        assert_eq!(quiet.working_unverified(), Some(now));
        assert_eq!(quiet.state, AgentState::Working, "the state itself is kept");
        let update = rx.try_recv().expect("subscribers see the mark");
        assert_eq!(update.agent.working_unverified(), Some(now));
        assert!(store
            .by_session("printing")
            .await
            .unwrap()
            .working_unverified()
            .is_none());
        assert!(store
            .by_session("recent")
            .await
            .unwrap()
            .working_unverified()
            .is_none());
        // On the wire, for clients that count Working.
        let wire = serde_json::to_value(&quiet).unwrap();
        assert!(wire["working_unverified_since"].is_string());

        // One failed tmux read does not take the mark away.
        let again = store
            .unverified_working_candidates(now)
            .await
            .into_iter()
            .filter(|candidate| candidate.session_id == "quiet")
            .map(|candidate| (candidate, None))
            .collect();
        store
            .settle_unverified_working(again, STALE_WORKING_AFTER, now)
            .await;
        assert_eq!(
            store
                .by_session("quiet")
                .await
                .unwrap()
                .working_unverified(),
            Some(now)
        );

        // An event is the agent speaking again: vouched for at once.
        store
            .apply(&AgentEvent::PromptSubmitted {
                id: AgentId {
                    pane: Some("%1".into()),
                    ..id("quiet")
                },
                prompt: "go on".into(),
                at: OffsetDateTime::now_utc(),
            })
            .await;
        let spoke = store.by_session("quiet").await.unwrap();
        assert!(spoke.working_unverified_since.is_none());
        assert!(spoke.working_unverified().is_none());
    }

    #[tokio::test]
    async fn the_unverified_mark_needs_a_hookless_tmux_row_that_has_not_moved_on() {
        let store = Store::shared();
        let now = OffsetDateTime::now_utc();
        let long_quiet = Some(now - time::Duration::hours(5));
        hookless_working(&store, "hooked", "%1", 4).await;
        hookless_working(&store, "moved", "%2", 4).await;
        hookless_working(&store, "remapped", "%3", 4).await;
        {
            let mut agents = store.agents.write().await;
            // A provider hook set this Working: tend has its word for it.
            agents.get_mut("hooked").unwrap().state_source = Some(
                crate::provenance::StateProvenance::new(crate::provenance::StateSource::Hook, now),
            );
            agents.get_mut("remapped").unwrap().tmux_socket = Some("/tmp/a".into());
        }
        let candidates = store.unverified_working_candidates(now).await;
        let mut sessions: Vec<_> = candidates.iter().map(|c| c.session_id.clone()).collect();
        sessions.sort();
        assert_eq!(sessions, ["moved", "remapped"]);
        {
            let mut agents = store.agents.write().await;
            // Moved on between the read and the mark.
            agents.get_mut("moved").unwrap().state_entered_at = now;
            // Same numeric pane, another tmux server: the sample is not its.
            agents.get_mut("remapped").unwrap().tmux_socket = Some("/tmp/b".into());
        }
        let changed = store
            .settle_unverified_working(
                candidates.into_iter().map(|c| (c, long_quiet)).collect(),
                STALE_WORKING_AFTER,
                now,
            )
            .await;
        assert_eq!(changed, 0);
        // A row that became hook-owned under the lock is not marked either.
        let candidates: Vec<_> = store.unverified_working_candidates(now).await;
        {
            let mut agents = store.agents.write().await;
            agents.get_mut("remapped").unwrap().state_source = Some(
                crate::provenance::StateProvenance::new(crate::provenance::StateSource::Hook, now),
            );
        }
        let changed = store
            .settle_unverified_working(
                candidates.into_iter().map(|c| (c, long_quiet)).collect(),
                STALE_WORKING_AFTER,
                now,
            )
            .await;
        assert_eq!(changed, 0);
        // A mark left on a row that is no longer Working is never read.
        let mut row = store.by_session("moved").await.unwrap();
        row.working_unverified_since = Some(now);
        row.state = AgentState::Idle;
        assert!(row.working_unverified().is_none());
    }

    #[tokio::test]
    async fn task_rows_are_unverified_candidates_only_with_a_launch_tend_can_check() {
        let store = Store::shared();
        let now = OffsetDateTime::now_utc();
        let long_ago = now - time::Duration::hours(4);
        let pty = SurfaceRef {
            kind: crate::event::SurfaceKind::Pty,
            id: "pty:1".into(),
            workspace: None,
        };
        let cmux = SurfaceRef {
            kind: crate::event::SurfaceKind::Cmux,
            id: "c:1".into(),
            workspace: None,
        };
        store
            .register_task("paneless".into(), Some(11), None, None, None)
            .await
            .unwrap();
        store
            .register_task("paned".into(), Some(12), None, Some("%7".into()), None)
            .await
            .unwrap();
        store
            .register_surface_task("pty".into(), Some(13), None, pty, None)
            .await
            .unwrap();
        store
            .register_surface_task("cmux".into(), Some(14), None, cmux, None)
            .await
            .unwrap();
        store
            .register_task("pidless".into(), None, None, None, None)
            .await
            .unwrap();
        store
            .register_task("hooked".into(), Some(16), None, None, None)
            .await
            .unwrap();
        {
            let mut agents = store.agents.write().await;
            for agent in agents.values_mut() {
                agent.state_entered_at = long_ago;
                agent.started_at = long_ago;
            }
            agents.get_mut("hooked").unwrap().state_source = Some(
                crate::provenance::StateProvenance::new(crate::provenance::StateSource::Hook, now),
            );
        }
        let candidates = store.unverified_working_candidates(now).await;
        let mut found: Vec<_> = candidates
            .iter()
            .map(|c| {
                let launch = c.launch.as_ref().unwrap();
                (
                    c.session_id.as_str(),
                    c.pane.as_deref(),
                    launch.pid,
                    launch.surface.as_deref(),
                )
            })
            .collect();
        found.sort_unstable();
        assert_eq!(
            found,
            [
                ("paned", Some("%7"), 12, None),
                ("paneless", None, 11, None),
                ("pty", None, 13, Some("pty:1")),
            ]
        );
        // The same name re-registered for another process between the
        // sample and the mark is another launch: left alone.
        let paneless = candidates
            .into_iter()
            .find(|c| c.session_id == "paneless")
            .unwrap();
        {
            let mut agents = store.agents.write().await;
            agents.get_mut("paneless").unwrap().pid = Some(99);
        }
        let changed = store
            .settle_unverified_working(vec![(paneless, Some(long_ago))], STALE_WORKING_AFTER, now)
            .await;
        assert_eq!(changed, 0);
        assert!(store
            .by_session("paneless")
            .await
            .unwrap()
            .working_unverified()
            .is_none());
    }

    #[tokio::test]
    async fn mark_stuck_idle_flips_old_waiting_input_to_idle() {
        // Codex permission-grant case: row gets pinned to
        // WaitingInput by `permission_request`, user grants and
        // Codex resumes without firing another hook. The sweep
        // recovers the row after `threshold` of inactivity.
        let store = Store::shared();
        let stale_at = OffsetDateTime::now_utc() - time::Duration::hours(1);
        store
            .apply(&AgentEvent::Started {
                id: id("c"),
                at: stale_at,
            })
            .await;
        store
            .apply(&AgentEvent::NotificationFired {
                id: id("c"),
                level: NotificationLevel::NeedsInput,
                message: "codex permission: shell".into(),
                at: stale_at,
            })
            .await;
        assert_eq!(
            store.by_session("c").await.unwrap().state,
            AgentState::WaitingInput
        );

        let mut rx = store.subscribe();
        let flipped = store
            .mark_stuck_idle_from(AgentState::WaitingInput, Duration::from_secs(60))
            .await;
        assert_eq!(flipped, 1);
        assert_eq!(store.by_session("c").await.unwrap().state, AgentState::Idle);
        let t = rx.try_recv().expect("transition broadcast");
        assert_eq!(t.from, AgentState::WaitingInput);
        assert_eq!(t.to, AgentState::Idle);
    }

    #[tokio::test]
    async fn mark_stuck_idle_only_sweeps_target_state() {
        // Asking for the WaitingInput sweep does not touch a
        // Working row — the two timeouts must stay independent.
        let store = Store::shared();
        let stale_at = OffsetDateTime::now_utc() - time::Duration::hours(1);
        store
            .apply(&AgentEvent::Started {
                id: id("w"),
                at: stale_at,
            })
            .await;
        store
            .apply(&AgentEvent::PromptSubmitted {
                id: id("w"),
                prompt: "p".into(),
                at: stale_at,
            })
            .await;
        let flipped = store
            .mark_stuck_idle_from(AgentState::WaitingInput, Duration::from_secs(60))
            .await;
        assert_eq!(flipped, 0);
        assert_eq!(
            store.by_session("w").await.unwrap().state,
            AgentState::Working
        );
    }

    #[tokio::test]
    async fn mark_stuck_idle_skips_recent_working() {
        // An agent that just transitioned to Working should NOT be
        // flipped: real long-running tasks would be falsely marked
        // idle. The cutoff is `now - threshold`; recent activity
        // beats the cutoff and survives.
        let store = Store::shared();
        let now = OffsetDateTime::now_utc();
        store
            .apply(&AgentEvent::Started {
                id: id("s"),
                at: now,
            })
            .await;
        store
            .apply(&AgentEvent::PromptSubmitted {
                id: id("s"),
                prompt: "fresh".into(),
                at: now,
            })
            .await;
        let flipped = store
            .mark_stuck_idle_from(AgentState::Working, Duration::from_secs(60))
            .await;
        assert_eq!(flipped, 0);
        assert_eq!(
            store.by_session("s").await.unwrap().state,
            AgentState::Working
        );
    }

    #[tokio::test]
    async fn mark_stuck_idle_zero_threshold_is_noop() {
        let store = Store::shared();
        let stale_at = OffsetDateTime::now_utc() - time::Duration::hours(2);
        store
            .apply(&AgentEvent::Started {
                id: id("s"),
                at: stale_at,
            })
            .await;
        store
            .apply(&AgentEvent::PromptSubmitted {
                id: id("s"),
                prompt: "ancient".into(),
                at: stale_at,
            })
            .await;
        // Even a hours-stale agent stays Working when the sweep is
        // disabled (Duration::ZERO).
        let flipped = store
            .mark_stuck_idle_from(AgentState::Working, Duration::ZERO)
            .await;
        assert_eq!(flipped, 0);
        assert_eq!(
            store.by_session("s").await.unwrap().state,
            AgentState::Working
        );
    }

    #[tokio::test]
    async fn started_dedupes_previous_session_in_same_pane() {
        let store = Store::shared();
        let t0 = datetime!(2026-04-24 12:00:00 UTC);
        let t1 = datetime!(2026-04-24 12:05:00 UTC);

        // First session starts on pane %1 and is happily working.
        store
            .apply(&AgentEvent::Started {
                id: id("first"),
                at: t0,
            })
            .await;
        store
            .apply(&AgentEvent::PromptSubmitted {
                id: id("first"),
                prompt: "do a thing".into(),
                at: t0,
            })
            .await;
        assert_eq!(
            store.by_session("first").await.unwrap().state,
            AgentState::Working
        );

        // A fresh session opens in the same pane — e.g. user closed the old
        // agent and launched a new one without the adapter ever seeing a
        // SessionEnded. The old row must flip to Stopped.
        store
            .apply(&AgentEvent::Started {
                id: id("second"),
                at: t1,
            })
            .await;

        assert_eq!(
            store.by_session("first").await.unwrap().state,
            AgentState::Stopped
        );
        assert_eq!(
            store.by_session("second").await.unwrap().state,
            AgentState::Idle
        );
    }

    #[tokio::test]
    async fn gc_removes_old_stopped_agents() {
        let store = Store::shared();
        let stale = OffsetDateTime::now_utc() - time::Duration::hours(2);
        store
            .apply(&AgentEvent::Started {
                id: id("s"),
                at: stale,
            })
            .await;
        store
            .apply(&AgentEvent::SessionEnded {
                id: id("s"),
                at: stale,
            })
            .await;
        let removed = store.gc(time::Duration::hours(1)).await;
        assert_eq!(removed, 1);
        assert!(store.by_session("s").await.is_none());
    }

    #[tokio::test]
    async fn subscribe_receives_state_transition() {
        let store = Store::shared();
        let now = datetime!(2026-04-24 12:00:00 UTC);

        // Subscribe BEFORE applying; otherwise the event is missed.
        let mut rx = store.subscribe();

        // Seed the agent so its prior state is known (Starting -> Idle on
        // Started). Drain that transition so the assertion below targets
        // the one we care about.
        store
            .apply(&AgentEvent::Started {
                id: id("s"),
                at: now,
            })
            .await;
        let first = rx.recv().await.unwrap();
        assert_eq!(first.from, AgentState::Starting);
        assert_eq!(first.to, AgentState::Idle);

        store
            .apply(&AgentEvent::PromptSubmitted {
                id: id("s"),
                prompt: "hello".into(),
                at: now,
            })
            .await;

        let t = rx.recv().await.unwrap();
        assert_eq!(t.from, AgentState::Idle);
        assert_eq!(t.to, AgentState::Working);
        assert_eq!(t.agent.session_id, "s");
        assert_eq!(t.agent.last_prompt.as_deref(), Some("hello"));
    }

    #[tokio::test]
    async fn synthetic_started_idempotent_on_same_pane() {
        let store = Store::shared();
        let now = datetime!(2026-04-24 12:00:00 UTC);

        // First synthetic from `tend sync` lands an Idle agent on %1.
        let synthetic = AgentId {
            tmux_socket: None,
            kind: AgentKind::ClaudeCode,
            session_id: "synthetic-%1".into(),
            surface: None,
            pane: Some("%1".into()),
            cwd: None,
        };
        store
            .apply(&AgentEvent::Started {
                id: synthetic.clone(),
                at: now,
            })
            .await;
        assert_eq!(store.snapshot().await.len(), 1);

        // Re-running discovery must not create a duplicate or wipe the
        // first entry's started_at — it's a no-op.
        let later = datetime!(2026-04-24 12:30:00 UTC);
        store
            .apply(&AgentEvent::Started {
                id: synthetic,
                at: later,
            })
            .await;
        let snap = store.snapshot().await;
        assert_eq!(snap.len(), 1);
        assert_eq!(snap[0].started_at, now);
    }

    fn placeholder(kind: AgentKind) -> AgentId {
        AgentId {
            tmux_socket: None,
            kind,
            session_id: "synthetic-%1".into(),
            surface: None,
            pane: Some("%1".into()),
            cwd: None,
        }
    }

    /// How the screen detector names a row's agent.
    fn named(kind: AgentKind, at: OffsetDateTime) -> AgentEvent {
        AgentEvent::Heartbeat {
            id: placeholder(kind),
            model: Some("codex".into()),
            context_used_pct: None,
            cost_usd: None,
            rate_limit_5h_pct: None,
            rate_limit_5h_resets_at: None,
            rate_limit_7d_pct: None,
            rate_limit_7d_resets_at: None,
            at,
        }
    }

    /// Discovery names what runs in the pane; it knows nothing of a session's
    /// state. A row the screen detector keeps (kind `Unknown`) or one of the
    /// same kind stays as it is.
    #[tokio::test]
    async fn a_repeated_placeholder_start_keeps_the_state_of_a_live_row() {
        let now = datetime!(2026-04-24 12:00:00 UTC);
        for kind in [AgentKind::Unknown, AgentKind::Codex] {
            let store = Store::shared();
            store
                .apply(&AgentEvent::NotificationFired {
                    id: placeholder(kind),
                    level: crate::event::NotificationLevel::NeedsInput,
                    message: "codex is waiting".into(),
                    at: now,
                })
                .await;
            store.apply(&named(kind, now)).await;
            let before = store.snapshot().await;
            assert_eq!(before[0].state, AgentState::WaitingInput);
            let mut transitions = store.subscribe();

            store
                .apply(&AgentEvent::Started {
                    id: placeholder(AgentKind::Codex),
                    at: now + time::Duration::seconds(30),
                })
                .await;

            let after = store.snapshot().await;
            assert_eq!(after.len(), 1);
            assert_eq!(after[0].state, AgentState::WaitingInput, "{kind:?}");
            assert_eq!(after[0].last_activity_at, before[0].last_activity_at);
            // The process proves which agent it is, so the row says so.
            assert_eq!(after[0].kind, AgentKind::Codex, "{kind:?}");
            assert!(transitions.try_recv().is_err(), "{kind:?}");
        }
    }

    /// A screen row has no kind, only the agent's name. One restored from
    /// before a daemon restart may be about an agent that has since left, and
    /// its question must not outlive it, above all under an agent whose screen
    /// is never read.
    #[tokio::test]
    async fn a_placeholder_start_replaces_a_screen_row_of_another_agent() {
        let now = datetime!(2026-04-24 12:00:00 UTC);
        for (found, expected) in [
            (AgentKind::Codex, AgentState::WaitingInput),
            (AgentKind::Opencode, AgentState::Idle),
        ] {
            let store = Store::shared();
            store
                .apply(&AgentEvent::NotificationFired {
                    id: placeholder(AgentKind::Unknown),
                    level: crate::event::NotificationLevel::NeedsInput,
                    message: "codex is waiting".into(),
                    at: now,
                })
                .await;
            store.apply(&named(AgentKind::Unknown, now)).await;
            store
                .apply(&AgentEvent::Started {
                    id: placeholder(found),
                    at: now + time::Duration::seconds(30),
                })
                .await;
            let rows = store.snapshot().await;
            assert_eq!(rows.len(), 1);
            assert_eq!(rows[0].state, expected, "{found:?}");
        }
    }

    /// A task may be registered under any name, a placeholder's included.
    #[tokio::test]
    async fn a_placeholder_start_leaves_a_task_of_that_name_alone() {
        let now = datetime!(2026-04-24 12:00:00 UTC);
        let store = Store::shared();
        let working = AgentEvent::ToolStarted {
            id: placeholder(AgentKind::Task),
            tool: "build".into(),
            subagent: None,
            command: None,
            at: now,
        };
        store.apply(&working).await;
        store
            .apply(&AgentEvent::Started {
                id: placeholder(AgentKind::ClaudeCode),
                at: now + time::Duration::seconds(30),
            })
            .await;
        let rows = store.snapshot().await;
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].kind, AgentKind::Task);
        assert_eq!(rows[0].state, AgentState::Working);
    }

    /// Another agent in the pane is another session, whether or not the end
    /// of the first was seen. The row takes its kind, so discovery knows it on
    /// the next pass instead of announcing it every time.
    #[tokio::test]
    async fn a_placeholder_start_of_another_agent_replaces_the_row() {
        let now = datetime!(2026-04-24 12:00:00 UTC);
        let later = now + time::Duration::seconds(30);
        for ended in [false, true] {
            let store = Store::shared();
            store
                .apply(&AgentEvent::NotificationFired {
                    id: placeholder(AgentKind::Codex),
                    level: crate::event::NotificationLevel::NeedsInput,
                    message: "codex is waiting".into(),
                    at: now,
                })
                .await;
            if ended {
                store
                    .apply(&AgentEvent::SessionEnded {
                        id: placeholder(AgentKind::Codex),
                        at: now,
                    })
                    .await;
            }
            store
                .apply(&AgentEvent::Started {
                    id: placeholder(AgentKind::ClaudeCode),
                    at: later,
                })
                .await;
            let rows = store.snapshot().await;
            assert_eq!(rows.len(), 1);
            assert_eq!(rows[0].kind, AgentKind::ClaudeCode, "ended: {ended}");
            assert_eq!(rows[0].state, AgentState::Idle);
            assert_eq!(rows[0].started_at, later);
        }
    }

    #[tokio::test]
    async fn a_placeholder_start_revives_a_stopped_screen_row() {
        let now = datetime!(2026-04-24 12:00:00 UTC);
        let store = Store::shared();
        for event in [
            AgentEvent::Started {
                id: placeholder(AgentKind::Unknown),
                at: now,
            },
            AgentEvent::SessionEnded {
                id: placeholder(AgentKind::Unknown),
                at: now,
            },
            AgentEvent::Started {
                id: placeholder(AgentKind::Codex),
                at: now + time::Duration::seconds(30),
            },
        ] {
            store.apply(&event).await;
        }
        let rows = store.snapshot().await;
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].state, AgentState::Idle);
    }

    #[tokio::test]
    async fn synthetic_started_distinguishes_same_pane_id_on_different_sockets() {
        let store = Store::shared();
        let now = datetime!(2026-04-24 12:00:00 UTC);

        for (session_id, socket) in [
            ("synthetic-7:default:%1", "default"),
            ("synthetic-4:amux:%1", "amux"),
        ] {
            store
                .apply(&AgentEvent::Started {
                    id: AgentId {
                        kind: AgentKind::ClaudeCode,
                        session_id: session_id.into(),
                        surface: None,
                        pane: Some("%1".into()),
                        tmux_socket: Some(socket.into()),
                        cwd: None,
                    },
                    at: now,
                })
                .await;
        }

        let snap = store.snapshot().await;
        assert_eq!(snap.len(), 2);
        assert!(snap.iter().all(|agent| agent.state == AgentState::Idle));
        assert!(snap
            .iter()
            .any(|agent| agent.tmux_socket.as_deref() == Some("default")));
        assert!(snap
            .iter()
            .any(|agent| agent.tmux_socket.as_deref() == Some("amux")));
    }

    /// A row stamped with the wrong endpoint for its pane (older hook binaries
    /// attributed a tmux pane inside a cmux tab to the cmux socket) heals on
    /// the next hook event that names the same pane with the right socket: the
    /// hook reads `$TMUX` from inside the pane, so it is the authority. A
    /// socket-less follow-up never clears the endpoint, and a respelling of
    /// the same endpoint is not a change.
    #[tokio::test]
    async fn apply_reattributes_same_pane_to_the_hook_endpoint() {
        let store = Store::shared();
        let t0 = datetime!(2026-09-02 12:00:00 UTC);
        let t1 = datetime!(2026-09-02 12:01:00 UTC);
        let t2 = datetime!(2026-09-02 12:02:00 UTC);
        let id_with = |socket: Option<&str>| AgentId {
            kind: AgentKind::ClaudeCode,
            session_id: "s-31".into(),
            surface: None,
            pane: Some("%31".into()),
            tmux_socket: socket.map(Into::into),
            cwd: None,
        };

        store
            .apply(&AgentEvent::Started {
                id: id_with(Some("/Users/me/.local/state/cmux/cmux.sock")),
                at: t0,
            })
            .await;
        let snap = store.snapshot().await;
        assert_eq!(snap.len(), 1);
        assert_eq!(snap[0].tmux_socket.as_deref(), Some("cmux.sock"));

        // The corrected hook names the same pane with the real tmux socket.
        store
            .apply(&AgentEvent::PromptSubmitted {
                id: id_with(Some("/private/tmp/tmux-501/default")),
                prompt: "hello".into(),
                at: t1,
            })
            .await;
        let snap = store.snapshot().await;
        assert_eq!(
            snap.len(),
            1,
            "same session id: the row is updated, not duplicated"
        );
        assert_eq!(snap[0].tmux_socket.as_deref(), Some("default"));

        // Socket-less and respelled follow-ups leave the healed endpoint alone.
        store
            .apply(&AgentEvent::PromptSubmitted {
                id: id_with(None),
                prompt: "again".into(),
                at: t2,
            })
            .await;
        store
            .apply(&AgentEvent::PromptSubmitted {
                id: id_with(Some("/tmp/tmux-501/default")),
                prompt: "respelled".into(),
                at: t2,
            })
            .await;
        assert_eq!(
            store.snapshot().await[0].tmux_socket.as_deref(),
            Some("default")
        );
    }

    /// A multiplexer restart renumbers panes and the agent resumes in a new
    /// one. Its hooks must move the session there, or its identity stays on
    /// an id that now belongs to another agent. Codex is the exception: its
    /// shared app-server's hooks carry another pane's `$TMUX_PANE`.
    #[tokio::test]
    async fn a_resumed_session_follows_its_hook_into_a_new_pane() {
        let store = Store::shared();
        let t0 = datetime!(2026-10-14 08:00:00 UTC);
        let id = |kind, session: &str, pane: &str| AgentId {
            tmux_socket: Some("/tmp/rmux-1/default".into()),
            kind,
            session_id: session.into(),
            surface: None,
            pane: Some(pane.into()),
            cwd: None,
        };
        for (kind, session) in [
            (AgentKind::ClaudeCode, "claude-s"),
            (AgentKind::Codex, "codex-t"),
        ] {
            store
                .apply(&AgentEvent::Started {
                    id: id(kind, session, "rmux:%13"),
                    at: t0,
                })
                .await;
            store
                .apply(&AgentEvent::PromptSubmitted {
                    id: id(kind, session, "rmux:%20"),
                    prompt: "after the restart".into(),
                    at: t0 + time::Duration::minutes(1),
                })
                .await;
        }
        let snap = store.snapshot().await;
        let pane = |session: &str| {
            snap.iter()
                .find(|a| a.session_id == session)
                .and_then(|a| a.pane.clone())
        };
        assert_eq!(pane("claude-s").as_deref(), Some("rmux:%20"));
        assert_eq!(
            pane("codex-t").as_deref(),
            Some("rmux:%13"),
            "a Codex hook's pane is borrowed from the shared app-server"
        );
    }

    #[tokio::test]
    async fn real_started_replaces_synthetic_on_same_pane() {
        let store = Store::shared();
        let t0 = datetime!(2026-04-24 12:00:00 UTC);
        let t1 = datetime!(2026-04-24 12:01:00 UTC);

        // Discovery synthesizes a placeholder.
        store
            .apply(&AgentEvent::Started {
                id: AgentId {
                    tmux_socket: None,
                    kind: AgentKind::ClaudeCode,
                    session_id: "synthetic-%7".into(),
                    surface: None,
                    pane: Some("%7".into()),
                    cwd: None,
                },
                at: t0,
            })
            .await;

        // A real hook arrives — same pane, real session id. The synthetic
        // should be replaced (gone), leaving exactly one entry under the
        // canonical session id.
        store
            .apply(&AgentEvent::Started {
                id: AgentId {
                    tmux_socket: None,
                    kind: AgentKind::ClaudeCode,
                    session_id: "real-sess".into(),
                    surface: None,
                    pane: Some("%7".into()),
                    cwd: Some("/work".into()),
                },
                at: t1,
            })
            .await;

        let snap = store.snapshot().await;
        assert_eq!(snap.len(), 1, "synthetic should have been removed");
        assert_eq!(snap[0].session_id, "real-sess");
        assert_eq!(snap[0].cwd.as_deref(), Some("/work"));
        assert_eq!(snap[0].state, AgentState::Idle);
        assert!(store.by_session("synthetic-%7").await.is_none());
    }

    #[tokio::test]
    async fn later_real_event_binds_paneless_session_and_removes_synthetic() {
        let store = Store::shared();
        let t0 = datetime!(2026-04-24 12:00:00 UTC);
        let t1 = datetime!(2026-04-24 12:01:00 UTC);
        let t2 = datetime!(2026-04-24 12:02:00 UTC);

        // Discovery sees Codex in the pane, while SessionStart arrives
        // without TMUX_PANE and creates a separate paneless real row.
        store
            .apply(&AgentEvent::Started {
                id: AgentId {
                    kind: AgentKind::Codex,
                    session_id: "synthetic-%7".into(),
                    surface: None,
                    pane: Some("%7".into()),
                    tmux_socket: None,
                    cwd: None,
                },
                at: t0,
            })
            .await;
        store
            .apply(&AgentEvent::Started {
                id: AgentId {
                    kind: AgentKind::Codex,
                    session_id: "real-sess".into(),
                    surface: None,
                    pane: None,
                    tmux_socket: None,
                    cwd: Some("/work".into()),
                },
                at: t1,
            })
            .await;
        assert_eq!(store.snapshot().await.len(), 2);

        // A later hook recovers the pane through ancestry. SessionStart is
        // not repeated, so the ordinary event must heal both identity and
        // the stale synthetic placeholder.
        store
            .apply(&AgentEvent::ToolStarted {
                id: AgentId {
                    kind: AgentKind::Codex,
                    session_id: "real-sess".into(),
                    surface: None,
                    pane: Some("%7".into()),
                    tmux_socket: None,
                    cwd: Some("/work".into()),
                },
                tool: "Bash".into(),
                subagent: None,
                command: None,
                at: t2,
            })
            .await;

        let snap = store.snapshot().await;
        assert_eq!(snap.len(), 1, "late pane binding should remove synthetic");
        assert_eq!(snap[0].session_id, "real-sess");
        assert_eq!(snap[0].pane.as_deref(), Some("%7"));
        assert_eq!(snap[0].state, AgentState::Working);
        assert!(store.by_session("synthetic-%7").await.is_none());
    }

    #[tokio::test]
    async fn synthetic_skipped_when_real_agent_present() {
        let store = Store::shared();
        let t0 = datetime!(2026-04-24 12:00:00 UTC);

        // Real agent already known via a prior hook.
        store
            .apply(&AgentEvent::Started {
                id: AgentId {
                    tmux_socket: None,
                    kind: AgentKind::ClaudeCode,
                    session_id: "real-sess".into(),
                    surface: None,
                    pane: Some("%9".into()),
                    cwd: None,
                },
                at: t0,
            })
            .await;

        // `tend sync` runs and tries to backfill the same pane.
        store
            .apply(&AgentEvent::Started {
                id: AgentId {
                    tmux_socket: None,
                    kind: AgentKind::ClaudeCode,
                    session_id: "synthetic-%9".into(),
                    surface: None,
                    pane: Some("%9".into()),
                    cwd: None,
                },
                at: t0,
            })
            .await;

        let snap = store.snapshot().await;
        assert_eq!(snap.len(), 1);
        assert_eq!(snap[0].session_id, "real-sess");
    }

    #[tokio::test]
    async fn no_transition_when_state_unchanged() {
        let store = Store::shared();
        let now = datetime!(2026-04-24 12:00:00 UTC);

        store
            .apply(&AgentEvent::Started {
                id: id("s"),
                at: now,
            })
            .await;

        let mut rx = store.subscribe();

        // Heartbeat updates metadata only — no state change, no broadcast.
        store
            .apply(&AgentEvent::Heartbeat {
                id: id("s"),
                model: Some("Opus".into()),
                context_used_pct: None,
                cost_usd: None,
                rate_limit_5h_pct: None,
                rate_limit_5h_resets_at: None,
                rate_limit_7d_pct: None,
                rate_limit_7d_resets_at: None,
                at: now,
            })
            .await;

        // A 50ms window is plenty — the send is synchronous-ish (tokio
        // broadcast send is non-blocking) and we're on a single runtime.
        let res = tokio::time::timeout(std::time::Duration::from_millis(50), rx.recv()).await;
        assert!(res.is_err(), "expected no transition, got {res:?}");
    }

    /// A fresh thread behind Codex's shared app-server reports no pane, and
    /// the screen detector may own the pane's placeholder as `Unknown`. The
    /// live process scan's Codex host is then the only pane evidence: a
    /// unique cwd adopts it, two Codex panes at that cwd adopt neither.
    #[tokio::test]
    async fn paneless_codex_adopts_a_live_codex_host_without_a_codex_placeholder() {
        let t0 = datetime!(2026-10-02 04:00:00 UTC);
        let started =
            |kind, sid: &str, pane: Option<&str>, cwd: Option<&str>| AgentEvent::Started {
                id: AgentId {
                    tmux_socket: None,
                    kind,
                    session_id: sid.into(),
                    surface: None,
                    pane: pane.map(str::to_owned),
                    cwd: cwd.map(str::to_owned),
                },
                at: t0,
            };
        let host = |id: &str, cwd: &str| {
            let mut p = pane(id);
            p.current_path = cwd.into();
            p
        };

        let store = Store::shared();
        store
            .apply(&started(
                AgentKind::Unknown,
                "synthetic-%204",
                Some("%204"),
                None,
            ))
            .await;
        store
            .apply(&started(
                AgentKind::Codex,
                "01a0fad4",
                None,
                Some("/scratch/e2e"),
            ))
            .await;
        let live = [host("%204", "/scratch/e2e")];
        assert_eq!(store.correlate_paneless_codex_union(&live, &[]).await, 0);
        assert_eq!(store.correlate_paneless_codex_union(&live, &live).await, 1);
        let snap = store.snapshot().await;
        let real = snap.iter().find(|a| a.session_id == "01a0fad4").unwrap();
        assert_eq!(real.pane.as_deref(), Some("%204"));

        let store = Store::shared();
        store
            .apply(&started(AgentKind::Codex, "fresh", None, Some("/repo")))
            .await;
        let live = [host("%5", "/repo"), host("%6", "/repo")];
        assert_eq!(store.correlate_paneless_codex_union(&live, &live).await, 0);
    }

    /// Two fresh threads prompted in one cwd before either bound: the live
    /// hosts are contested, and each pane's screen shows one thread's prompt.
    #[tokio::test]
    async fn contested_codex_cwd_binds_by_the_prompt_on_screen() {
        let t0 = datetime!(2026-10-02 05:00:00 UTC);
        let store = Store::shared();
        for (sid, prompt) in [
            ("thread-a", "Review the auth middleware for token leaks"),
            ("thread-b", "Write migration tests for the billing schema"),
        ] {
            let id = AgentId {
                tmux_socket: None,
                kind: AgentKind::Codex,
                session_id: sid.into(),
                surface: None,
                pane: None,
                cwd: Some("/repo".into()),
            };
            store
                .apply(&AgentEvent::Started {
                    id: id.clone(),
                    at: t0,
                })
                .await;
            store
                .apply(&AgentEvent::PromptSubmitted {
                    id,
                    prompt: prompt.into(),
                    at: t0,
                })
                .await;
            assert!(store.is_unplaced_codex(sid).await);
        }
        let host = |id: &str| {
            let mut p = pane(id);
            p.current_path = "/repo".into();
            p
        };
        let hosts = [host("%1"), host("%2")];
        assert_eq!(
            store.correlate_paneless_codex_union(&hosts, &hosts).await,
            0
        );
        let contested = store.contested_codex_hosts(&hosts).await;
        assert_eq!(contested.len(), 2);

        let screens = vec![
            (
                hosts[0].clone(),
                "› Write migration tests for the\n  billing schema\n".to_string(),
            ),
            (
                hosts[1].clone(),
                "› Review the auth middleware for token leaks\n".to_string(),
            ),
        ];
        assert_eq!(store.correlate_paneless_codex_by_prompt(&screens).await, 2);
        let snap = store.snapshot().await;
        let pane_of = |sid: &str| {
            snap.iter()
                .find(|a| a.session_id == sid)
                .and_then(|a| a.pane.clone())
        };
        assert_eq!(pane_of("thread-a").as_deref(), Some("%2"));
        assert_eq!(pane_of("thread-b").as_deref(), Some("%1"));
        assert!(store.contested_codex_hosts(&hosts).await.is_empty());
        assert!(!store.is_unplaced_codex("thread-a").await);
    }

    /// `/new` inside a bound TUI: the newer thread whose prompt is on that
    /// pane takes it over and its predecessor stops; an older unbound thread
    /// can never take a pane from a thread prompted after it.
    #[tokio::test]
    async fn newer_thread_on_screen_takes_over_its_predecessors_pane() {
        let t0 = datetime!(2026-10-02 06:00:00 UTC);
        let store = Store::shared();
        let prompt = |sid: &str, pane: Option<&str>, text: &str, at| {
            let id = AgentId {
                tmux_socket: pane.map(|_| "default".to_owned()),
                kind: AgentKind::Codex,
                session_id: sid.into(),
                surface: None,
                pane: pane.map(str::to_owned),
                cwd: Some("/repo".into()),
            };
            AgentEvent::PromptSubmitted {
                id,
                prompt: text.into(),
                at,
            }
        };
        let first = "First thread: reply with exactly the word ready";
        let second = "Second thread after slash new: reply ready";
        store.apply(&prompt("old", Some("%1"), first, t0)).await;
        store
            .apply(&prompt(
                "new",
                None,
                second,
                t0 + time::Duration::seconds(30),
            ))
            .await;
        let mut host = pane("%1");
        host.current_path = "/repo".into();
        host.socket = Some("default".into());
        let hosts = [host.clone()];
        assert_eq!(
            store.correlate_paneless_codex_union(&hosts, &hosts).await,
            0
        );
        assert_eq!(store.contested_codex_hosts(&hosts).await.len(), 1);

        let screen = format!("› {second}\n• ready\n");
        assert_eq!(
            store
                .correlate_paneless_codex_by_prompt(&[(host.clone(), screen)])
                .await,
            1
        );
        let snap = store.snapshot().await;
        let row = |sid: &str| snap.iter().find(|a| a.session_id == sid).unwrap().clone();
        assert_eq!(row("new").pane.as_deref(), Some("%1"));
        assert_eq!(row("old").pane, None);
        assert_eq!(row("old").state, AgentState::Stopped);
        assert!(
            !store.is_unplaced_codex("old").await,
            "a stopped thread is not rebound"
        );

        // The reverse: an unbound thread older than the owner never steals.
        let store = Store::shared();
        store.apply(&prompt("stale", None, first, t0)).await;
        store
            .apply(&prompt(
                "owner",
                Some("%1"),
                second,
                t0 + time::Duration::seconds(30),
            ))
            .await;
        let screen = format!("› {first}\n› {second}\n");
        assert_eq!(
            store
                .correlate_paneless_codex_by_prompt(&[(host, screen)])
                .await,
            0
        );
    }

    /// The Codex of a stopped placeholder left the pane, so another thread in
    /// the same directory is not in it.
    #[tokio::test]
    async fn a_stopped_codex_placeholder_hosts_no_paneless_thread() {
        let at = datetime!(2026-04-24 12:00:00 UTC);
        let id = |sid: &str, pane: Option<&str>, cwd: Option<&str>| AgentId {
            tmux_socket: None,
            kind: AgentKind::Codex,
            session_id: sid.into(),
            surface: None,
            pane: pane.map(str::to_owned),
            cwd: cwd.map(str::to_owned),
        };
        let mut left = pane("%1");
        left.current_path = "/left".into();
        for (ended, adopted) in [(false, 1), (true, 0)] {
            let store = Store::shared();
            let placeholder = id("synthetic-%1", Some("%1"), None);
            store
                .apply(&AgentEvent::Started {
                    id: placeholder.clone(),
                    at,
                })
                .await;
            if ended {
                store
                    .apply(&AgentEvent::SessionEnded {
                        id: placeholder,
                        at,
                    })
                    .await;
            }
            store
                .apply(&AgentEvent::Started {
                    id: id("elsewhere", None, Some("/left")),
                    at,
                })
                .await;
            let live = std::slice::from_ref(&left);
            assert_eq!(
                store.correlate_paneless_codex_union(live, &[]).await,
                adopted,
                "ended: {ended}"
            );
        }
    }

    /// A `code_mode_host` codex splits into a synthetic pane placeholder
    /// (discovery) plus a paneless real hook row (the app-server fires hooks
    /// with no `TMUX_PANE`). Reconcile must rejoin them by cwd: the real row
    /// adopts the pane, and the synthetic is demoted in the same pass.
    #[tokio::test]
    async fn reconcile_correlates_paneless_codex_by_cwd() {
        let t0 = datetime!(2026-04-24 12:00:00 UTC);
        let codex = |sid: &str, pane: Option<String>, cwd: Option<String>| AgentEvent::Started {
            id: AgentId {
                tmux_socket: None,
                kind: AgentKind::Codex,
                session_id: sid.into(),
                surface: None,
                pane,
                cwd,
            },
            at: t0,
        };

        // 1:1 pairing — the real hook row adopts the pane, synthetic collapses.
        let store = Store::shared();
        store
            .apply(&codex("synthetic-%1", Some("%1".into()), None))
            .await;
        store
            .apply(&codex("019f-real", None, Some("/Users/jiun/proj".into())))
            .await;
        let mut p = pane("%1");
        p.current_path = "/Users/jiun/proj".into();
        let report = store.reconcile(&[p]).await;
        assert_eq!(report.paneless_correlated, 1, "real row should adopt %1");
        assert_eq!(report.synthetic_demoted, 1, "synthetic collapses same pass");
        let snap = store.snapshot().await;
        assert_eq!(
            snap.iter()
                .find(|a| a.session_id == "019f-real")
                .unwrap()
                .pane
                .as_deref(),
            Some("%1"),
        );
        assert!(!snap.iter().any(|a| a.session_id == "synthetic-%1"));

        // Ambiguous — two paneless rows share a cwd with one candidate pane,
        // so neither is adopted (a wrong pane is worse than none).
        let store = Store::shared();
        store
            .apply(&codex("synthetic-%2", Some("%2".into()), None))
            .await;
        store
            .apply(&codex("real-a", None, Some("/amb".into())))
            .await;
        store
            .apply(&codex("real-b", None, Some("/amb".into())))
            .await;
        let mut p = pane("%2");
        p.current_path = "/amb".into();
        let report = store.reconcile(&[p]).await;
        assert_eq!(report.paneless_correlated, 0, "ambiguous cwd left alone");
        let snap = store.snapshot().await;
        assert!(snap
            .iter()
            .find(|a| a.session_id == "real-a")
            .unwrap()
            .pane
            .is_none());
        assert!(snap
            .iter()
            .find(|a| a.session_id == "real-b")
            .unwrap()
            .pane
            .is_none());

        // No cwd match — a paneless row whose cwd matches no codex pane stays
        // paneless (and a pane with no current_path can't be a candidate).
        let store = Store::shared();
        store
            .apply(&codex("synthetic-%3", Some("%3".into()), None))
            .await;
        store
            .apply(&codex("real-c", None, Some("/elsewhere".into())))
            .await;
        let mut p = pane("%3");
        p.current_path = "/different".into();
        let report = store.reconcile(&[p]).await;
        assert_eq!(report.paneless_correlated, 0, "no cwd match");
        assert!(store
            .snapshot()
            .await
            .iter()
            .find(|a| a.session_id == "real-c")
            .unwrap()
            .pane
            .is_none());
    }

    #[tokio::test]
    async fn resume_binding_repairs_wrong_pane_without_inventing_activity() {
        let store = Store::shared();
        let at = datetime!(2026-10-01 06:00:00 UTC);
        let sid = "01a0f231-262f-77a3-9d42-b36d645fefcd";
        store
            .apply(&AgentEvent::Started {
                id: AgentId {
                    kind: AgentKind::Codex,
                    session_id: sid.into(),
                    surface: None,
                    pane: Some("%183".into()),
                    tmux_socket: None,
                    cwd: Some("/work/tend".into()),
                },
                at,
            })
            .await;
        let mut changes = store.subscribe_changes();
        let mut actual = pane("%181");
        actual.session = "tend".into();
        actual.socket = Some("default".into());
        let bindings = vec![crate::process_tree::ResumeBinding {
            session_id: sid.to_owned(),
            kind: AgentKind::Codex,
            pane: actual,
        }];
        assert_eq!(store.rebind_resumes(&bindings).await, 1);
        assert!(changes.has_changed().unwrap());
        changes.borrow_and_update();
        let agent = store
            .snapshot()
            .await
            .into_iter()
            .find(|a| a.session_id == sid)
            .unwrap();
        assert_eq!(agent.pane.as_deref(), Some("%181"));
        assert_eq!(agent.tmux_session.as_deref(), Some("tend"));
        assert_eq!(agent.last_activity_at, at);
        assert_eq!(store.rebind_resumes(&bindings).await, 0);
        assert!(!changes.has_changed().unwrap());
    }

    /// `tend reload` relaunches Claude as `claude --resume <id>` in a pane whose
    /// id the restart renumbered. The process tree is the evidence, so an idle
    /// resumed Claude is moved before it fires any hook. Other kinds have no
    /// resume evidence and are left to their hooks.
    #[tokio::test]
    async fn a_claude_resume_moves_its_row_without_waiting_for_a_hook() {
        let store = Store::shared();
        let at = datetime!(2026-10-14 08:42:00 UTC);
        let started = |kind, sid: &str| AgentEvent::Started {
            id: AgentId {
                kind,
                session_id: sid.into(),
                surface: None,
                pane: Some("rmux:%66".into()),
                tmux_socket: None,
                cwd: None,
            },
            at,
        };
        let claude = "9e48c8ff-1b70-4a3e-9f32-1581a05f0f75";
        let other = "5b1c2d3e-0000-4000-8000-000000000001";
        store.apply(&started(AgentKind::ClaudeCode, claude)).await;
        store.apply(&started(AgentKind::Antigravity, other)).await;
        let bindings = vec![
            crate::process_tree::ResumeBinding {
                session_id: claude.to_owned(),
                kind: AgentKind::ClaudeCode,
                pane: pane("rmux:%8"),
            },
            crate::process_tree::ResumeBinding {
                session_id: other.to_owned(),
                kind: AgentKind::Antigravity,
                pane: pane("rmux:%9"),
            },
        ];
        assert_eq!(store.rebind_resumes(&bindings).await, 1);
        let snap = store.snapshot().await;
        let pane_of = |sid: &str| {
            snap.iter()
                .find(|a| a.session_id == sid)
                .and_then(|a| a.pane.clone())
        };
        assert_eq!(pane_of(claude).as_deref(), Some("rmux:%8"));
        assert_eq!(pane_of(other).as_deref(), Some("rmux:%66"));
    }

    /// After a multiplexer restart reaped its row, a resumed agent that has
    /// fired no hook yet is registered under its own resume id, replacing the
    /// pane's placeholder. A pane held by another live session is left alone.
    #[tokio::test]
    async fn a_running_resume_with_no_row_is_registered_under_its_own_id() {
        let store = Store::shared();
        let at = OffsetDateTime::now_utc();
        let started = |kind, sid: &str, pane: &str| AgentEvent::Started {
            id: AgentId {
                kind,
                session_id: sid.into(),
                surface: None,
                pane: Some(pane.into()),
                tmux_socket: None,
                cwd: None,
            },
            at,
        };
        // Discovery's placeholder for the resumed pane, and a live session
        // that owns another pane.
        store
            .apply(&started(AgentKind::Codex, "synthetic-%30", "rmux:%30"))
            .await;
        store
            .apply(&started(AgentKind::ClaudeCode, "owner", "rmux:%31"))
            .await;
        let binding = |sid: &str, kind, pane_id: &str| crate::process_tree::ResumeBinding {
            session_id: sid.into(),
            kind,
            pane: pane(pane_id),
        };
        let thread = "01a12f38-89b3-7370-b0e3-39875fb23fc2";
        let bindings = vec![
            binding(thread, AgentKind::Codex, "rmux:%30"),
            binding(
                "01a12f38-0000-7000-8000-000000000001",
                AgentKind::Codex,
                "rmux:%31",
            ),
        ];
        assert_eq!(store.adopt_unrowed_resumes(&bindings).await, 1);
        let snap = store.snapshot().await;
        let on = |pane: &str| {
            snap.iter()
                .filter(|a| a.pane.as_deref() == Some(pane))
                .map(|a| a.session_id.clone())
                .collect::<Vec<_>>()
        };
        assert_eq!(on("rmux:%30"), [thread], "the placeholder is replaced");
        assert_eq!(
            on("rmux:%31"),
            ["owner"],
            "a live session's pane is not taken"
        );
        // Once registered there is nothing left to adopt.
        assert_eq!(store.adopt_unrowed_resumes(&bindings).await, 0);
    }

    fn pane(id: &str) -> PaneInfo {
        PaneInfo {
            dead: None,
            server_started_at: None,
            session_group: None,
            agent_program: None,
            worker_launch_id: None,
            worker_input_readiness: None,
            agent_role: None,
            agent_alias: None,
            workspace_id: None,
            work_id: None,
            socket: None,
            pane_id: id.into(),
            session_id: String::new(),
            session: "s".into(),
            window_id: String::new(),
            window_name: String::new(),
            window_index: "0".into(),
            pane_index: "0".into(),
            tty: String::new(),
            current_command: "claude".into(),
            title: String::new(),
            pane_pid: 0,
            current_path: String::new(),
        }
    }

    /// Start an agent on an arbitrary pane id (any host namespace) so the
    /// cross-host reaping-guard tests can plant `herdr:…` / `zellij:…` / `%N`
    /// rows without the `%1`-defaulting `id()` helper.
    fn started_on(sid: &str, pane_id: &str) -> AgentEvent {
        AgentEvent::Started {
            id: AgentId {
                tmux_socket: None,
                kind: AgentKind::ClaudeCode,
                session_id: sid.into(),
                surface: None,
                pane: Some(pane_id.into()),
                cwd: None,
            },
            at: datetime!(2026-04-24 12:00:00 UTC),
        }
    }

    /// Cross-host reaping guard: a `herdr:`-namespaced row must survive a
    /// **tmux** observation that doesn't contain it. A tmux-backend daemon
    /// physically can't see herdr panes, so their absence from its scan is not
    /// death — reaping them would be fatal during a tmux→herdr migration where
    /// both hosts run at once. The same-host tmux ghost is still reaped.
    #[tokio::test]
    async fn herdr_row_survives_tmux_observation() {
        let store = Store::shared();
        store.apply(&started_on("herdr-live", "herdr:7")).await;
        store.apply(&started_on("tmux-live", "%1")).await;
        store.apply(&started_on("tmux-ghost", "%2")).await;

        // Tmux backend observed only %1. It never enumerates herdr panes.
        let report = store.reconcile_hosted(&[pane("%1")], HostKind::Tmux).await;

        assert_eq!(report.stale_panes_reaped, 1, "only the tmux ghost reaps");
        let ids: Vec<String> = store
            .snapshot()
            .await
            .into_iter()
            .map(|a| a.session_id)
            .collect();
        assert!(ids.contains(&"herdr-live".to_string()), "herdr row exempt");
        assert!(ids.contains(&"tmux-live".to_string()));
        assert!(
            !ids.contains(&"tmux-ghost".to_string()),
            "tmux ghost reaped"
        );
    }

    /// Mirror of the above from the other side: a tmux `%N` row survives a
    /// **herdr** observation. A herdr-backend daemon can't see tmux panes, so
    /// their absence isn't evidence of death. The same-host herdr ghost reaps.
    #[tokio::test]
    async fn tmux_row_survives_herdr_observation() {
        let store = Store::shared();
        store.apply(&started_on("tmux-live", "%9")).await;
        store.apply(&started_on("herdr-live", "herdr:1")).await;
        store.apply(&started_on("herdr-ghost", "herdr:2")).await;

        // Herdr backend observed only herdr:1.
        let report = store
            .reconcile_hosted(&[pane("herdr:1")], HostKind::Herdr)
            .await;

        assert_eq!(report.stale_panes_reaped, 1, "only the herdr ghost reaps");
        let ids: Vec<String> = store
            .snapshot()
            .await
            .into_iter()
            .map(|a| a.session_id)
            .collect();
        assert!(ids.contains(&"tmux-live".to_string()), "tmux row exempt");
        assert!(ids.contains(&"herdr-live".to_string()));
        assert!(
            !ids.contains(&"herdr-ghost".to_string()),
            "herdr ghost reaped"
        );
    }

    /// An unknown-shape pane id (no `%` / `zellij:` / `herdr:` namespace) has
    /// no host classification, so it stays governed by the active backend —
    /// exactly as before the guard existed. Here a tmux observation without it
    /// reaps it. Guards against the exemption silently swallowing legacy rows.
    #[tokio::test]
    async fn unknown_shape_pane_governed_by_active_backend() {
        let store = Store::shared();
        store.apply(&started_on("legacy", "weird-id")).await;

        // Tmux observation contains no matching pane → legacy row reaped,
        // because `pane_id_host_kind("weird-id")` is `None` (not exempt).
        let report = store.reconcile_hosted(&[], HostKind::Tmux).await;

        assert_eq!(report.stale_panes_reaped, 1, "unknown-shape row reaped");
        assert!(store.snapshot().await.is_empty());
    }

    /// Synthetic must lose to a real session even when the real session is
    /// already `Stopped`. Without this rule, a `tend sync` pass after the
    /// real agent ended would re-introduce a synthetic placeholder for the
    /// same pane, producing a duplicate row in `tend watch`.
    /// `tend sync` ran after the user restarted claude in the same pane:
    /// the old real session is `Stopped` but the pane is alive again.
    /// The synthetic placeholder must evict the stale `Stopped` entry
    /// and take over — otherwise `tend status` would report the pane
    /// as `stopped` indefinitely (until a real hook fires, which may
    /// take minutes for an idle claude).
    #[tokio::test]
    async fn synthetic_replaces_stopped_real_on_same_pane() {
        let store = Store::shared();
        let t0 = datetime!(2026-04-24 12:00:00 UTC);

        store
            .apply(&AgentEvent::Started {
                id: AgentId {
                    tmux_socket: None,
                    kind: AgentKind::ClaudeCode,
                    session_id: "real".into(),
                    surface: None,
                    pane: Some("%5".into()),
                    cwd: None,
                },
                at: t0,
            })
            .await;
        store
            .apply(&AgentEvent::SessionEnded {
                id: AgentId {
                    tmux_socket: None,
                    kind: AgentKind::ClaudeCode,
                    session_id: "real".into(),
                    surface: None,
                    pane: Some("%5".into()),
                    cwd: None,
                },
                at: t0,
            })
            .await;
        assert_eq!(
            store.by_session("real").await.unwrap().state,
            AgentState::Stopped
        );

        store
            .apply(&AgentEvent::Started {
                id: AgentId {
                    tmux_socket: None,
                    kind: AgentKind::ClaudeCode,
                    session_id: "synthetic-%5".into(),
                    surface: None,
                    pane: Some("%5".into()),
                    cwd: None,
                },
                at: t0,
            })
            .await;

        let snap = store.snapshot().await;
        assert_eq!(
            snap.len(),
            1,
            "synthetic should evict the stale stopped predecessor"
        );
        assert_eq!(snap[0].session_id, "synthetic-%5");
        assert_ne!(snap[0].state, AgentState::Stopped);
        assert!(
            store.by_session("real").await.is_none(),
            "stale Stopped real session must be evicted"
        );
    }

    /// One pane id, two servers: the reconciler must backfill each agent's
    /// `tmux_session` from the pane on ITS server (socket-tagged rows), and
    /// prefer the default server for legacy untagged rows.
    #[tokio::test]
    async fn reconcile_backfills_session_names_per_socket() {
        let store = Store::shared();
        let t0 = datetime!(2026-04-24 12:00:00 UTC);
        let mk_started = |sid: &str, socket: Option<&str>| AgentEvent::Started {
            id: AgentId {
                kind: AgentKind::ClaudeCode,
                session_id: sid.into(),
                surface: None,
                pane: Some("%1".into()),
                tmux_socket: socket.map(Into::into),
                cwd: None,
            },
            at: t0,
        };
        store
            .apply(&mk_started("on-amux", Some("/tmp/tmux-501/amux")))
            .await;
        store.apply(&mk_started("untagged", None)).await;

        let mut amux_pane = pane("%1");
        amux_pane.socket = Some("amux".into());
        amux_pane.session = "amux-spike".into();
        let mut default_pane = pane("%1");
        default_pane.socket = Some("default".into());
        default_pane.session = "main".into();
        store.reconcile(&[amux_pane, default_pane]).await;

        let on_amux = store.by_session("on-amux").await.expect("agent kept");
        assert_eq!(on_amux.tmux_socket.as_deref(), Some("amux"));
        assert_eq!(on_amux.tmux_session.as_deref(), Some("amux-spike"));
        let untagged = store.by_session("untagged").await.expect("agent kept");
        assert_eq!(untagged.tmux_session.as_deref(), Some("main"));
        assert_eq!(untagged.tmux_socket.as_deref(), Some("default"));

        let before = store.by_session("on-amux").await.unwrap();
        let mut moved = pane("%1");
        moved.socket = Some("amux".into());
        moved.session = "moved-session".into();
        // A partial observation cannot age out the unobserved default row.
        store.refresh_pane_locations(&[moved]).await;
        let after = store.by_session("on-amux").await.unwrap();
        let mut expected = before;
        expected.tmux_session = Some("moved-session".into());
        assert_eq!(
            serde_json::to_value(&after).unwrap(),
            serde_json::to_value(&expected).unwrap()
        );
        assert_eq!(
            store
                .by_session("untagged")
                .await
                .unwrap()
                .tmux_session
                .as_deref(),
            Some("main")
        );
        store.refresh_pane_locations(&[]).await;
        assert_eq!(store.snapshot().await.len(), 2);
    }

    /// A socket-tagged agent whose server no longer has its pane is reaped
    /// even when another server has a same-numbered pane.
    #[tokio::test]
    async fn reconcile_reaps_socket_tagged_agent_when_its_server_lacks_the_pane() {
        let store = Store::shared();
        let t0 = datetime!(2026-04-24 12:00:00 UTC);
        store
            .apply(&AgentEvent::Started {
                id: AgentId {
                    kind: AgentKind::ClaudeCode,
                    session_id: "amux-only".into(),
                    surface: None,
                    pane: Some("%9".into()),
                    tmux_socket: Some("/tmp/tmux-501/amux".into()),
                    cwd: None,
                },
                at: t0,
            })
            .await;
        let mut default_pane = pane("%9");
        default_pane.socket = Some("default".into());
        let report = store.reconcile(&[default_pane]).await;
        assert_eq!(report.stale_panes_reaped, 1);
        assert!(store.by_session("amux-only").await.is_none());
    }

    #[tokio::test]
    async fn rmux_endpoint_path_is_preserved_and_unobserved_endpoint_is_not_reaped() {
        let store = Store::shared();
        let t0 = datetime!(2026-04-24 12:00:00 UTC);
        store
            .apply(&AgentEvent::Started {
                id: AgentId {
                    kind: AgentKind::ClaudeCode,
                    session_id: "rmux-one".into(),
                    surface: None,
                    pane: Some("rmux:%9".into()),
                    tmux_socket: Some("/tmp/rmux-one/default".into()),
                    cwd: None,
                },
                at: t0,
            })
            .await;
        assert_eq!(
            store
                .by_session("rmux-one")
                .await
                .and_then(|agent| agent.tmux_socket)
                .as_deref(),
            Some("/tmp/rmux-one/default"),
        );

        let mut other_server = pane("rmux:%9");
        other_server.socket = Some("/tmp/rmux-two/default".into());
        let report = store
            .reconcile_hosted(&[other_server], HostKind::Rmux)
            .await;
        assert_eq!(report.stale_panes_reaped, 0);
        assert!(store.by_session("rmux-one").await.is_some());
    }

    #[tokio::test]
    async fn rmux_observation_reaps_missing_pane_on_the_same_endpoint() {
        let store = Store::shared();
        let t0 = datetime!(2026-04-24 12:00:00 UTC);
        store
            .apply(&AgentEvent::Started {
                id: AgentId {
                    kind: AgentKind::ClaudeCode,
                    session_id: "rmux-gone".into(),
                    surface: None,
                    pane: Some("rmux:%9".into()),
                    tmux_socket: Some("/tmp/rmux-one/default".into()),
                    cwd: None,
                },
                at: t0,
            })
            .await;

        let mut another_pane = pane("rmux:%10");
        another_pane.socket = Some("/tmp/rmux-one/default".into());
        let report = store
            .reconcile_hosted(&[another_pane], HostKind::Rmux)
            .await;
        assert_eq!(report.stale_panes_reaped, 1);
        assert!(store.by_session("rmux-gone").await.is_none());
    }

    #[tokio::test]
    async fn reconcile_reaps_agents_whose_pane_is_gone() {
        let store = Store::shared();
        let t0 = datetime!(2026-04-24 12:00:00 UTC);
        for sid in ["a", "b", "c"] {
            store
                .apply(&AgentEvent::Started {
                    id: AgentId {
                        tmux_socket: None,
                        kind: AgentKind::ClaudeCode,
                        session_id: sid.into(),
                        surface: None,
                        pane: Some(format!("%{sid}")),
                        cwd: None,
                    },
                    at: t0,
                })
                .await;
        }
        // Only %a is still alive; %b and %c are gone.
        let live = vec![pane("%a")];
        let mut transitions = store.subscribe();

        let report = store.reconcile(&live).await;

        assert_eq!(report.stale_panes_reaped, 2);
        assert_eq!(report.synthetic_demoted, 0);
        assert_eq!(report.duplicates_collapsed, 0);
        let snap = store.snapshot().await;
        assert_eq!(snap.len(), 1);
        assert_eq!(snap[0].session_id, "a");
        let mut stopped = Vec::new();
        for _ in 0..2 {
            let transition = transitions.recv().await.expect("stale pane transition");
            assert_eq!(transition.to, AgentState::Stopped);
            assert_eq!(transition.agent.state, AgentState::Stopped);
            assert_eq!(
                transition.agent.state_entered_at,
                transition.agent.last_activity_at,
            );
            stopped.push(transition.agent.session_id.clone());
        }
        stopped.sort();
        assert_eq!(stopped, ["b", "c"]);
    }

    #[tokio::test]
    async fn reconcile_keeps_paneless_agents_untouched() {
        let store = Store::shared();
        let t0 = datetime!(2026-04-24 12:00:00 UTC);
        store
            .apply(&AgentEvent::Started {
                id: AgentId {
                    tmux_socket: None,
                    kind: AgentKind::ClaudeCode,
                    session_id: "no-pane".into(),
                    surface: None,
                    pane: None,
                    cwd: None,
                },
                at: t0,
            })
            .await;

        let report = store.reconcile(&[]).await;

        assert!(report.is_noop());
        assert!(store.by_session("no-pane").await.is_some());
    }

    /// When a pane has multiple records, reconcile must keep the canonical
    /// one (real > synthetic, alive > stopped, recent > old) and drop the
    /// rest. Demoted synthetics and collapsed real duplicates are reported
    /// separately so operators can tell the two pathologies apart.
    #[tokio::test]
    #[allow(clippy::too_many_lines)] // scenario setup: several planted rows, one assertion pass
    async fn reconcile_collapses_duplicates_with_correct_priority() {
        let store = Store::shared();
        let old = datetime!(2026-04-24 12:00:00 UTC);
        let mid = datetime!(2026-04-24 12:30:00 UTC);
        let new = datetime!(2026-04-24 13:00:00 UTC);

        // Pane %1: synthetic (Idle) + real-old (Stopped) + real-new (Working).
        // Expected winner: real-new (real beats synthetic, alive beats stopped).
        store
            .apply(&AgentEvent::Started {
                id: AgentId {
                    tmux_socket: None,
                    kind: AgentKind::ClaudeCode,
                    session_id: "synthetic-%1".into(),
                    surface: None,
                    pane: Some("%1".into()),
                    cwd: None,
                },
                at: old,
            })
            .await;
        // Force synthetic_started_idempotent guard out of the way: clear
        // synthetic's claim by directly inserting another agent via apply
        // — the existing reconcile logic would normally drop the synthetic
        // when a real Started arrives, so to set up this test we have to
        // bypass that path by forcibly inserting the duplicates after the
        // fact through the lower-level write lock.
        {
            let mut agents = store.agents.write().await;
            agents.insert(
                "real-old".into(),
                Agent {
                    public_omit: None,
                    ask_origin: None,
                    tmux_socket: None,
                    tmux_session: None,
                    kind: AgentKind::ClaudeCode,
                    session_id: "real-old".into(),
                    surface: None,
                    pid: None,
                    workload: crate::WorkloadSummary::default(),
                    subagents: Vec::new(),
                    pane: Some("%1".into()),
                    cwd: None,
                    state: AgentState::Stopped,
                    last_prompt: None,
                    last_prompt_at: None,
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
                    started_at: mid,
                    last_activity_at: mid,
                    state_entered_at: mid,
                    last_prompt_origin: None,
                    last_event_at: None,
                    last_response_at: None,
                    last_input: None,
                    background: None,
                    last_input_after: None,
                    stop_times: None,
                    awaiting_reply: None,
                    working_unverified_since: None,
                },
            );
            agents.insert(
                "real-new".into(),
                Agent {
                    public_omit: None,
                    ask_origin: None,
                    tmux_socket: None,
                    tmux_session: None,
                    kind: AgentKind::ClaudeCode,
                    session_id: "real-new".into(),
                    surface: None,
                    pid: None,
                    workload: crate::WorkloadSummary::default(),
                    subagents: Vec::new(),
                    pane: Some("%1".into()),
                    cwd: None,
                    state: AgentState::Working,
                    last_prompt: None,
                    last_prompt_at: None,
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
                    started_at: new,
                    last_activity_at: new,
                    state_entered_at: new,
                    last_prompt_origin: None,
                    last_event_at: None,
                    last_response_at: None,
                    last_input: None,
                    background: None,
                    last_input_after: None,
                    stop_times: None,
                    awaiting_reply: None,
                    working_unverified_since: None,
                },
            );
        }
        assert_eq!(store.snapshot().await.len(), 3);

        let report = store.reconcile(&[pane("%1")]).await;

        assert_eq!(report.stale_panes_reaped, 0);
        assert_eq!(
            report.synthetic_demoted, 1,
            "synthetic-%1 should be dropped"
        );
        assert_eq!(
            report.duplicates_collapsed, 1,
            "real-old (Stopped) should be collapsed onto real-new"
        );
        let snap = store.snapshot().await;
        assert_eq!(snap.len(), 1);
        assert_eq!(snap[0].session_id, "real-new");
    }

    /// Two real records, both alive — newer wins.
    #[tokio::test]
    async fn reconcile_picks_most_recent_real_when_both_alive() {
        let store = Store::shared();
        let t0 = datetime!(2026-04-24 12:00:00 UTC);
        let t1 = datetime!(2026-04-24 13:00:00 UTC);

        {
            let mut agents = store.agents.write().await;
            for (sid, at) in [("older", t0), ("newer", t1)] {
                agents.insert(
                    sid.into(),
                    Agent {
                        public_omit: None,
                        ask_origin: None,
                        tmux_socket: None,
                        tmux_session: None,
                        kind: AgentKind::ClaudeCode,
                        session_id: sid.into(),
                        surface: None,
                        pid: None,
                        workload: crate::WorkloadSummary::default(),
                        subagents: Vec::new(),
                        pane: Some("%1".into()),
                        cwd: None,
                        state: AgentState::Working,
                        last_prompt: None,
                        last_prompt_at: None,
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
                        started_at: at,
                        last_activity_at: at,
                        state_entered_at: at,
                        last_prompt_origin: None,
                        last_event_at: None,
                        last_response_at: None,
                        last_input: None,
                        background: None,
                        last_input_after: None,
                        stop_times: None,
                        awaiting_reply: None,
                        working_unverified_since: None,
                    },
                );
            }
        }

        let report = store.reconcile(&[pane("%1")]).await;
        assert_eq!(report.duplicates_collapsed, 1);
        let snap = store.snapshot().await;
        assert_eq!(snap.len(), 1);
        assert_eq!(snap[0].session_id, "newer");
    }

    /// `seed_if_absent` is the entry point used by the daemon's
    /// `enrich_from_history` path: it must insert candidates whose
    /// `session_id` isn't yet in the registry, and skip any that are
    /// already present (so a `state.json` rehydrate always wins over a
    /// possibly-staler reconstruction from `prompts.ndjson`).
    #[tokio::test]
    async fn seed_if_absent_inserts_only_new_session_ids() {
        let store = Store::shared();
        let t0 = datetime!(2026-04-28 00:00 UTC);
        // Pre-populate with session "live".
        store
            .apply(&AgentEvent::Started {
                id: AgentId {
                    tmux_socket: None,
                    kind: AgentKind::ClaudeCode,
                    session_id: "live".into(),
                    surface: None,
                    pane: Some("%1".into()),
                    cwd: None,
                },
                at: t0,
            })
            .await;

        // Two candidates: "live" already exists (must skip),
        // "fresh" is new (must insert).
        let mk = |sid: &str, pane: &str, prompt: &str| Agent {
            public_omit: None,
            ask_origin: None,
            tmux_socket: None,
            tmux_session: None,
            kind: AgentKind::ClaudeCode,
            session_id: sid.into(),
            surface: None,
            pid: None,
            workload: crate::WorkloadSummary::default(),
            subagents: Vec::new(),
            pane: Some(pane.into()),
            cwd: None,
            state: AgentState::Idle,
            last_prompt: Some(prompt.into()),
            last_prompt_at: None,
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
            started_at: t0,
            last_activity_at: t0,
            state_entered_at: t0,
            last_prompt_origin: None,
            last_event_at: None,
            last_response_at: None,
            last_input: None,
            background: None,
            last_input_after: None,
            stop_times: None,
            awaiting_reply: None,
            working_unverified_since: None,
        };
        let inserted = store
            .seed_if_absent(vec![
                mk("live", "%1", "should not overwrite"),
                mk("fresh", "%2", "history-derived"),
            ])
            .await;

        assert_eq!(inserted, 1, "only the new session_id should be inserted");
        let snap = store.snapshot().await;
        assert_eq!(snap.len(), 2);
        // The pre-existing "live" agent must keep its original
        // last_prompt (None from the Started event), proving seed
        // didn't clobber it.
        let live = snap.iter().find(|a| a.session_id == "live").unwrap();
        assert!(live.last_prompt.is_none());
        // The fresh seed must carry the candidate's last_prompt.
        let fresh = snap.iter().find(|a| a.session_id == "fresh").unwrap();
        assert_eq!(fresh.last_prompt.as_deref(), Some("history-derived"));
    }

    #[tokio::test]
    async fn state_entered_at_updates_on_transition() {
        let store = Store::shared();
        let t0 = datetime!(2026-05-05 12:00:00 UTC);
        let t1 = datetime!(2026-05-05 12:05:00 UTC);
        store
            .apply(&AgentEvent::Started {
                id: id("t"),
                at: t0,
            })
            .await;
        assert_eq!(store.by_session("t").await.unwrap().state_entered_at, t0);
        store
            .apply(&AgentEvent::PromptSubmitted {
                id: id("t"),
                prompt: "go".into(),
                at: t1,
            })
            .await;
        let a = store.by_session("t").await.unwrap();
        assert_eq!(a.state, AgentState::Working);
        assert_eq!(
            a.state_entered_at, t1,
            "PromptSubmitted (Idle → Working) must reset state_entered_at"
        );
        assert_eq!(
            a.last_prompt_at,
            Some(t1),
            "the user-input clock must remain independently sortable"
        );
    }

    #[tokio::test]
    async fn heartbeat_does_not_update_state_entered_at() {
        let store = Store::shared();
        let t0 = datetime!(2026-05-05 12:00:00 UTC);
        let t1 = datetime!(2026-05-05 12:10:00 UTC);
        store
            .apply(&AgentEvent::Started {
                id: id("h"),
                at: t0,
            })
            .await;
        store
            .apply(&AgentEvent::Heartbeat {
                id: id("h"),
                model: Some("claude-opus-4-7".into()),
                context_used_pct: Some(12.5),
                cost_usd: None,
                rate_limit_5h_pct: None,
                rate_limit_5h_resets_at: None,
                rate_limit_7d_pct: None,
                rate_limit_7d_resets_at: None,
                at: t1,
            })
            .await;
        let a = store.by_session("h").await.unwrap();
        // Heartbeat carries metadata only, doesn't move state — the
        // stuck-duration clock and ACT column must keep ticking from t0.
        assert_eq!(a.state, AgentState::Idle);
        assert_eq!(a.state_entered_at, t0);
        assert_eq!(a.last_activity_at, t0);
        assert_eq!(a.model.as_deref(), Some("claude-opus-4-7"));
        assert_eq!(a.context_used_pct, Some(12.5));
    }

    #[tokio::test]
    async fn same_state_event_preserves_state_entered_at() {
        // Notification(NeedsInput) → already WaitingInput → another
        // Notification(NeedsInput): the second one shouldn't reset the
        // clock, otherwise a chatty adapter would mask the real stuck
        // duration.
        let store = Store::shared();
        let t0 = datetime!(2026-05-05 12:00:00 UTC);
        let t1 = datetime!(2026-05-05 12:01:00 UTC);
        let t2 = datetime!(2026-05-05 12:07:00 UTC);
        store
            .apply(&AgentEvent::Started {
                id: id("s"),
                at: t0,
            })
            .await;
        store
            .apply(&AgentEvent::NotificationFired {
                id: id("s"),
                level: NotificationLevel::NeedsInput,
                message: "first".into(),
                at: t1,
            })
            .await;
        assert_eq!(store.by_session("s").await.unwrap().state_entered_at, t1);
        store
            .apply(&AgentEvent::NotificationFired {
                id: id("s"),
                level: NotificationLevel::NeedsInput,
                message: "second".into(),
                at: t2,
            })
            .await;
        let a = store.by_session("s").await.unwrap();
        assert_eq!(a.state, AgentState::WaitingInput);
        assert_eq!(
            a.state_entered_at, t1,
            "re-entering the same state must not reset state_entered_at"
        );
    }

    #[tokio::test]
    async fn reconcile_is_idempotent_on_clean_state() {
        let store = Store::shared();
        let t0 = datetime!(2026-04-24 12:00:00 UTC);
        store
            .apply(&AgentEvent::Started {
                id: AgentId {
                    tmux_socket: None,
                    kind: AgentKind::ClaudeCode,
                    session_id: "lone".into(),
                    surface: None,
                    pane: Some("%1".into()),
                    cwd: None,
                },
                at: t0,
            })
            .await;

        let r1 = store.reconcile(&[pane("%1")]).await;
        let r2 = store.reconcile(&[pane("%1")]).await;
        assert!(r1.is_noop() && r2.is_noop());
        assert_eq!(store.snapshot().await.len(), 1);
    }
    #[tokio::test]
    async fn ask_provenance_prevents_cwd_and_prompt_adoption_and_survives_snapshot() {
        let store = Store::shared();
        let mut identity = id("ask-source");
        identity.kind = AgentKind::Codex;
        identity.pane = None;
        identity.cwd = Some("/repo".into());
        let event = AgentEvent::PromptSubmitted {
            id: identity.clone(),
            prompt: "locate the very unique task".into(),
            at: OffsetDateTime::now_utc(),
        };
        let mut host = pane("%1");
        host.current_path = "/repo".into();
        store
            .begin_ask_execution("run", AgentKind::Codex, "/repo", None)
            .await;
        store.apply(&event).await;
        assert_eq!(
            store
                .correlate_paneless_codex_union(&[host.clone()], &[host.clone()])
                .await,
            0
        );
        assert!(store.directory_snapshot().await.is_empty());
        store
            .mark_ask_owned("ask-source", "run", AgentKind::Codex, "/repo")
            .await;
        store.apply(&event).await;
        store.end_ask_execution("run").await;
        assert_eq!(store.snapshot().await[0].state, AgentState::Stopped);
        store
            .apply(&AgentEvent::TurnStopped {
                id: identity,
                response: None,
                recap: None,
                ai_title: None,
                last_input: None,
                background: None,
                idle_confirmed: false,
                at: OffsetDateTime::now_utc(),
            })
            .await;
        assert_eq!(store.snapshot().await[0].state, AgentState::Stopped);
        let serialized = serde_json::to_vec(&store.snapshot().await).unwrap();
        let reloaded = Store::shared();
        reloaded
            .hydrate(serde_json::from_slice(&serialized).unwrap())
            .await;
        assert!(reloaded.directory_snapshot().await.is_empty());
        assert_eq!(
            reloaded
                .correlate_paneless_codex_union(&[host.clone()], &[host.clone()])
                .await,
            0
        );
        assert_eq!(
            reloaded
                .correlate_paneless_codex_by_prompt(&[(
                    host.clone(),
                    "locate the very unique task".into()
                )])
                .await,
            0
        );
        // Only explicit interactive process evidence promotes the saved source.
        assert_eq!(
            reloaded
                .rebind_resumes(&[crate::process_tree::ResumeBinding {
                    session_id: "ask-source".into(),
                    kind: AgentKind::Codex,
                    pane: host
                }])
                .await,
            1
        );
        let promoted = reloaded.directory_snapshot().await;
        assert_eq!(promoted[0].pane.as_deref(), Some("%1"));
        assert!(promoted[0].ask_origin.is_none());
        assert_ne!(promoted[0].state, AgentState::Stopped);
    }

    #[tokio::test]
    async fn ask_hooks_drop_inherited_panes_and_active_resumes_cannot_promote() {
        let store = Store::shared();
        let event = AgentEvent::Started {
            id: id("source"),
            at: OffsetDateTime::now_utc(),
        };
        store
            .begin_ask_execution("run", AgentKind::ClaudeCode, "/repo", Some("source"))
            .await;
        store.apply_with_ask(&event, Some("run")).await;
        let row = store.snapshot().await.remove(0);
        assert!(row.pane.is_none());
        assert!(row.ask_origin.is_some());
        assert_eq!(
            store
                .rebind_resumes(&[crate::process_tree::ResumeBinding {
                    session_id: "source".into(),
                    kind: AgentKind::ClaudeCode,
                    pane: pane("%1")
                }])
                .await,
            0
        );
        store.end_ask_execution("run").await;
        store.apply(&event).await;
        assert!(store.snapshot().await[0].ask_origin.is_none());
        assert!(store.snapshot().await[0].pane.is_some());
    }

    #[tokio::test]
    async fn pending_and_resumed_ask_preserve_existing_interactive_binding() {
        let store = Store::shared();
        let event = AgentEvent::Started {
            id: id("interactive"),
            at: OffsetDateTime::now_utc(),
        };
        store.apply(&event).await;
        let before = store.snapshot().await[0].clone();
        store
            .begin_ask_execution(
                "pending",
                before.kind,
                before.cwd.as_deref().unwrap_or(""),
                None,
            )
            .await;
        assert_eq!(store.directory_snapshot().await.len(), 1);
        store.end_ask_execution("pending").await;
        store
            .begin_ask_execution(
                "resume",
                before.kind,
                before.cwd.as_deref().unwrap_or(""),
                Some("interactive"),
            )
            .await;
        store.apply_with_ask(&event, Some("resume")).await;
        assert_eq!(store.directory_snapshot().await[0].pane, before.pane);
        store.end_ask_execution("resume").await;
        let after = store.directory_snapshot().await.remove(0);
        assert_eq!(after.pane, before.pane);
        assert_eq!(after.state, before.state);
        assert!(after.ask_origin.is_none());
    }

    async fn source_of(store: &Store, session: &str) -> Option<crate::provenance::StateSource> {
        store
            .by_session(session)
            .await
            .and_then(|row| row.state_source)
            .map(|provenance| provenance.source)
    }

    #[tokio::test]
    async fn every_state_change_records_its_source() {
        use crate::provenance::StateSource;
        let store = Store::shared();
        let at = OffsetDateTime::now_utc() - time::Duration::seconds(5);

        // An ingested real session is a hook.
        store
            .apply(&AgentEvent::PromptSubmitted {
                id: id("hooked"),
                prompt: "go".into(),
                at,
            })
            .await;
        assert_eq!(source_of(&store, "hooked").await, Some(StateSource::Hook));

        // An ingested synthetic row comes from process discovery.
        store
            .apply(&AgentEvent::Started {
                id: AgentId {
                    pane: Some("%9".into()),
                    ..id("synthetic-%9")
                },
                at,
            })
            .await;
        assert_eq!(
            source_of(&store, "synthetic-%9").await,
            Some(StateSource::ProcessName)
        );

        // A daemon observation carries the source it was applied with.
        store
            .apply_observed(
                &AgentEvent::TurnStopped {
                    id: id("hooked"),
                    response: None,
                    recap: None,
                    ai_title: None,
                    last_input: None,
                    background: None,
                    idle_confirmed: true,
                    at: at + time::Duration::seconds(1),
                },
                StateSource::ProviderRecord,
            )
            .await;
        let row = store.by_session("hooked").await.unwrap();
        assert_eq!(row.state, AgentState::Idle);
        let provenance = row.state_source.unwrap();
        assert_eq!(provenance.source, StateSource::ProviderRecord);
        assert_eq!(provenance.at, at + time::Duration::seconds(1));

        // A heartbeat that changes nothing leaves the source alone.
        store
            .apply(&AgentEvent::Heartbeat {
                id: id("hooked"),
                model: Some("m".into()),
                context_used_pct: None,
                cost_usd: None,
                rate_limit_5h_pct: None,
                rate_limit_5h_resets_at: None,
                rate_limit_7d_pct: None,
                rate_limit_7d_resets_at: None,
                at: at + time::Duration::seconds(2),
            })
            .await;
        assert_eq!(
            source_of(&store, "hooked").await,
            Some(StateSource::ProviderRecord)
        );

        // A timer sweep is timing.
        store
            .apply(&AgentEvent::Started {
                id: AgentId {
                    pane: None,
                    ..id("paneless")
                },
                at: at - time::Duration::days(3),
            })
            .await;
        assert_eq!(
            store
                .mark_stale_paneless_stopped(Duration::from_secs(60))
                .await,
            1
        );
        assert_eq!(
            source_of(&store, "paneless").await,
            Some(StateSource::Timing)
        );
    }

    #[test]
    fn a_snapshot_row_without_a_source_still_loads() {
        let mut row = serde_json::to_value(stored_agent(
            "old",
            AgentKind::ClaudeCode,
            AgentState::Idle,
            None,
        ))
        .unwrap();
        row.as_object_mut().unwrap().remove("state_source");
        let agent: Agent = serde_json::from_value(row).unwrap();
        assert!(agent.state_source.is_none());
    }

    #[tokio::test]
    async fn an_event_that_does_not_set_the_state_does_not_claim_it() {
        use crate::provenance::StateSource;
        let store = Store::shared();
        let at = OffsetDateTime::now_utc() - time::Duration::seconds(30);
        store
            .apply_observed(
                &AgentEvent::RateLimited {
                    id: AgentId {
                        kind: AgentKind::Codex,
                        ..id("capped")
                    },
                    scope: crate::event::RateLimitScope::FiveHour,
                    source: RateLimitSource::CodexRollout,
                    resets_at: None,
                    message: None,
                    at,
                },
                StateSource::ProviderRecord,
            )
            .await;
        let capped = || AgentId {
            kind: AgentKind::Codex,
            ..id("capped")
        };
        // An informational notification leaves Error, and its source, alone.
        store
            .apply(&AgentEvent::NotificationFired {
                id: capped(),
                level: NotificationLevel::Info,
                message: "fyi".into(),
                at: at + time::Duration::seconds(1),
            })
            .await;
        let row = store.by_session("capped").await.unwrap();
        assert_eq!(row.state, AgentState::Error);
        assert_eq!(
            row.state_source.unwrap().source,
            StateSource::ProviderRecord
        );
        assert_eq!(row.state_source.unwrap().at, at);

        // A stale prompt is ignored and must not backdate the provenance.
        store
            .apply(&AgentEvent::PromptSubmitted {
                id: id("prompted"),
                prompt: "new".into(),
                at,
            })
            .await;
        store
            .apply(&AgentEvent::PromptSubmitted {
                id: id("prompted"),
                prompt: "old".into(),
                at: at - time::Duration::seconds(10),
            })
            .await;
        let row = store.by_session("prompted").await.unwrap();
        assert_eq!(row.state_source.unwrap().at, at);
    }

    #[tokio::test]
    async fn rows_tend_creates_itself_carry_their_source() {
        use crate::provenance::StateSource;
        let store = Store::shared();
        let key = store
            .register_task("job".into(), Some(4242), None, None, None)
            .await
            .unwrap();
        assert_eq!(source_of(&store, &key).await, Some(StateSource::LaunchMark));
    }

    /// Was guarded in `poll_codex_rollouts` by `status.at >
    /// last_activity_at`; now the Store's precedence rule: a rollout record
    /// read after a newer hook cannot undo it, re-reading the record that was
    /// already applied is not news, and a newer record still lands.
    #[tokio::test]
    async fn an_older_rollout_record_cannot_undo_a_newer_hook() {
        use crate::provenance::StateSource;
        let store = Store::shared();
        let t = OffsetDateTime::now_utc() - time::Duration::minutes(1);
        let codex = || AgentId {
            kind: AgentKind::Codex,
            ..id("codex")
        };
        let stopped = |at| AgentEvent::TurnStopped {
            id: codex(),
            response: Some("old answer".into()),
            recap: None,
            ai_title: None,
            last_input: None,
            background: None,
            idle_confirmed: true,
            at,
        };
        store
            .apply(&AgentEvent::PromptSubmitted {
                id: codex(),
                prompt: "next".into(),
                at: t,
            })
            .await;
        store
            .apply_observed(
                &stopped(t - time::Duration::seconds(5)),
                StateSource::ProviderRecord,
            )
            .await;
        let row = store.by_session("codex").await.unwrap();
        assert_eq!(row.state, AgentState::Working, "older record ignored");
        assert_eq!(row.last_response, None);

        let later = t + time::Duration::seconds(5);
        store
            .apply_observed(&stopped(later), StateSource::ProviderRecord)
            .await;
        let row = store.by_session("codex").await.unwrap();
        assert_eq!(row.state, AgentState::Idle, "a newer record lands");
        // The next poll reads the same record again: refused, not re-applied.
        store
            .apply(&AgentEvent::ToolStarted {
                id: codex(),
                tool: "Bash".into(),
                subagent: None,
                command: Some("ls".into()),
                at: later,
            })
            .await;
        store
            .apply_observed(&stopped(later), StateSource::ProviderRecord)
            .await;
        let row = store.by_session("codex").await.unwrap();
        assert_eq!(row.state, AgentState::Working);
        assert_eq!(row.pending_command.as_deref(), Some("ls"));
    }

    /// Was guarded by `rl.at <= last_activity_at`: quota evidence older
    /// than a resumed turn cannot flip it back to Error.
    #[tokio::test]
    async fn old_quota_evidence_cannot_cap_a_resumed_turn() {
        use crate::provenance::StateSource;
        let store = Store::shared();
        let t = OffsetDateTime::now_utc() - time::Duration::minutes(1);
        let codex = || AgentId {
            kind: AgentKind::Codex,
            ..id("resumed")
        };
        store
            .apply(&AgentEvent::PromptSubmitted {
                id: codex(),
                prompt: "continue".into(),
                at: t,
            })
            .await;
        store
            .apply_observed(
                &AgentEvent::RateLimited {
                    id: codex(),
                    scope: crate::event::RateLimitScope::FiveHour,
                    source: RateLimitSource::CodexRollout,
                    resets_at: None,
                    message: None,
                    at: t - time::Duration::seconds(30),
                },
                StateSource::ProviderRecord,
            )
            .await;
        let row = store.by_session("resumed").await.unwrap();
        assert_eq!(row.state, AgentState::Working);
        assert_eq!(row.rate_limit_source, None);
    }

    /// A heuristic alone never stops a row a hook described, however recent
    /// the heuristic is; a row only heuristics described is theirs to stop.
    #[tokio::test]
    async fn a_heuristic_alone_never_stops_a_hooked_row() {
        use crate::provenance::StateSource;
        let store = Store::shared();
        let t = OffsetDateTime::now_utc() - time::Duration::minutes(1);
        store
            .apply(&AgentEvent::Started {
                id: id("hooked"),
                at: t,
            })
            .await;
        let synthetic = AgentId {
            pane: Some("%5".into()),
            ..id("synthetic-%5")
        };
        store
            .apply_observed(
                &AgentEvent::Started {
                    id: synthetic.clone(),
                    at: t,
                },
                StateSource::Screen,
            )
            .await;
        let now = OffsetDateTime::now_utc();
        for (session, row_id) in [("hooked", id("hooked")), ("synthetic-%5", synthetic)] {
            store
                .apply_observed(
                    &AgentEvent::SessionEnded {
                        id: row_id,
                        at: now,
                    },
                    StateSource::Screen,
                )
                .await;
            let state = store.by_session(session).await.unwrap().state;
            if session == "hooked" {
                assert_eq!(state, AgentState::Idle, "screen cannot stop a hooked row");
            } else {
                assert_eq!(state, AgentState::Stopped, "screen may stop its own row");
            }
        }
        // A newer heuristic may still refine a hooked row without stopping it.
        store
            .apply_observed(
                &AgentEvent::NotificationFired {
                    id: id("hooked"),
                    level: NotificationLevel::NeedsInput,
                    message: "approve?".into(),
                    at: now,
                },
                StateSource::Screen,
            )
            .await;
        let row = store.by_session("hooked").await.unwrap();
        assert_eq!(row.state, AgentState::WaitingInput);
        assert_eq!(row.state_source.unwrap().source, StateSource::Screen);
    }

    /// The deterministic watermark survives heuristic refinements: a
    /// re-read rollout record cannot undo a later timing demotion, and a
    /// screen refinement does not make a hooked row the screen's to stop.
    #[tokio::test]
    async fn heuristic_refinements_keep_the_deterministic_protection() {
        use crate::provenance::StateSource;
        let store = Store::shared();
        let t = OffsetDateTime::now_utc() - time::Duration::hours(2);
        let codex = || AgentId {
            kind: AgentKind::Codex,
            ..id("demoted")
        };
        let working = AgentEvent::ToolStarted {
            id: codex(),
            tool: "codex rollout activity".into(),
            subagent: None,
            command: None,
            at: t,
        };
        store
            .apply_observed(&working, StateSource::ProviderRecord)
            .await;
        assert_eq!(
            store
                .mark_stuck_idle_from(AgentState::Working, Duration::from_secs(60))
                .await,
            1
        );
        store
            .apply_observed(&working, StateSource::ProviderRecord)
            .await;
        let row = store.by_session("demoted").await.unwrap();
        assert_eq!(
            row.state,
            AgentState::Idle,
            "the re-read record is not news"
        );
        assert_eq!(row.state_source.unwrap().source, StateSource::Timing);

        // Hook, then a newer screen refinement, then a screen stop.
        let now = OffsetDateTime::now_utc();
        store
            .apply(&AgentEvent::Started {
                id: id("refined"),
                at: now - time::Duration::seconds(10),
            })
            .await;
        store
            .apply_observed(
                &AgentEvent::NotificationFired {
                    id: id("refined"),
                    level: NotificationLevel::NeedsInput,
                    message: "approve?".into(),
                    at: now - time::Duration::seconds(5),
                },
                StateSource::Screen,
            )
            .await;
        store
            .apply_observed(
                &AgentEvent::SessionEnded {
                    id: id("refined"),
                    at: now,
                },
                StateSource::Screen,
            )
            .await;
        assert_eq!(
            store.by_session("refined").await.unwrap().state,
            AgentState::WaitingInput,
            "still the hook's row to stop"
        );
    }

    /// A rollout heartbeat carries telemetry, not state: a hook that landed
    /// during the blocking rollout read must not drop the quota reading.
    #[tokio::test]
    async fn a_heartbeat_is_never_held_back_by_state_precedence() {
        use crate::provenance::StateSource;
        let store = Store::shared();
        let t = OffsetDateTime::now_utc() - time::Duration::minutes(1);
        let codex = || AgentId {
            kind: AgentKind::Codex,
            ..id("busy")
        };
        store
            .apply(&AgentEvent::PromptSubmitted {
                id: codex(),
                prompt: "go".into(),
                at: t + time::Duration::seconds(2),
            })
            .await;
        store
            .apply_observed(
                &AgentEvent::Heartbeat {
                    id: codex(),
                    model: None,
                    context_used_pct: None,
                    cost_usd: None,
                    rate_limit_5h_pct: Some(77.0),
                    rate_limit_5h_resets_at: None,
                    rate_limit_7d_pct: None,
                    rate_limit_7d_resets_at: None,
                    at: t + time::Duration::seconds(1),
                },
                StateSource::ProviderRecord,
            )
            .await;
        let row = store.by_session("busy").await.unwrap();
        assert_eq!(row.state, AgentState::Working);
        assert_eq!(row.rate_limit_5h_pct, Some(77.0));
    }

    /// The cached-reading repair re-checks the row under the registry lock:
    /// a prompt that lands after the poller read the capped row wins.
    #[tokio::test]
    async fn a_repair_never_overwrites_a_row_that_changed_since_it_was_read() {
        use crate::provenance::StateSource;
        let store = Store::shared();
        let t = OffsetDateTime::now_utc() - time::Duration::minutes(1);
        let codex = || AgentId {
            kind: AgentKind::Codex,
            ..id("repair")
        };
        store
            .apply_observed(
                &AgentEvent::RateLimited {
                    id: codex(),
                    scope: crate::event::RateLimitScope::FiveHour,
                    source: RateLimitSource::CodexRollout,
                    resets_at: None,
                    message: None,
                    at: t,
                },
                StateSource::ProviderRecord,
            )
            .await;
        let read = store.by_session("repair").await.unwrap();
        assert_eq!(read.state, AgentState::Error);
        store
            .apply(&AgentEvent::PromptSubmitted {
                id: codex(),
                prompt: "new".into(),
                at: t + time::Duration::seconds(2),
            })
            .await;
        let repair = AgentEvent::TurnStopped {
            id: codex(),
            response: Some("Done".into()),
            recap: None,
            ai_title: None,
            last_input: None,
            background: None,
            idle_confirmed: false,
            at: read.last_activity_at,
        };
        store
            .apply_observed_repair_if_unchanged(
                &repair,
                StateSource::ProviderRecord,
                read.last_activity_at,
            )
            .await;
        assert_eq!(
            store.by_session("repair").await.unwrap().state,
            AgentState::Working
        );
    }

    /// Rows restored from older snapshots keep their deterministic
    /// protection: a #480 row (`state_source` without `deterministic_at`)
    /// and a pre-#480 row (no `state_source`) both resist a screen stop
    /// after a screen refinement.
    #[tokio::test]
    async fn rows_from_older_snapshots_keep_their_deterministic_protection() {
        use crate::provenance::StateSource;
        let at = OffsetDateTime::now_utc() - time::Duration::minutes(5);
        let cases = [
            (false, StateSource::Hook),
            (false, StateSource::Timing),
            (false, StateSource::Screen),
            (true, StateSource::Hook),
        ];
        for (drop_whole_source, legacy_source) in cases {
            let mut row = stored_agent("legacy", AgentKind::ClaudeCode, AgentState::Idle, None);
            row.last_activity_at = at;
            row.state_source = Some(crate::provenance::StateProvenance::new(legacy_source, at));
            let mut json = serde_json::to_value(&row).unwrap();
            let fields = json.as_object_mut().unwrap();
            if drop_whole_source {
                fields.remove("state_source");
            } else if let Some(source) = fields["state_source"].as_object_mut() {
                source.remove("deterministic_at");
            }
            let restored: Agent = serde_json::from_value(json).unwrap();
            let store = Store::shared();
            store.hydrate(vec![restored]).await;
            // Re-reading a record from before the snapshot is not news.
            store
                .apply_observed(
                    &AgentEvent::ToolStarted {
                        id: id("legacy"),
                        tool: "codex rollout activity".into(),
                        subagent: None,
                        command: None,
                        at,
                    },
                    StateSource::ProviderRecord,
                )
                .await;
            assert_eq!(
                store.by_session("legacy").await.unwrap().state,
                AgentState::Idle,
                "legacy {legacy_source} row re-read"
            );
            let now = OffsetDateTime::now_utc();
            store
                .apply_observed(
                    &AgentEvent::NotificationFired {
                        id: id("legacy"),
                        level: NotificationLevel::NeedsInput,
                        message: "approve?".into(),
                        at: now - time::Duration::seconds(1),
                    },
                    StateSource::Screen,
                )
                .await;
            store
                .apply_observed(
                    &AgentEvent::SessionEnded {
                        id: id("legacy"),
                        at: now,
                    },
                    StateSource::Screen,
                )
                .await;
            assert_eq!(
                store.by_session("legacy").await.unwrap().state,
                AgentState::WaitingInput,
                "legacy {legacy_source} row (whole source dropped: {drop_whole_source})"
            );
        }
    }

    /// A repair whose row was forgotten after it was read is not applied:
    /// it would recreate the row.
    #[tokio::test]
    async fn a_repair_never_recreates_a_forgotten_row() {
        use crate::provenance::StateSource;
        let store = Store::shared();
        let at = OffsetDateTime::now_utc() - time::Duration::minutes(1);
        let repair = AgentEvent::TurnStopped {
            id: AgentId {
                kind: AgentKind::Codex,
                ..id("gone")
            },
            response: Some("old".into()),
            recap: None,
            ai_title: None,
            last_input: None,
            background: None,
            idle_confirmed: false,
            at,
        };
        store
            .apply_observed_repair_if_unchanged(&repair, StateSource::ProviderRecord, at)
            .await;
        assert!(store.by_session("gone").await.is_none());
    }

    #[tokio::test]
    async fn the_last_input_holds_only_until_the_next_prompt_or_session_start() {
        let store = Store::shared();
        let base = datetime!(2026-12-25 01:00:00 UTC);
        let at = |seconds| base + time::Duration::seconds(seconds);
        let input = |seconds| LastInput {
            tokens: 150_000,
            at: at(seconds),
            cache_ttl_secs: Some(3_600),
        };
        let stop = |last_input, seconds| AgentEvent::TurnStopped {
            id: id("s"),
            response: Some("done".into()),
            recap: None,
            ai_title: None,
            last_input,
            background: None,
            idle_confirmed: false,
            at: at(seconds),
        };
        let prompt = |text: &str, seconds| AgentEvent::PromptSubmitted {
            id: id("s"),
            prompt: text.into(),
            at: at(seconds),
        };
        let start = |seconds| AgentEvent::Started {
            id: id("s"),
            at: at(seconds),
        };
        let last = || async { store.by_session("s").await.unwrap().last_input };

        store.apply(&start(0)).await;
        store.apply(&prompt("one", 10)).await;
        store.apply(&stop(Some(input(20)), 21)).await;
        // An observer's stop knows nothing of the transcript.
        store.apply(&stop(None, 22)).await;
        assert_eq!(last().await, Some(input(20)));

        // Neither a repeat of that turn's prompt, nor a start or a stop that
        // arrives late, ends the newer measurement.
        store.apply(&prompt("one", 10)).await;
        store.apply(&start(5)).await;
        store.apply(&stop(Some(input(15)), 16)).await;
        assert_eq!(last().await, Some(input(20)));

        // The next prompt ends it, and the old turn's late stop, or a new
        // stop that still read the old turn, does not bring it back.
        store.apply(&prompt("two", 30)).await;
        assert_eq!(last().await, None);
        store.apply(&stop(Some(input(20)), 21)).await;
        assert_eq!(last().await, None);
        store.apply(&stop(Some(input(20)), 40)).await;
        assert_eq!(last().await, None);
        store.apply(&stop(Some(input(39)), 41)).await;
        assert_eq!(last().await, Some(input(39)));

        // The same session resumed or compacted: the same, in both orders.
        store.apply(&start(50)).await;
        assert_eq!(last().await, None);
        store.apply(&stop(Some(input(39)), 41)).await;
        assert_eq!(last().await, None);
        store.apply(&prompt("three", 60)).await;
        store.apply(&stop(Some(input(70)), 71)).await;
        assert_eq!(last().await, Some(input(70)));
    }

    #[tokio::test]
    async fn a_late_stop_after_a_daemon_restart_does_not_bring_an_old_input_back() {
        let at = datetime!(2026-12-25 01:00:00 UTC);
        let stop = |sent, stopped| AgentEvent::TurnStopped {
            id: id("s"),
            response: Some("done".into()),
            recap: None,
            ai_title: None,
            last_input: Some(LastInput {
                tokens: 150_000,
                at: at + time::Duration::seconds(sent),
                cache_ttl_secs: Some(3_600),
            }),
            background: None,
            idle_confirmed: false,
            at: at + time::Duration::seconds(stopped),
        };
        let store = Store::shared();
        store
            .apply(&AgentEvent::PromptSubmitted {
                id: id("s"),
                prompt: "next".into(),
                at,
            })
            .await;
        let saved = serde_json::to_value(store.snapshot().await).unwrap();
        assert!(saved[0].get("last_input").is_none());
        assert_eq!(saved[0]["last_input_after"], "2026-12-25T01:00:00Z");

        let restored = Store::shared();
        restored
            .hydrate(serde_json::from_value(saved).unwrap())
            .await;
        let last = || async { restored.by_session("s").await.unwrap().last_input };
        restored.apply(&stop(-20, -19)).await;
        assert_eq!(last().await, None);
        restored.apply(&stop(20, 21)).await;
        assert!(last().await.is_some());
    }

    #[tokio::test]
    async fn background_work_shows_only_on_an_idle_agent_whose_last_turn_left_it() {
        let store = Store::shared();
        let base = datetime!(2026-12-25 01:00:00 UTC);
        let at = |seconds| base + time::Duration::seconds(seconds);
        let shell = BackgroundWork {
            shells: 1,
            ..BackgroundWork::default()
        };
        let stop = |background, seconds| AgentEvent::TurnStopped {
            id: id("s"),
            response: Some("started".into()),
            recap: None,
            ai_title: None,
            last_input: None,
            background,
            idle_confirmed: false,
            at: at(seconds),
        };
        let prompt = |seconds| AgentEvent::PromptSubmitted {
            id: id("s"),
            prompt: format!("prompt {seconds}"),
            at: at(seconds),
        };
        let row = || async { store.by_session("s").await.unwrap() };

        store.apply(&prompt(0)).await;
        store.apply(&stop(Some(shell), 10)).await;
        // An observer's stop does not know.
        store.apply(&stop(None, 11)).await;
        assert_eq!(row().await.background().unwrap().label(), "1 shell");

        // The shell finished and woke the agent: working, then nothing left.
        store.apply(&prompt(20)).await;
        assert_eq!(row().await.background, None);
        store.apply(&stop(Some(shell), 10)).await;
        assert_eq!(row().await.background, None, "the old turn's late stop");
        store
            .apply(&stop(Some(BackgroundWork::default()), 30))
            .await;
        assert_eq!(row().await.background(), None);
        assert!(
            row().await.background.is_some_and(|work| work.is_empty()),
            "nothing left is not the same as unknown"
        );

        store.apply(&stop(Some(shell), 40)).await;
        store
            .apply(&AgentEvent::ToolStarted {
                id: id("s"),
                tool: "Bash".into(),
                subagent: None,
                command: None,
                at: at(41),
            })
            .await;
        assert_eq!(row().await.background(), None, "working, not waiting");
    }

    /// Hooks run on their own, so a turn's stop can land after the next prompt.
    #[tokio::test]
    async fn a_late_stop_of_the_previous_turn_leaves_the_new_turn_working() {
        let base = datetime!(2026-12-25 01:00:00 UTC);
        let at = |seconds| base + time::Duration::seconds(seconds);
        let stop = |response: Option<&str>, seconds| AgentEvent::TurnStopped {
            id: id("s"),
            response: response.map(Into::into),
            recap: None,
            ai_title: None,
            last_input: None,
            background: Some(BackgroundWork {
                shells: 1,
                ..BackgroundWork::default()
            }),
            idle_confirmed: false,
            at: at(seconds),
        };
        let prompt = |text: &str, seconds| AgentEvent::PromptSubmitted {
            id: id("s"),
            prompt: text.into(),
            at: at(seconds),
        };
        for late in [Some("Shall I go on?"), None] {
            let store = Store::shared();
            let row = || async { store.by_session("s").await.unwrap() };
            store.apply(&prompt("one", 0)).await;
            store.apply(&prompt("two", 20)).await;
            store
                .apply(&AgentEvent::ToolStarted {
                    id: id("s"),
                    tool: "Bash".into(),
                    subagent: None,
                    command: Some("make".into()),
                    at: at(21),
                })
                .await;

            let changes = store.subscribe_changes();
            store.apply(&stop(late, 10)).await;
            assert!(changes.has_changed().unwrap(), "a kept answer is shown");
            let held = row().await;
            assert_eq!(held.state, AgentState::Working, "{late:?}");
            assert_eq!(held.state_entered_at, at(0));
            assert_eq!(held.last_activity_at, at(21));
            // It could be the old turn's: no approval may match it.
            assert!(held.pending_command.is_none());
            assert!(held.awaiting_reply().is_none());
            assert_eq!(held.last_response.as_deref(), late, "the text is kept");

            // Its own stop ends it, with what it left running.
            store.apply(&stop(Some("Started."), 30)).await;
            let ended = row().await;
            assert_eq!(ended.state, AgentState::Idle);
            assert_eq!(ended.background().unwrap().label(), "1 shell");

            // An older stop after that changes neither the answer nor its time.
            store.apply(&stop(Some("old"), 11)).await;
            let after = row().await;
            assert_eq!(after.last_response.as_deref(), Some("Started."));
            assert_eq!(after.last_response_at, Some(at(30)));
            assert_eq!(after.state_entered_at, at(30));
        }

        // A late stop lifts neither the new turn's permission wait nor its error.
        for (level, state) in [
            (NotificationLevel::NeedsInput, AgentState::WaitingInput),
            (NotificationLevel::Error, AgentState::Error),
        ] {
            let store = Store::shared();
            store.apply(&prompt("two", 20)).await;
            store
                .apply(&AgentEvent::NotificationFired {
                    id: id("s"),
                    level,
                    message: "now".into(),
                    at: at(22),
                })
                .await;
            store.apply(&stop(Some("old"), 10)).await;
            assert_eq!(store.by_session("s").await.unwrap().state, state);
        }

        // A stop in the same instant as its prompt is that turn's own.
        let store = Store::shared();
        store.apply(&prompt("one", 0)).await;
        store.apply(&stop(Some("done"), 0)).await;
        let row = store.by_session("s").await.unwrap();
        assert_eq!(row.state, AgentState::Idle);
    }

    /// The new turn's own prompt can be the late one: after its first tool,
    /// and before or after the old turn's late stop.
    #[tokio::test]
    async fn a_late_prompt_still_begins_its_turn() {
        let base = datetime!(2026-12-25 01:00:00 UTC);
        let at = |seconds| base + time::Duration::seconds(seconds);
        let prompt = |text: &str, seconds| AgentEvent::PromptSubmitted {
            id: id("s"),
            prompt: text.into(),
            at: at(seconds),
        };
        let stop = |text: &str, seconds| AgentEvent::TurnStopped {
            id: id("s"),
            response: Some(text.into()),
            recap: None,
            ai_title: None,
            last_input: None,
            background: None,
            idle_confirmed: false,
            at: at(seconds),
        };
        let tool = AgentEvent::ToolStarted {
            id: id("s"),
            tool: "Bash".into(),
            subagent: None,
            command: Some("make".into()),
            at: at(21),
        };
        let (old, new) = (stop("old", 10), prompt("two", 20));
        for order in [[&tool, &new, &old], [&tool, &old, &new]] {
            let store = Store::shared();
            let row = || async { store.by_session("s").await.unwrap() };
            store.apply(&prompt("one", 0)).await;
            for event in order {
                store.apply(event).await;
            }
            let held = row().await;
            assert_eq!(held.state, AgentState::Working);
            assert_eq!(held.last_prompt.as_deref(), Some("two"));
            assert!(held.awaiting_reply().is_none());

            store.apply(&stop("new", 30)).await;
            assert_eq!(row().await.state, AgentState::Idle);
            // Neither a replay of the prompt nor the old stop changes that.
            store.apply(&new).await;
            store.apply(&old).await;
            let ended = row().await;
            assert_eq!(ended.state, AgentState::Idle);
            assert_eq!(ended.last_response.as_deref(), Some("new"));
        }

        // A prompt later than its own turn's stop, or the session's end, does
        // not put the agent back to work.
        let ended = AgentEvent::SessionEnded {
            id: id("s"),
            at: at(30),
        };
        for (end, state) in [
            (stop("new", 30), AgentState::Idle),
            (ended, AgentState::Stopped),
        ] {
            let store = Store::shared();
            store.apply(&prompt("one", 0)).await;
            store.apply(&end).await;
            let changes = store.subscribe_changes();
            store.apply(&new).await;
            let row = store.by_session("s").await.unwrap();
            assert_eq!(row.state, state);
            assert_eq!(row.last_activity_at, at(30));
            assert_eq!(row.last_prompt_at, Some(at(0)));
            assert!(!changes.has_changed().unwrap());
        }
    }

    #[tokio::test]
    async fn a_late_stop_does_not_bring_an_older_recap_or_title_back() {
        let base = datetime!(2026-12-25 01:00:00 UTC);
        let at = |seconds| base + time::Duration::seconds(seconds);
        let stop = |text: &str, seconds| AgentEvent::TurnStopped {
            id: id("s"),
            response: Some(text.into()),
            recap: Some(format!("{text} recap")),
            ai_title: Some(format!("{text} title")),
            last_input: None,
            background: None,
            idle_confirmed: false,
            at: at(seconds),
        };
        let prompt = |text: &str, seconds| AgentEvent::PromptSubmitted {
            id: id("s"),
            prompt: text.into(),
            at: at(seconds),
        };
        let store = Store::shared();
        let held = || async {
            let row = store.by_session("s").await.unwrap();
            (row.recap.unwrap(), row.ai_title.unwrap())
        };
        let of = |text: &str| (format!("{text} recap"), format!("{text} title"));
        store.apply(&prompt("two", 20)).await;
        // Nothing newer is known yet, so the late one is better than nothing.
        store.apply(&stop("first", 10)).await;
        assert_eq!(held().await, of("first"));
        store.apply(&stop("new", 30)).await;
        assert_eq!(held().await, of("new"));
        // From the turn before, and from earlier in the same turn.
        for late in [10, 25] {
            store.apply(&stop("old", late)).await;
            assert_eq!(held().await, of("new"), "stop at {late}s");
        }
        store.apply(&prompt("three", 40)).await;
        store.apply(&stop("old", 29)).await;
        assert_eq!(held().await, of("new"));
        store.apply(&stop("newest", 50)).await;
        assert_eq!(held().await, of("newest"));
    }

    /// What the new turn already did stands when both the old turn's stop
    /// and its own prompt arrive after it.
    #[tokio::test]
    #[allow(clippy::too_many_lines)] // one sequence of short scenarios sharing its event builders
    async fn a_late_prompt_and_stop_keep_what_the_new_turn_reached() {
        let base = datetime!(2026-12-25 01:00:00 UTC);
        let at = |seconds| base + time::Duration::seconds(seconds);
        let prompt = |text: &str, seconds| AgentEvent::PromptSubmitted {
            id: id("s"),
            prompt: text.into(),
            at: at(seconds),
        };
        let stop = |response: Option<&str>, seconds| AgentEvent::TurnStopped {
            id: id("s"),
            response: response.map(Into::into),
            recap: Some(format!("recap {seconds}")),
            ai_title: Some(format!("title {seconds}")),
            last_input: None,
            background: None,
            idle_confirmed: false,
            at: at(seconds),
        };
        let note = |level| AgentEvent::NotificationFired {
            id: id("s"),
            message: "blocked".into(),
            level,
            at: at(22),
        };
        for (reached, state) in [
            (stop(Some("new"), 30), AgentState::Idle),
            (stop(None, 30), AgentState::Idle),
            (
                note(NotificationLevel::NeedsInput),
                AgentState::WaitingInput,
            ),
            (note(NotificationLevel::Error), AgentState::Error),
        ] {
            let store = Store::shared();
            store.apply(&prompt("one", 0)).await;
            store.apply(&reached).await;
            // Also across a daemon restart.
            let saved = serde_json::to_value(store.snapshot().await).unwrap();
            let store = Store::shared();
            store.hydrate(serde_json::from_value(saved).unwrap()).await;
            store.apply(&stop(Some("old"), 10)).await;
            store.apply(&prompt("two", 20)).await;
            let row = store.by_session("s").await.unwrap();
            assert_eq!(row.state, state, "{reached:?}");
            let ended = state == AgentState::Idle;
            assert_eq!(row.last_prompt_at, Some(at(if ended { 0 } else { 20 })));
            if ended {
                assert_eq!(row.recap.as_deref(), Some("recap 30"));
                assert_eq!(row.ai_title.as_deref(), Some("title 30"));
            }
        }

        // A question asked before it is answered, whatever else that turn
        // still reports.
        let store = Store::shared();
        store.apply(&prompt("one", 0)).await;
        store.apply(&stop(Some("Shall I continue?"), 10)).await;
        store.apply(&stop(None, 30)).await;
        let row = store.by_session("s").await.unwrap();
        assert!(row.awaiting_reply().is_some());
        for event in [&prompt("two", 20), &stop(Some("Done."), 15)] {
            store.apply(event).await;
            let row = store.by_session("s").await.unwrap();
            assert!(row.awaiting_reply().is_none(), "{event:?}");
        }
        let row = store.by_session("s").await.unwrap();
        assert_eq!(row.last_response.as_deref(), Some("Done."));

        // A row saved before the times were kept.
        let store = Store::shared();
        store.apply(&prompt("one", 0)).await;
        store.apply(&stop(None, 30)).await;
        let mut saved = serde_json::to_value(store.snapshot().await).unwrap();
        saved[0].as_object_mut().unwrap().remove("stop_times");
        let store = Store::shared();
        store.hydrate(serde_json::from_value(saved).unwrap()).await;
        store.apply(&stop(Some("old"), 10)).await;
        store.apply(&prompt("two", 20)).await;
        let row = store.by_session("s").await.unwrap();
        assert_eq!(row.state, AgentState::Idle);
        assert_eq!(row.recap.as_deref(), Some("recap 30"));
        assert_eq!(row.ai_title.as_deref(), Some("title 30"));

        // The session ended: its last turn's stop does not reopen it.
        let store = Store::shared();
        store.apply(&prompt("one", 0)).await;
        store
            .apply(&AgentEvent::SessionEnded {
                id: id("s"),
                at: at(30),
            })
            .await;
        store.apply(&stop(Some("old"), 10)).await;
        store.apply(&prompt("two", 20)).await;
        let row = store.by_session("s").await.unwrap();
        assert_eq!(row.state, AgentState::Stopped);

        // A provider record told the end before the prompt's hook arrived,
        // whichever of the two late hooks comes first, and on a row saved
        // before the times were kept.
        let (old, new) = (stop(Some("old"), 10), prompt("two", 20));
        for (prompt_first, legacy) in [(true, false), (false, false), (true, true)] {
            let order = if prompt_first {
                [&new, &old]
            } else {
                [&old, &new]
            };
            let store = Store::shared();
            store.apply(&prompt("one", 0)).await;
            store
                .apply_observed(
                    &stop(Some("Shall I continue?"), 30),
                    StateSource::ProviderRecord,
                )
                .await;
            let mut saved = serde_json::to_value(store.snapshot().await).unwrap();
            if legacy {
                saved[0].as_object_mut().unwrap().remove("stop_times");
            }
            let store = Store::shared();
            store.hydrate(serde_json::from_value(saved).unwrap()).await;
            for event in order {
                store.apply(event).await;
            }
            let row = store.by_session("s").await.unwrap();
            assert_eq!(row.state, AgentState::Idle);
            assert_eq!(row.last_prompt.as_deref(), Some("two"));
            if prompt_first {
                assert!(row.awaiting_reply().is_some());
            }
        }

        // Nor does a tool call of that turn bring it back, also after a wait
        // it answers, or on a row saved before the times were kept.
        let tool = |seconds| AgentEvent::ToolStarted {
            id: id("s"),
            tool: "Bash".into(),
            subagent: None,
            command: None,
            at: at(seconds),
        };
        let session_end = AgentEvent::SessionEnded {
            id: id("s"),
            at: at(30),
        };
        for (end, wait, legacy, state) in [
            (stop(Some("new"), 30), false, false, AgentState::Idle),
            (stop(Some("new"), 30), true, false, AgentState::Idle),
            (session_end, false, true, AgentState::Stopped),
        ] {
            let store = Store::shared();
            store.apply(&prompt("one", 0)).await;
            store.apply(&end).await;
            let mut saved = serde_json::to_value(store.snapshot().await).unwrap();
            if legacy {
                saved[0].as_object_mut().unwrap().remove("stop_times");
            }
            let store = Store::shared();
            store.hydrate(serde_json::from_value(saved).unwrap()).await;
            if wait {
                store.apply(&note(NotificationLevel::NeedsInput)).await;
            }
            store.apply(&tool(23)).await;
            store.apply(&new).await;
            store.apply(&old).await;
            let row = store.by_session("s").await.unwrap();
            assert_eq!(row.state, state, "{end:?} {wait}");
        }

        // A wait from before an end already told gives way to the next prompt,
        // whose own turn that end is.
        let store = Store::shared();
        store.apply(&prompt("one", 0)).await;
        store
            .apply_observed(&stop(Some("new"), 30), StateSource::ProviderRecord)
            .await;
        store
            .apply(&AgentEvent::NotificationFired {
                id: id("s"),
                message: "blocked".into(),
                level: NotificationLevel::NeedsInput,
                at: at(15),
            })
            .await;
        for event in [&new, &old] {
            store.apply(event).await;
            let row = store.by_session("s").await.unwrap();
            assert_eq!(row.state, AgentState::Idle, "{event:?}");
            assert_eq!(row.last_response.as_deref(), Some("new"));
        }

        // One of a turn whose prompt came after its end stands all the same,
        // whatever an earlier turn still reports, and so does its error. Its
        // own answer ends it.
        let (wait, error) = (NotificationLevel::NeedsInput, NotificationLevel::Error);
        for (end, level, state) in [
            (None, wait, AgentState::WaitingInput),
            (Some("new"), wait, AgentState::WaitingInput),
            (Some("new"), error, AgentState::Error),
        ] {
            for event in [&old, &tool(12)] {
                let store = Store::shared();
                store.apply(&prompt("one", 0)).await;
                store.apply(&stop(end, 30)).await;
                store.apply(&new).await;
                store.apply(&note(level)).await;
                store.apply(event).await;
                let row = store.by_session("s").await.unwrap();
                assert_eq!(row.state, state, "{event:?} {end:?}");
                store.apply(&stop(Some("new"), 31)).await;
                let row = store.by_session("s").await.unwrap();
                assert_eq!(row.state, AgentState::Idle, "{event:?} {end:?}");
            }
        }

        // Also when a provider's record told the end before that prompt, but
        // not a wait from before the prompt.
        for (wait, late, state) in [
            (22, tool(12), AgentState::WaitingInput),
            (15, tool(12), AgentState::Idle),
            (15, stop(Some("old"), 10), AgentState::Idle),
        ] {
            let end = stop(None, 30);
            let wait = AgentEvent::NotificationFired {
                id: id("s"),
                message: "blocked".into(),
                level: NotificationLevel::NeedsInput,
                at: at(wait),
            };
            let store = Store::shared();
            store.apply(&prompt("one", 0)).await;
            if matches!(late, AgentEvent::TurnStopped { .. }) {
                store.apply(&end).await;
            } else {
                store
                    .apply_observed(&end, StateSource::ProviderRecord)
                    .await;
            }
            store.apply(&new).await;
            store.apply(&wait).await;
            store.apply(&late).await;
            let row = store.by_session("s").await.unwrap();
            assert_eq!(row.state, state, "{late:?}");
        }

        // A turn that ended without an answer under an older error ended all
        // the same: its late prompt does not put it back to work. Its own
        // error stands.
        for (failed, observed) in [(8, false), (25, false), (25, true)] {
            let store = Store::shared();
            store.apply(&prompt("one", 0)).await;
            let error = AgentEvent::NotificationFired {
                id: id("s"),
                message: "failed".into(),
                level: NotificationLevel::Error,
                at: at(failed),
            };
            let end = stop(None, 30);
            if observed {
                let source = StateSource::ProviderRecord;
                store.apply_observed(&error, source).await;
                store.apply_observed(&end, source).await;
            } else {
                store.apply(&error).await;
                store.apply(&tool(26)).await;
                store.apply(&end).await;
            }
            for event in [&new, &old] {
                store.apply(event).await;
                let row = store.by_session("s").await.unwrap();
                assert_ne!(row.state, AgentState::Working, "{failed} {observed}");
            }
        }

        // A tool call of an earlier turn answers nothing the new one asks,
        // whether or not that turn's stop has arrived.
        let done = AgentEvent::ToolCompleted {
            id: id("s"),
            tool: "Bash".into(),
            success: true,
            at: at(9),
        };
        for late in [&tool(9), &done] {
            for stopped in [true, false] {
                let store = Store::shared();
                store.apply(&prompt("one", 0)).await;
                if stopped {
                    store.apply(&old).await;
                }
                store.apply(&new).await;
                store.apply(late).await;
                let row = store.by_session("s").await.unwrap();
                assert_eq!(row.state, AgentState::Working, "{late:?} {stopped}");
                assert_eq!(row.last_activity_at, at(20));
                store.apply(&note(NotificationLevel::NeedsInput)).await;
                store.apply(late).await;
                let row = store.by_session("s").await.unwrap();
                assert_eq!(row.state, AgentState::WaitingInput, "{late:?} {stopped}");
                assert_eq!(row.last_activity_at, at(22));
                // This turn's own call does.
                store.apply(&tool(23)).await;
                let row = store.by_session("s").await.unwrap();
                assert_eq!(row.state, AgentState::Working);
            }
        }

        // A turn under way when the row was saved can still bring its summary.
        let store = Store::shared();
        store.apply(&stop(None, 10)).await;
        store.apply(&prompt("two", 20)).await;
        store.apply(&tool(41)).await;
        let mut saved = serde_json::to_value(store.snapshot().await).unwrap();
        saved[0].as_object_mut().unwrap().remove("stop_times");
        let store = Store::shared();
        store.hydrate(serde_json::from_value(saved).unwrap()).await;
        store.apply(&stop(None, 30)).await;
        let row = store.by_session("s").await.unwrap();
        assert_eq!(row.recap.as_deref(), Some("recap 30"));

        // Nor does a turn before the last end replace that one's.
        for response in [Some("new"), None] {
            let store = Store::shared();
            store.apply(&prompt("one", 0)).await;
            store.apply(&stop(response, 30)).await;
            store.apply(&tool(41)).await;
            let mut saved = serde_json::to_value(store.snapshot().await).unwrap();
            saved[0].as_object_mut().unwrap().remove("stop_times");
            let store = Store::shared();
            store.hydrate(serde_json::from_value(saved).unwrap()).await;
            store.apply(&old).await;
            let row = store.by_session("s").await.unwrap();
            assert_eq!(row.recap.as_deref(), Some("recap 30"));
            assert_eq!(row.ai_title.as_deref(), Some("title 30"));
        }

        // A prompt as old as the session start before it still begins a turn.
        let ran = AgentEvent::ToolCompleted {
            id: id("s"),
            tool: "Bash".into(),
            success: true,
            at: at(21),
        };
        // So does one of a session first heard of by its tool call. Both also
        // across a daemon restart.
        let start = AgentEvent::Started {
            id: id("s"),
            at: at(20),
        };
        for first in [
            vec![&prompt("one", 0), &start, &tool(21)],
            vec![&prompt("one", 0), &start, &ran],
            vec![&ran],
        ] {
            for order in [[&old, &new], [&new, &old]] {
                let store = Store::shared();
                for event in &first {
                    store.apply(event).await;
                }
                let saved = serde_json::to_value(store.snapshot().await).unwrap();
                let store = Store::shared();
                store.hydrate(serde_json::from_value(saved).unwrap()).await;
                for event in order {
                    store.apply(event).await;
                }
                let row = store.by_session("s").await.unwrap();
                assert_eq!(row.state, AgentState::Working, "{first:?} {order:?}");
                assert_eq!(row.last_prompt_at, Some(at(20)));
            }
        }

        // Nor after a late stop had dated that row's end back.
        let store = Store::shared();
        store.apply(&prompt("one", 0)).await;
        store.apply(&stop(Some("new"), 30)).await;
        let mut saved = serde_json::to_value(store.snapshot().await).unwrap();
        let row = saved[0].as_object_mut().unwrap();
        row.remove("stop_times");
        row["state_source"]["at"] = serde_json::json!("2026-12-25T01:00:10Z");
        row["last_response_at"] = serde_json::json!("2026-12-25T01:00:10Z");
        let store = Store::shared();
        store.hydrate(serde_json::from_value(saved).unwrap()).await;
        store.apply(&new).await;
        store.apply(&stop(None, 15)).await;
        let row = store.by_session("s").await.unwrap();
        assert_eq!(row.state, AgentState::Idle);
        assert_eq!(row.recap.as_deref(), Some("recap 30"));
        assert_eq!(row.ai_title.as_deref(), Some("title 30"));

        // An error from before the new turn gives way to it.
        let store = Store::shared();
        store.apply(&prompt("one", 0)).await;
        store
            .apply(&AgentEvent::NotificationFired {
                id: id("s"),
                message: "failed".into(),
                level: NotificationLevel::Error,
                at: at(8),
            })
            .await;
        store
            .apply(&AgentEvent::ToolStarted {
                id: id("s"),
                tool: "Bash".into(),
                subagent: None,
                command: None,
                at: at(21),
            })
            .await;
        store.apply(&prompt("two", 20)).await;
        store.apply(&stop(Some("old"), 10)).await;
        let row = store.by_session("s").await.unwrap();
        assert_eq!(row.state, AgentState::Working);

        // The old stop came first: the repaired row is as fresh as its prompt.
        let store = Store::shared();
        store.apply(&prompt("one", 0)).await;
        store.apply(&stop(Some("old"), 10)).await;
        store.apply(&prompt("two", 600)).await;
        store.apply(&stop(Some("new"), 700)).await;
        store
            .apply(&AgentEvent::ToolStarted {
                id: id("s"),
                tool: "Bash".into(),
                subagent: None,
                command: None,
                at: at(901),
            })
            .await;
        store.apply(&stop(Some("new again"), 710)).await;
        store.apply(&prompt("three", 720)).await;
        let row = store.by_session("s").await.unwrap();
        assert_eq!(row.state, AgentState::Working);
        assert_eq!(row.last_activity_at, at(901));

        // The daemon's own clock put the end after a prompt that reopened the
        // session: that turn's stop still ends it.
        let tool = AgentEvent::ToolStarted {
            id: id("s"),
            tool: "Bash".into(),
            subagent: None,
            command: None,
            at: at(21),
        };
        for tool_first in [false, true] {
            let store = Store::shared();
            store.apply(&prompt("one", 0)).await;
            store
                .apply_observed(
                    &AgentEvent::SessionEnded {
                        id: id("s"),
                        at: at(30),
                    },
                    StateSource::PaneInventory,
                )
                .await;
            if tool_first {
                store.apply(&tool).await;
            }
            store.apply(&prompt("two", 20)).await;
            store.apply(&stop(Some("Shall I continue?"), 25)).await;
            let row = store.by_session("s").await.unwrap();
            assert_eq!(row.state, AgentState::Idle);
            assert!(row.awaiting_reply().is_some());
        }

        // A question the late prompt answered is over, though its turn is too.
        let store = Store::shared();
        store.apply(&prompt("one", 0)).await;
        store.apply(&stop(Some("Shall I continue?"), 10)).await;
        store
            .apply_observed(&stop(None, 30), StateSource::ProviderRecord)
            .await;
        store.apply(&prompt("yes", 20)).await;
        let row = store.by_session("s").await.unwrap();
        assert_eq!(row.state, AgentState::Idle);
        assert!(row.awaiting_reply.is_none());

        // An old row whose prompt was never seen still dates its summary.
        let store = Store::shared();
        store
            .apply(&AgentEvent::Started {
                id: id("s"),
                at: at(0),
            })
            .await;
        store.apply(&stop(None, 30)).await;
        let mut saved = serde_json::to_value(store.snapshot().await).unwrap();
        saved[0].as_object_mut().unwrap().remove("stop_times");
        let store = Store::shared();
        store.hydrate(serde_json::from_value(saved).unwrap()).await;
        store.apply(&stop(None, 10)).await;
        store.apply(&stop(None, 15)).await;
        store
            .apply(&AgentEvent::ToolStarted {
                id: id("s"),
                tool: "Bash".into(),
                subagent: None,
                command: None,
                at: at(41),
            })
            .await;
        store.apply(&stop(None, 16)).await;
        let row = store.by_session("s").await.unwrap();
        assert_eq!(row.recap.as_deref(), Some("recap 30"));
        assert_eq!(row.ai_title.as_deref(), Some("title 30"));

        // Late for the current turn, but newer than the summary held.
        let store = Store::shared();
        store.apply(&stop(Some("first"), 5)).await;
        store.apply(&prompt("one", 10)).await;
        store.apply(&prompt("two", 30)).await;
        store.apply(&stop(Some("second"), 20)).await;
        let row = store.by_session("s").await.unwrap();
        assert_eq!(row.recap.as_deref(), Some("recap 20"));
        assert_eq!(row.ai_title.as_deref(), Some("title 20"));
        assert_eq!(row.state, AgentState::Working);
    }

    /// A late completion of an earlier turn's subagent leaves the one the new
    /// turn started.
    #[tokio::test]
    async fn a_late_subagent_completion_leaves_a_newer_subagent() {
        let base = datetime!(2026-12-25 01:00:00 UTC);
        let at = |seconds| base + time::Duration::seconds(seconds);
        let prompt = |seconds| AgentEvent::PromptSubmitted {
            id: id("s"),
            prompt: format!("prompt {seconds}"),
            at: at(seconds),
        };
        let start = |name: &str, seconds| AgentEvent::ToolStarted {
            id: id("s"),
            tool: "Task".into(),
            subagent: Some(crate::event::SubagentSpec {
                kind: name.into(),
                description: None,
            }),
            command: None,
            at: at(seconds),
        };
        let done = |seconds| AgentEvent::ToolCompleted {
            id: id("s"),
            tool: "Task".into(),
            success: true,
            at: at(seconds),
        };
        let store = Store::shared();
        for event in [
            prompt(0),
            prompt(20),
            start("Explore", 8),
            start("general-purpose", 21),
        ] {
            store.apply(&event).await;
        }
        let row = store.by_session("s").await.unwrap();
        assert_eq!(row.subagents.len(), 2);
        store.apply(&done(9)).await;
        let row = store.by_session("s").await.unwrap();
        assert_eq!(row.subagents.len(), 1);
        assert_eq!(row.subagents[0].started_at, at(21));
        store.apply(&done(25)).await;
        assert!(store.by_session("s").await.unwrap().subagents.is_empty());
    }

    /// A Codex turn that ended at its quota stays so through its own late
    /// tool call and prompt, whichever way they arrive.
    #[tokio::test]
    #[allow(clippy::too_many_lines)]
    async fn late_work_does_not_lift_the_quota_a_turn_ended_at() {
        let base = datetime!(2026-12-25 01:00:00 UTC);
        let at = |seconds| base + time::Duration::seconds(seconds);
        let codex = || {
            let mut codex = id("s");
            codex.kind = AgentKind::Codex;
            codex
        };
        let prompt = |text: &str, seconds| AgentEvent::PromptSubmitted {
            id: codex(),
            prompt: text.into(),
            at: at(seconds),
        };
        let stop = |response: Option<&str>, seconds| AgentEvent::TurnStopped {
            id: codex(),
            response: response.map(Into::into),
            recap: None,
            ai_title: None,
            last_input: None,
            background: None,
            idle_confirmed: false,
            at: at(seconds),
        };
        let started = AgentEvent::ToolStarted {
            id: codex(),
            tool: "exec_command".into(),
            subagent: None,
            command: None,
            at: at(21),
        };
        let completed = AgentEvent::ToolCompleted {
            id: codex(),
            tool: "exec_command".into(),
            success: true,
            at: at(21),
        };
        let capped = AgentEvent::RateLimited {
            id: codex(),
            scope: RateLimitScope::FiveHour,
            source: RateLimitSource::CodexRollout,
            resets_at: None,
            message: None,
            at: at(25),
        };
        // The rollout can tell the failure and the work after it, too.
        let failed = AgentEvent::NotificationFired {
            id: codex(),
            level: NotificationLevel::Error,
            message: "stream error".into(),
            at: at(26),
        };
        let rollout = AgentEvent::ToolStarted {
            id: codex(),
            tool: "codex rollout activity".into(),
            subagent: None,
            command: None,
            at: at(27),
        };
        let store = Store::shared();
        for event in [&prompt("one", 0), &capped, &stop(None, 30), &failed] {
            store.apply(event).await;
        }
        store
            .apply_observed(&rollout, StateSource::ProviderRecord)
            .await;
        for event in [&prompt("two", 20), &stop(Some("old"), 10)] {
            let row = store.by_session("s").await.unwrap();
            assert_eq!(row.state, AgentState::Error);
            store.apply(event).await;
        }
        let row = store.by_session("s").await.unwrap();
        assert_eq!(row.state, AgentState::Error);
        assert!(row.rate_limit_source.is_some());

        // A late prompt that begins its turn lifts an older quota like one on
        // time, so a later error is not taken for it.
        let notice = |level, seconds| AgentEvent::NotificationFired {
            id: codex(),
            level,
            message: "note".into(),
            at: at(seconds),
        };
        for level in [NotificationLevel::Info, NotificationLevel::NeedsInput] {
            let store = Store::shared();
            let mut older = capped.clone();
            if let AgentEvent::RateLimited { at: time, .. } = &mut older {
                *time = at(8);
            }
            let mut tool = started.clone();
            if let AgentEvent::ToolStarted { at: time, .. } = &mut tool {
                *time = at(23);
            }
            for event in [
                &prompt("one", 0),
                &older,
                &notice(level, 21),
                &prompt("two", 20),
                &stop(Some("old"), 10),
                &notice(NotificationLevel::Error, 22),
                &tool,
            ] {
                store.apply(event).await;
            }
            let row = store.by_session("s").await.unwrap();
            assert_eq!(row.state, AgentState::Error);
            assert_eq!(row.rate_limit_source, None);
        }

        for source in [StateSource::Hook, StateSource::ProviderRecord] {
            for tool in [&started, &completed] {
                let store = Store::shared();
                store.apply(&prompt("one", 0)).await;
                for event in [&capped, &stop(None, 30)] {
                    if source == StateSource::Hook {
                        store.apply(event).await;
                    } else {
                        store.apply_observed(event, source).await;
                    }
                }
                for event in [tool, &prompt("two", 20), &stop(Some("old"), 10)] {
                    store.apply(event).await;
                    let row = store.by_session("s").await.unwrap();
                    assert_eq!(row.state, AgentState::Error, "{source:?} {event:?}");
                    assert!(row.rate_limit_source.is_some(), "{source:?} {event:?}");
                }
                // The next turn lifts it.
                store.apply(&prompt("three", 40)).await;
                let row = store.by_session("s").await.unwrap();
                assert_eq!(row.state, AgentState::Working);
                assert_eq!(row.rate_limit_source, None);
            }
        }
    }

    /// A question after a peer's prompt is the person's once their own prompt,
    /// however late, shows that it was theirs. The peer's own stays the
    /// peer's.
    #[tokio::test]
    #[allow(clippy::too_many_lines)]
    async fn a_late_prompt_keeps_no_question_from_the_person() {
        let base = OffsetDateTime::now_utc() + time::Duration::minutes(1);
        let at = |seconds| base + time::Duration::seconds(seconds);
        let prompt = |text: &str, seconds| AgentEvent::PromptSubmitted {
            id: id("s"),
            prompt: text.into(),
            at: at(seconds),
        };
        let tool = |seconds| AgentEvent::ToolStarted {
            id: id("s"),
            tool: "Bash".into(),
            subagent: None,
            command: None,
            at: at(seconds),
        };
        let stop = |text: &str, seconds| AgentEvent::TurnStopped {
            id: id("s"),
            response: Some(text.into()),
            recap: None,
            ai_title: None,
            last_input: None,
            background: None,
            idle_confirmed: false,
            at: at(seconds),
        };
        let (peer, mine) = (prompt("peer", 10), prompt("mine", 20));
        let (done, asks) = (stop("Done.", 15), stop("Shall I continue?", 30));
        for order in [
            // The peer's late, the person's after its turn.
            [&tool(11), &peer, &done, &tool(21), &asks, &mine],
            // The peer's on time, the person's late.
            [&peer, &done, &tool(21), &mine, &asks, &mine],
            // Both after the end.
            [&tool(11), &done, &tool(21), &asks, &peer, &mine],
            // Only the peer's.
            [&tool(11), &peer, &done, &tool(21), &asks, &peer],
        ] {
            let theirs = order
                .iter()
                .any(|event| std::ptr::eq(*event, &raw const mine));
            let store = Store::shared();
            store
                .apply(&AgentEvent::Started {
                    id: id("s"),
                    at: at(0),
                })
                .await;
            let token = store
                .expect_prompt("%1", None, "peer", PromptOrigin::Peer)
                .await;
            assert!(token.is_some());
            for event in order {
                store.apply(event).await;
            }
            let row = store.by_session("s").await.unwrap();
            assert_eq!(row.state, AgentState::Idle);
            assert_eq!(row.awaiting_reply().is_some(), theirs, "{order:?}");
            // The same answer told again changes nothing, nor does the one of
            // the turn before, also across a restart.
            let saved = serde_json::to_value(store.snapshot().await).unwrap();
            for store in [store, Store::shared()] {
                store
                    .hydrate(serde_json::from_value(saved.clone()).unwrap())
                    .await;
                // Without the newer prompt, the older answer could be newer.
                let before = if theirs { &done } else { &asks };
                for event in [&asks, before, &asks] {
                    store.apply(event).await;
                    let row = store.by_session("s").await.unwrap();
                    assert_eq!(row.awaiting_reply().is_some(), theirs, "{order:?}");
                    assert_eq!(row.last_response_at, Some(at(30)), "{order:?}");
                }
            }
        }

        // A peer's prompt takes its question also when it is the first one.
        let store = Store::shared();
        store
            .apply(&AgentEvent::Started {
                id: id("s"),
                at: at(0),
            })
            .await;
        let token = store
            .expect_prompt("%1", None, "peer", PromptOrigin::Peer)
            .await;
        assert!(token.is_some());
        for (event, shown) in [
            (&tool(11), false),
            (&asks, true),
            (&peer, false),
            (&asks, false),
        ] {
            store.apply(event).await;
            let row = store.by_session("s").await.unwrap();
            assert_eq!(row.awaiting_reply().is_some(), shown, "{event:?}");
        }
        let saved = serde_json::to_value(store.snapshot().await).unwrap();
        let store = Store::shared();
        store.hydrate(serde_json::from_value(saved).unwrap()).await;
        store.apply(&asks).await;
        let row = store.by_session("s").await.unwrap();
        assert!(row.awaiting_reply().is_none());

        // The answer can come after the person's prompt and a bare stop, also
        // across a daemon restart.
        let silent = AgentEvent::TurnStopped {
            id: id("s"),
            response: None,
            recap: None,
            ai_title: None,
            last_input: None,
            background: None,
            idle_confirmed: false,
            at: at(30),
        };
        for answered in [29, 20] {
            let store = Store::shared();
            store
                .apply(&AgentEvent::Started {
                    id: id("s"),
                    at: at(0),
                })
                .await;
            let token = store
                .expect_prompt("%1", None, "peer", PromptOrigin::Peer)
                .await;
            assert!(token.is_some());
            for event in [&tool(11), &peer, &done, &tool(21), &silent, &mine] {
                store.apply(event).await;
            }
            let row = store.by_session("s").await.unwrap();
            assert!(row.awaiting_reply().is_none());
            let saved = serde_json::to_value(store.snapshot().await).unwrap();
            let store = Store::shared();
            store.hydrate(serde_json::from_value(saved).unwrap()).await;
            store.apply(&stop("Shall I continue?", answered)).await;
            let row = store.by_session("s").await.unwrap();
            assert_eq!(row.state, AgentState::Idle);
            assert!(row.awaiting_reply().is_some());
        }

        // A peer's prompt after the person's, also late, takes the question,
        // also across a restart. Until it is reported the question may be the
        // person's, so it is shown.
        let (later, asks_later) = (prompt("peer again", 40), stop("Shall I continue?", 50));
        for order in [
            [&silent, &mine, &tool(41), &asks_later, &later],
            [&mine, &silent, &tool(41), &asks_later, &later],
            [&silent, &mine, &tool(41), &later, &asks_later],
            [&silent, &tool(41), &asks_later, &later, &mine],
        ] {
            let store = Store::shared();
            store
                .apply(&AgentEvent::Started {
                    id: id("s"),
                    at: at(0),
                })
                .await;
            for text in ["peer", "peer again"] {
                let token = store
                    .expect_prompt("%1", None, text, PromptOrigin::Peer)
                    .await;
                assert!(token.is_some());
            }
            let (mut person, mut agent) = (false, false);
            for event in [&peer, &done, &tool(21)].into_iter().chain(order) {
                store.apply(event).await;
                person |= std::ptr::eq(event, &raw const mine);
                agent |= std::ptr::eq(event, &raw const later);
                let unsure = person && !agent && std::ptr::eq(event, &raw const asks_later);
                let row = store.by_session("s").await.unwrap();
                assert_eq!(
                    row.awaiting_reply().is_some(),
                    unsure,
                    "{order:?} {event:?}"
                );
            }
            let row = store.by_session("s").await.unwrap();
            assert_eq!(row.state, AgentState::Idle, "{order:?}");
            let saved = serde_json::to_value(store.snapshot().await).unwrap();
            let store = Store::shared();
            store.hydrate(serde_json::from_value(saved).unwrap()).await;
            store.apply(&asks_later).await;
            let row = store.by_session("s").await.unwrap();
            assert!(row.awaiting_reply().is_none(), "{order:?}");
        }

        // A peer's prompt from before the person's, sent but told last, or
        // never, leaves them the question.
        let store = Store::shared();
        store
            .apply(&AgentEvent::Started {
                id: id("s"),
                at: at(0),
            })
            .await;
        for text in ["peer", "peer between"] {
            let token = store
                .expect_prompt("%1", None, text, PromptOrigin::Peer)
                .await;
            assert!(token.is_some());
        }
        let between = prompt("peer between", 16);
        let answer = stop("Done.", 19);
        for event in [&tool(11), &peer, &done, &answer, &tool(21), &asks, &mine] {
            store.apply(event).await;
        }
        for event in [&between, &asks] {
            let row = store.by_session("s").await.unwrap();
            assert!(row.awaiting_reply().is_some(), "{event:?}");
            store.apply(event).await;
        }
        let row = store.by_session("s").await.unwrap();
        assert!(row.awaiting_reply().is_some());

        // A peer's late prompt told twice is still the peer's.
        let store = Store::shared();
        store
            .apply(&AgentEvent::Started {
                id: id("s"),
                at: at(0),
            })
            .await;
        for text in ["peer", "peer again"] {
            let token = store
                .expect_prompt("%1", None, text, PromptOrigin::Peer)
                .await;
            assert!(token.is_some());
        }
        let again = prompt("peer again", 20);
        for event in [&peer, &done, &tool(21), &asks, &again, &again] {
            store.apply(event).await;
        }
        let row = store.by_session("s").await.unwrap();
        assert!(row.awaiting_reply().is_none());
    }

    /// Hooks out of order around a turn that ended without a response, and
    /// across a daemon restart.
    #[tokio::test]
    async fn late_events_neither_bring_old_background_work_back_nor_drop_the_latest() {
        let base = datetime!(2026-12-25 01:00:00 UTC);
        let at = |seconds| base + time::Duration::seconds(seconds);
        let stop = |shells, response: Option<&str>, seconds| AgentEvent::TurnStopped {
            id: id("s"),
            response: response.map(Into::into),
            recap: None,
            ai_title: None,
            last_input: None,
            background: Some(BackgroundWork {
                shells,
                ..BackgroundWork::default()
            }),
            idle_confirmed: false,
            at: at(seconds),
        };
        let prompt = |seconds| AgentEvent::PromptSubmitted {
            id: id("s"),
            prompt: "go".into(),
            at: at(seconds),
        };
        let shells = |agent: &Agent| agent.background.map(|work| work.shells);

        let store = Store::shared();
        store.apply(&prompt(0)).await;
        store.apply(&stop(1, Some("started"), 10)).await;
        store.apply(&stop(0, None, 20)).await;
        // The first stop again, before and after a restart.
        store.apply(&stop(1, Some("started"), 10)).await;
        let row = store.by_session("s").await.unwrap();
        assert_eq!(shells(&row), Some(0));
        let saved = serde_json::to_value(&row).unwrap();
        let store = Store::shared();
        store
            .hydrate(vec![serde_json::from_value(saved).unwrap()])
            .await;
        store.apply(&stop(1, Some("started"), 10)).await;
        assert_eq!(shells(&store.by_session("s").await.unwrap()), Some(0));

        // A prompt and a session start from before the latest report arrive
        // after it.
        store.apply(&stop(2, None, 40)).await;
        store.apply(&prompt(35)).await;
        store
            .apply(&AgentEvent::Started {
                id: id("s"),
                at: at(36),
            })
            .await;
        assert_eq!(shells(&store.by_session("s").await.unwrap()), Some(2));
        store.apply(&prompt(50)).await;
        assert_eq!(shells(&store.by_session("s").await.unwrap()), None);
    }

    #[test]
    fn a_question_comes_before_background_work() {
        let agent: Agent = serde_json::from_value(serde_json::json!({
            "kind": "claude_code", "agent_session_id": "s", "cwd": "/repo", "state": "idle",
            "started_at": "2026-12-25T01:00:00Z", "last_activity_at": "2026-12-25T01:00:00Z",
            "background": {"shells": 1},
        }))
        .unwrap();
        assert!(agent.background().is_some());
        let asked = Agent {
            awaiting_reply: Some(AwaitingReply {
                question: "Ship it?".into(),
                since: agent.started_at,
            }),
            ..agent
        };
        assert_eq!(asked.background(), None);
    }

    #[test]
    fn background_work_names_its_kinds() {
        let work = BackgroundWork {
            shells: 1,
            agents: 2,
            others: 1,
            scheduled: 1,
            at: None,
        };
        assert_eq!(work.label(), "1 shell, 2 agents, 1 task, 1 scheduled");
        assert_eq!(BackgroundWork::default().label(), "");
    }

    #[test]
    fn a_last_input_says_its_size_and_when_its_cache_time_passed() {
        let at = datetime!(2026-12-25 01:00:00 UTC);
        let input = |tokens, cache_ttl_secs| LastInput {
            tokens,
            at,
            cache_ttl_secs,
        };
        let hour = input(1, Some(3_600));
        assert!(!hour.cache_may_have_expired(at + time::Duration::seconds(3_599)));
        assert!(hour.cache_may_have_expired(at + time::Duration::seconds(3_600)));
        assert!(!input(1, None).cache_may_have_expired(at + time::Duration::days(9)));
        for (tokens, label) in [
            (950, "950"),
            (149_600, "150k"),
            (999_499, "999k"),
            (999_500, "1.0M"),
            (1_240_000, "1.2M"),
            (u64::MAX, "18446744073709.6M"),
        ] {
            assert_eq!(input(tokens, None).tokens_label(), label);
        }
    }
}
