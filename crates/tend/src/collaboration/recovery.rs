//! Daemon-owned recovery records. No synthetic agent reply or automatic execution.
use super::{
    addresses, spawn_coordination::LAUNCH_CLOSED_AFTER_WAKE,
    undelivered::RECIPIENT_WINDOW_UNCONFIRMED, CollaborationError, CollaborationReply,
    CollaborationRequest, CollaborationStore, HumanAction, Participant, RequestKind, RequestStatus,
    WorkMode,
};
use crate::{Agent, AgentKind, AgentState};
use serde::{Deserialize, Serialize};
use time::OffsetDateTime;

#[cfg(test)]
mod lifecycle_replay;
mod overdue_cooldown;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct PeerInterruption {
    pub request_id: String,
    pub reason: String,
    pub active: bool,
    #[serde(with = "time::serde::rfc3339")]
    pub observed_at: OffsetDateTime,
    pub reset_at: Option<String>,
    pub action_request_id: Option<String>,
    pub decision: Option<CollaborationReply>,
    /// When the recipient of a `rate_limited` or `error` episode was first
    /// seen healthy again. The episode ends only after it stayed healthy for
    /// [`RECOVERED_AFTER`]: a capped agent resumed by `continue` works for a
    /// few seconds and hits its limit again, and ending the episode on that
    /// blip closed the person's item and opened a new one each cycle (990
    /// items for one capped session on one host in four days).
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "time::serde::rfc3339::option"
    )]
    pub healthy_since: Option<OffsetDateTime>,
    /// When `reason` became what it is now, within this episode: an episode
    /// that changes reason (an error, then the recipient's row gone) keeps
    /// `observed_at` but restarts this. Absent on episodes older than the
    /// field until the next reconcile stamps it.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "time::serde::rfc3339::option"
    )]
    pub reason_since: Option<OffsetDateTime>,
}

/// How long the recipient of a flapping episode (`rate_limited`, `error`)
/// must stay working or idle before the episode counts as over.
pub const RECOVERED_AFTER: time::Duration = time::Duration::minutes(10);

/// Reasons whose recipient flaps: a resume prompt makes it work briefly
/// before the same condition returns.
fn flapping(reason: &str) -> bool {
    matches!(reason, "rate_limited" | "error")
}

impl CollaborationRequest {
    pub fn peer_interrupted(&self) -> bool {
        !self.status.is_terminal()
            && self
                .interruption
                .as_ref()
                .is_some_and(|i| i.active && i.request_id == self.id)
    }
}

pub(super) fn exact_agent<'a>(participant: &Participant, agents: &'a [Agent]) -> Option<&'a Agent> {
    if participant.console {
        return None;
    }
    // Session identity survives pane/socket moves; process state must follow it.
    agents.iter().find(|a| {
        a.kind == participant.agent_kind
            && a.session_id == participant.agent_session_id
            && (!a
                .session_id
                .starts_with(crate::state::SYNTHETIC_SESSION_PREFIX)
                || (a.pane.as_deref() == Some(participant.pane.as_str())
                    && a.tmux_socket == participant.socket))
    })
}

fn reason(agent: &Agent) -> Option<&'static str> {
    match agent.state {
        AgentState::Error if agent.rate_limit_scope.is_some() => Some("rate_limited"),
        AgentState::Error => Some("error"),
        AgentState::Stopped => Some("stopped"),
        AgentState::WaitingChoice
            if agent.kind == AgentKind::ClaudeCode
                && agent
                    .last_notification
                    .as_deref()
                    .is_some_and(is_claude_approval) =>
        {
            Some("approval_required")
        }
        AgentState::WaitingChoice
            if agent.kind == AgentKind::ClaudeCode
                && agent
                    .last_notification
                    .as_deref()
                    .is_some_and(crate::adapters::claude::is_question) =>
        {
            Some("input_required")
        }
        AgentState::WaitingInput if agent.last_notification.is_some() => Some("input_required"),
        _ => None,
    }
}

/// A Claude row's notification says a permission dialog is open: Claude's
/// own wording (`Notification`, or Tend's notify-only `PermissionRequest`
/// hook), or Tend's approval card for a Tend-launched task, which is also
/// the instruction once that card expires. On a Tend task the card and the
/// notice fire in parallel, so whichever lands last, it reads the same.
fn is_claude_approval(message: &str) -> bool {
    message.starts_with(crate::adapters::claude::APPROVAL_NOTIFICATION_PREFIX)
        || message == crate::provider_approval::OPEN_AGENT
}

fn missing_binding_reason(
    request: &CollaborationRequest,
    agent: Option<&Agent>,
    missing: &mut std::collections::HashMap<String, OffsetDateTime>,
    now: OffsetDateTime,
) -> Option<&'static str> {
    if agent.is_some()
        || super::is_pending_session(&request.to.agent_session_id)
        || request.status.is_terminal()
        || (request.status != RequestStatus::Claimed
            && request.wake_delivery.is_none()
            && request.notified_at.is_none())
    {
        missing.remove(&request.id);
        return None;
    }
    let since = missing.entry(request.id.clone()).or_insert(now);
    (now - *since >= time::Duration::minutes(2)
        || request
            .interruption
            .as_ref()
            .is_some_and(|i| i.active && i.reason == "binding_unavailable"))
    .then_some("binding_unavailable")
}

/// The request was handed to a worker launch (a wake typed, or part-way) and
/// was never claimed, and that launch is durably closed: in `closed` this
/// pass, or already held for it (a historical or pruned launch record does
/// not end an open episode while the row still waits on it).
fn launch_closed_after_wake(
    request: &CollaborationRequest,
    closed: &std::collections::HashSet<String>,
) -> Option<&'static str> {
    let launch = super::spawn_coordination::delivered_unclaimed_launch(request)?;
    (closed.contains(launch)
        || request.interruption.as_ref().is_some_and(|info| {
            info.active && info.request_id == request.id && info.reason == LAUNCH_CLOSED_AFTER_WAKE
        }))
    .then_some(LAUNCH_CLOSED_AFTER_WAKE)
}

/// The recipient claimed this request, was reminded at a Stop boundary to
/// reply, and is still Idle a full backoff after its latest recorded Stop
/// without a reply, with no prompt submitted since and no progress update
/// within `PROGRESS_QUIET`. The Stop and the prompt
/// are hook facts; a timeout-inferred Idle without a Stop never qualifies,
/// because working again clears the recorded Stop (see the caller).
fn reply_overdue<'a>(
    request: &CollaborationRequest,
    agent: Option<&Agent>,
    requests: impl IntoIterator<Item = &'a CollaborationRequest>,
    now: OffsetDateTime,
) -> Option<&'static str> {
    let offer = request.turn_offer.as_ref()?;
    let stop = offer.unanswered_stop_at?;
    let agent = agent?;
    (request.status == RequestStatus::Claimed
        && request.reply.is_none()
        && agent.state == AgentState::Idle
        && agent.last_prompt_at.is_none_or(|at| at <= stop)
        && offer.reminder_overdue(now)
        && !super::turn_offer::progress_reported_recently(request, now)
        && !super::turn_offer::waits_on_own_request(requests, &request.to, request.claimed_at))
    .then_some("reply_overdue")
}

/// The claimant was seen working, or took a new prompt, after its recorded
/// Stop: that idle episode is over and must not be judged overdue later.
fn close_stale_stop(request: &mut CollaborationRequest, agent: Option<&Agent>) {
    let Some(agent) = agent else { return };
    let Some(offer) = request.turn_offer.as_mut() else {
        return;
    };
    // Only work begun after that Stop ends the episode. The Stop hook asks
    // for its offers before the stop itself is recorded, so a reconcile in
    // between still sees the turn that is ending as Working.
    if offer.unanswered_stop_at.is_some_and(|stop| {
        (agent.state == AgentState::Working && agent.state_entered_at > stop)
            || agent.last_prompt_at.is_some_and(|at| at > stop)
    }) {
        offer.unanswered_stop_at = None;
    }
}

/// A room as a grouping key.
pub(super) fn subject_room(room: &super::RoomId) -> String {
    serde_json::to_string(room).unwrap_or_default()
}

fn recovery_action(
    parent: &CollaborationRequest,
    id: String,
    now: OffsetDateTime,
    current_reason: &str,
) -> CollaborationRequest {
    let mut action = parent.clone();
    action.id = id;
    action.late_replies.clear();
    action.retirement = None;
    action.task_contract = None;
    action.attempt = None;
    action.supersedes_request_id = None;
    action.superseded_by = None;
    action.dispatch_id = None;
    action.source_node_id = None;
    action.delegation_parent = None;
    action.from = Participant::console(parent.from.room.clone());
    action.from.console = false;
    action.from.agent_kind = AgentKind::Task;
    action.from.agent_session_id = "tend:peer-recovery".into();
    action.from.pane = "tend-recovery".into();
    action.from.alias = Some("Tend recovery".into());
    action.to = Participant::console(parent.from.room.clone());
    action.initiator = None;
    action.provenance = None;
    action.protected_review = None;
    action.parent_request_id = Some(parent.id.clone());
    action.kind = RequestKind::Question;
    action.work_mode = WorkMode::ReadOnly;
    action.human_action = Some(HumanAction::Choice);
    action.fyi = false;
    action.seen = None;
    action.body = recovery_body(
        &parent.to.agent_session_id,
        &parent.id,
        current_reason,
        parent
            .interruption
            .as_ref()
            .and_then(|i| i.reset_at.as_deref()),
    );
    action.status = RequestStatus::Queued;
    action.created_at = now;
    action.claimed_at = None;
    action.notified_at = None;
    action.wake_prompt_observed_at = None;
    action.reply_notified_at = None;
    action.reply_read_at = None;
    action.reply_wake = None;
    action.wake_delivery = None;
    action.reply = None;
    action.turn_offer = None;
    action.sender_follow = None;
    action.wake_retry = None;
    action.updates.clear();
    action.subject_check = None;
    action.subject_bindings.clear();
    action.closure = None;
    action.system_ask = Some(super::system_asks::SystemAskState {
        subject_session: parent.to.agent_session_id.clone(),
        ..super::system_asks::SystemAskState::default()
    });
    action
}

pub(super) fn recovery_body(
    session: &str,
    request_id: &str,
    current_reason: &str,
    reset: Option<&str>,
) -> String {
    if matches!(current_reason, "approval_required" | "input_required") {
        let needed = if current_reason == "approval_required" {
            "approval"
        } else {
            "input"
        };
        return format!(
            "Tend is retaining request {request_id} while recipient {session} waits for provider {needed}.\nThe request has not completed. Open this exact recipient's prompt and review its sender/action preview. Resolve the provider prompt, or choose to wait or stop the work. Tend will observe the recipient resume and clear this recovery item automatically; do not resend the request or relaunch the agent merely to clear the hold. Answering this recovery item does not itself grant provider tool permissions."
        );
    }
    if current_reason == "reply_overdue" {
        return format!(
            "Tend is retaining request {request_id}: recipient {session} claimed it, was reminded to reply, and is idle without replying.\nThe request has not completed. Choose: wait, ask the recipient for its result (tend_update_request on {request_id}), or stop this work attempt. Tend clears this item when the recipient replies or resumes work; do not resend the request. Your answer records a decision; it does not restart, cancel, or spend automatically."
        );
    }
    if current_reason == "wake_unsubmitted" {
        return format!(
            "Tend woke recipient {session} for request {request_id} twice, but no prompt was submitted and the request was never claimed.\nThe recipient is idle; its input line may hold an unsent draft, or the terminal may have dropped Enter. Open this exact recipient's pane and look before pressing anything: submit or clear the draft, then the agent can claim {request_id}. Tend will not type the wake again. Choose: fix the pane and wait, hand the work off, or stop this attempt."
        );
    }
    if current_reason == "wake_undelivered" {
        return format!(
            "Tend could not deliver request {request_id} to recipient {session}: the recipient is idle, but no wake reached it and it never claimed the request.\nThe request has not started. Tend refused to type into that pane (for example, an unresolved stop recorded for the pane) or the terminal write failed. Open this exact recipient's pane, or have it claim {request_id} with tend_inbox; Tend clears this item once the request is delivered or claimed. Choose: fix the pane and wait, hand the work off, or stop this attempt. Do not resend the request."
        );
    }
    if current_reason == RECIPIENT_WINDOW_UNCONFIRMED {
        return format!(
            "Tend did not deliver request {request_id}: recipient {session} is gone. Another agent has the same name in a window with the same id, but Tend cannot confirm that it is the window the request was sent to (the terminal server restarted since, or does not say when it started), so it was not given the request.\nThe request has not started. If the original session returns, it still gets it. Choose: wait for that session, cancel {request_id} and send it to an agent you have checked, or stop this attempt."
        );
    }
    if current_reason == LAUNCH_CLOSED_AFTER_WAKE {
        let launch = session
            .strip_prefix(super::PENDING_LAUNCH_PREFIX)
            .unwrap_or(session);
        return format!(
            "Tend started delivering request {request_id} to worker launch {launch}, but that launch closed (for example, the observed worker process exited) before any agent claimed the request.\nDelivery is uncertain: a wake was typed or part-way into the worker's pane, so the worker may or may not have read it, and nothing claimed or completed it. Tend did not expire, resend, or rebind the request. Choose: wait while you inspect the launch (`tend workers`) and its pane; retry by retiring {request_id} (`tend msg retire`) and sending one new request with a new dispatch_id (reusing this dispatch_id returns this request); hand the work to a worker you have checked; or stop this attempt. Your answer records a decision; it does not restart, cancel, or spend automatically."
        );
    }
    let observation = if current_reason == "binding_unavailable" {
        "cannot verify the recipient binding; delivery and execution are uncertain, and process exit is not established"
    } else {
        "detected an interrupted peer"
    };
    format!("Tend {observation}: {session} ({current_reason}).\nOriginal request: {request_id}\nReset: {}\nChoose: wait and recheck, arrange a safe handoff, or stop this work attempt. Recommendation: inspect existing work before reassignment; a capped agent may resume. Your answer records a decision; it does not restart, cancel, or spend automatically.", reset.unwrap_or("unknown"))
}

fn refresh_recovery_action(
    action: &CollaborationRequest,
    info: &PeerInterruption,
    now: OffsetDateTime,
    recipient_session: &str,
) -> Option<CollaborationRequest> {
    if action.from.agent_session_id != "tend:peer-recovery" {
        return None;
    }
    let mut refreshed = action.clone();
    refreshed.interruption = Some(info.clone());
    // Older bulk expiry could retire an unanswered recovery question while
    // its parent remained open. Restore that exact daemon-owned question;
    // explicit cancellation and actual replies remain terminal.
    if super::lifecycle::restorable_expired_recovery_item(action, info) {
        refreshed.status = RequestStatus::Queued;
        refreshed.notified_at = None;
    }
    if info.active && !refreshed.status.is_terminal() {
        refreshed.body = recovery_body(
            recipient_session,
            &info.request_id,
            &info.reason,
            info.reset_at.as_deref(),
        );
    }
    if !info.active && !action.status.is_terminal() {
        refreshed.status = RequestStatus::Cancelled;
    }
    if action.reply.is_some() {
        // The daemon delivered its own request's answer to the parent;
        // no service pane remains to wake.
        refreshed.mark_reply_read(now);
    }
    (refreshed != *action).then_some(refreshed)
}

impl CollaborationStore {
    /// Reconcile a local authoritative registry. Unknown/missing identities never
    /// imply death or quota exhaustion. A delivered request whose exact binding
    /// stays absent is reported as uncertain after a grace period, without
    /// resending, cancelling, or changing execution authority.
    #[allow(clippy::too_many_lines)] // Keep parent/action reconciliation and their atomic publication together.
    pub async fn reconcile_peer_interruptions(
        &self,
        agents: &[Agent],
    ) -> Result<(), CollaborationError> {
        self.ensure_enabled()?;
        // Before the transaction lock: the launch lock is ordered first.
        let closed_launches = self.closed_launches_after_delivery().await;
        let _transaction = self.transaction_lock.lock().await;
        let now = OffsetDateTime::now_utc();
        // With `wake = "never"` nothing is ever typed, so waiting is expected.
        let typed_wakes = self
            .turn_continuation
            .load(std::sync::atomic::Ordering::SeqCst);
        let snapshot = self.requests.read().await;
        self.prune_ready_pending(&snapshot);
        let mut missing = self.missing_recipients.lock().await;
        missing.retain(|id, _| snapshot.get(id).is_some_and(|r| !r.status.is_terminal()));
        let mut changed = Vec::new();
        // Open managed recovery items by (room, recipient session, whether
        // they are about external work): a new interruption of a session
        // that already has one of the same visibility joins it, so an
        // ordinary item never comes to wrap an external row (nor an
        // external one an ordinary row) after its id was minted.
        let mut open_by_subject: std::collections::HashMap<(String, String, bool), String> =
            snapshot
                .values()
                .filter(|r| r.needs_human_response())
                .filter(|r| {
                    super::system_asks::system_ask_kind(r)
                        == Some(super::system_asks::SystemAskKind::Recovery)
                })
                .filter_map(|r| {
                    let state = r.system_ask.as_ref()?;
                    Some((
                        (
                            subject_room(&r.to.room),
                            state.subject_session.clone(),
                            state.external || super::external_id_shape(&r.id),
                        ),
                        r.id.clone(),
                    ))
                })
                .collect();
        for original in snapshot.values().filter(|r| {
            !r.to.console
                && !r.to.is_external()
                && r.expects_reply
                && r.kind != RequestKind::Notice
                && (!r.status.is_terminal() || r.interruption.is_some())
        }) {
            let agent = exact_agent(&original.to, agents);
            let missing_reason = missing_binding_reason(original, agent, &mut missing, now);
            // A wake reached (or was being typed into) a worker launch that
            // closed before anyone claimed the request. Delivery is
            // uncertain, so it is neither expired as undelivered nor
            // rebound; the episode holds while the row stays so, even after
            // the closed launch record itself is pruned.
            let launch_closed = launch_closed_after_wake(original, &closed_launches);
            // A fresh worker may still be at a startup/trust dialog. Track
            // approvals only after this request was actually handed over.
            let handed_over = original.notified_at.is_some()
                || (original.status == RequestStatus::Claimed && original.wake_delivery.is_none());
            let current_reason = agent
                .and_then(reason)
                .filter(|reason| {
                    !matches!(*reason, "approval_required" | "input_required") || handed_over
                })
                .or(launch_closed)
                .or(missing_reason)
                .or_else(|| self.recipient_window_unconfirmed(original, now))
                .or_else(|| reply_overdue(original, agent, snapshot.values(), now))
                .or_else(|| {
                    super::wake_retry::wake_exhausted_unsubmitted(original, agent, now)
                        .then_some("wake_unsubmitted")
                })
                .or_else(|| {
                    let recipient = agent.or_else(|| self.ready_pending_agent(original, agents));
                    (typed_wakes && super::wake_retry::wake_undelivered(original, recipient, now))
                        .then_some("wake_undelivered")
                });
            let mut parent = original.clone();
            close_stale_stop(&mut parent, agent);
            if let Some(current_reason) = current_reason.filter(|_| !parent.status.is_terminal()) {
                if !parent.peer_interrupted() {
                    parent.interruption = Some(PeerInterruption {
                        request_id: parent.id.clone(),
                        reason: current_reason.into(),
                        active: true,
                        observed_at: now,
                        reset_at: agent
                            .and_then(|a| a.rate_limited_until)
                            .map(|t| t.to_string()),
                        action_request_id: None,
                        decision: None,
                        healthy_since: None,
                        reason_since: Some(now),
                    });
                }
                // Decided before any id is minted: an item about an
                // external participant's work gets an external id.
                let external = super::involves_external(&parent);
                let info = parent.interruption.as_mut().expect("initialized");
                // The condition is back: any healthy stretch is over.
                info.healthy_since = None;
                if info.reason != current_reason || info.reason_since.is_none() {
                    info.reason_since = Some(now);
                }
                info.reason = current_reason.into();
                info.reset_at = agent
                    .and_then(|a| a.rate_limited_until)
                    .map(|t| t.to_string());
                // A healthy coordinator gets an immediate wait result first. If it
                // cannot act, or has not acknowledged within two minutes, escalate.
                let coordinator_unavailable = (parent.from.console && parent.initiator.is_none())
                    || exact_agent(&parent.from, agents).is_some_and(|a| reason(a).is_some());
                let acknowledged = parent
                    .updates
                    .iter()
                    .any(|u| u.at >= info.observed_at && addresses(&parent.from, &u.author));
                let overdue = now - info.observed_at >= time::Duration::minutes(2) && !acknowledged;
                let mut reask = false;
                // A managed item that ended without an answer no longer
                // holds this request when `system_asks` closed it (unless
                // as stale, and nobody is there yet to act), or when it was
                // another request's item that ended with that request.
                if info
                    .action_request_id
                    .as_ref()
                    .and_then(|id| snapshot.get(id))
                    .is_some_and(|action| {
                        action.status.is_terminal()
                            && action.reply.is_none()
                            && action
                                .system_ask
                                .as_ref()
                                .is_some_and(|state| match &state.closed {
                                    // Closed because the recipient was
                                    // established gone: asked again only
                                    // once it is live again and still
                                    // interrupted.
                                    Some(closed) if closed.subject_gone.is_some() => {
                                        exact_agent(&original.to, agents)
                                            .is_some_and(|a| a.state != AgentState::Stopped)
                                            || agents.iter().any(|a| {
                                                a.session_id == original.to.agent_session_id
                                                    && a.state != AgentState::Stopped
                                            })
                                    }
                                    Some(closed)
                                        if closed.reason
                                            == super::system_asks::SystemAskCloseReason::Stale =>
                                    {
                                        !super::system_asks::abandoned(
                                            super::system_asks::SystemAskKind::Recovery,
                                            original,
                                            agents,
                                        )
                                    }
                                    Some(_) => true,
                                    None => {
                                        action.parent_request_id.as_deref()
                                            != Some(original.id.as_str())
                                    }
                                })
                    })
                {
                    info.action_request_id = None;
                    // The person was already asked about this episode;
                    // the earlier grace and acknowledgments are spent.
                    reask = true;
                }
                if info.action_request_id.is_none() {
                    info.action_request_id = snapshot
                        .values()
                        .find(|r| {
                            r.needs_human_response()
                                && r.parent_request_id.as_deref() == Some(parent.id.as_str())
                        })
                        .map(|r| r.id.clone());
                }
                if info.action_request_id.is_none()
                    && (matches!(current_reason, "approval_required" | "input_required")
                        || coordinator_unavailable
                        || overdue
                        || reask)
                {
                    let key = (
                        subject_room(&parent.from.room),
                        parent.to.agent_session_id.clone(),
                        external,
                    );
                    if let Some(existing) = open_by_subject.get(&key) {
                        // Same recipient, same room: one item covers both.
                        info.action_request_id = Some(existing.clone());
                    } else if current_reason == "reply_overdue"
                        && overdue_cooldown::held(&parent.id, snapshot.values(), now)
                    {
                        // An active claimant that keeps stalling between
                        // bursts of work was asked about recently: the
                        // episode is still recorded, but no new item is
                        // minted until the bounded cooldown runs out.
                    } else {
                        let id = super::request_id_for(now, external);
                        info.action_request_id = Some(id.clone());
                        open_by_subject.insert(key, id.clone());
                        changed.push(recovery_action(&parent, id, now, current_reason));
                    }
                }
            } else if !parent.status.is_terminal()
                && agent.is_some_and(|a| matches!(a.state, AgentState::Working | AgentState::Idle))
                && parent
                    .interruption
                    .as_ref()
                    .is_some_and(|i| i.active && flapping(&i.reason))
            {
                // A flapping episode ends only after a healthy stretch.
                let info = parent.interruption.as_mut().expect("checked");
                let since = *info.healthy_since.get_or_insert(now);
                if now - since >= RECOVERED_AFTER {
                    info.active = false;
                    info.healthy_since = None;
                }
            } else if !parent.status.is_terminal()
                && parent
                    .interruption
                    .as_ref()
                    .is_some_and(|i| i.active && flapping(&i.reason) && i.healthy_since.is_some())
                && !agent.is_some_and(|a| matches!(a.state, AgentState::Working | AgentState::Idle))
            {
                // Not seen healthy in this pass (no exact recipient, or a
                // state that is neither healthy nor a known reason): the
                // stretch is broken, so the next healthy pass starts over.
                // The episode and its item stay.
                if let Some(info) = &mut parent.interruption {
                    info.healthy_since = None;
                }
            } else if parent.status.is_terminal()
                || agent.is_some_and(|a| matches!(a.state, AgentState::Working | AgentState::Idle))
                // The validated recipient of a still-pending address moved on.
                || self
                    .ready_pending_agent(&parent, agents)
                    .is_some_and(|a| matches!(a.state, AgentState::Working | AgentState::Idle))
                // Delivered at last, even to a still-pending address.
                || (parent
                    .interruption
                    .as_ref()
                    .is_some_and(|i| i.reason == "wake_undelivered")
                    && (parent.notified_at.is_some() || parent.claimed_at.is_some()))
                // The exact session is back, in whatever live state: one still
                // `Stopped` has a current reason and never gets here. It may
                // wait at a dialog for days, and "gone" is already untrue.
                || (agent.is_some()
                    && parent.interruption.as_ref().is_some_and(|i| {
                        matches!(i.reason.as_str(), "binding_unavailable" | "stopped")
                    }))
                // Claimed, rebound or otherwise moved on from the closed launch.
                || parent
                    .interruption
                    .as_ref()
                    .is_some_and(|i| {
                        i.reason == LAUNCH_CLOSED_AFTER_WAKE
                            || i.reason == RECIPIENT_WINDOW_UNCONFIRMED
                    })
            {
                if let Some(info) = &mut parent.interruption {
                    info.active = false;
                }
            }
            if let Some(info) = &mut parent.interruption {
                if let Some(action) = info
                    .action_request_id
                    .as_ref()
                    .and_then(|id| snapshot.get(id))
                {
                    info.decision.clone_from(&action.reply);
                    // An open managed item is kept by `system_asks::settle`
                    // below, across every request it covers. Once it has
                    // ended, its own request keeps its record current as
                    // for any other item.
                    let managed_open = action.system_ask.is_some() && !action.status.is_terminal();
                    let own = action.parent_request_id.as_deref() == Some(original.id.as_str());
                    if managed_open || (action.system_ask.is_some() && !own) {
                    } else if let Some(refreshed) =
                        refresh_recovery_action(action, info, now, &original.to.agent_session_id)
                    {
                        changed.push(refreshed);
                    }
                }
            }
            if parent != *original {
                changed.push(parent);
            }
        }
        drop(missing);
        let mut view = super::system_asks::View {
            base: &snapshot,
            overlay: changed
                .into_iter()
                .map(|request| (request.id.clone(), request))
                .collect(),
        };
        let settled = super::system_asks::settle(
            &mut view,
            agents,
            now,
            super::system_asks::Scope::Managed,
            super::system_asks::SystemAskCloser::Daemon,
            &std::collections::HashMap::new(),
        );
        let changed: Vec<_> = view.overlay.into_values().collect();
        drop(snapshot);
        if !changed.is_empty() {
            self.persist_requests(&changed)?;
            super::system_asks::log_settled(&settled, super::system_asks::SystemAskCloser::Daemon);
            let mut requests = self.requests.write().await;
            for request in changed {
                requests.insert(request.id.clone(), request);
            }
            drop(requests);
            self.publish_change();
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::collaboration::{CollaborationOptions, NewRequest};
    use crate::event::{AgentEvent, AgentId, RateLimitScope};
    use std::time::Duration;

    async fn actor(pane: &str, session: &str) -> (Participant, Agent) {
        let store = crate::state::Store::shared();
        store
            .apply(&AgentEvent::Started {
                id: AgentId {
                    kind: AgentKind::Codex,
                    session_id: session.into(),
                    surface: None,
                    pane: Some(pane.into()),
                    tmux_socket: Some("default".into()),
                    cwd: None,
                },
                at: OffsetDateTime::now_utc(),
            })
            .await;
        let mut agent = store.snapshot().await.remove(0);
        agent.state = AgentState::Working;
        let participant = serde_json::from_value(serde_json::json!({
            "launch_purpose":"worker", "agent_kind":"codex", "agent_session_id":session, "pane":pane, "socket":"default",
            "room":{"host":"tmux","socket":"default","window_id":"@1"}, "state":"working"
        }))
        .unwrap();
        (participant, agent)
    }

    /// Measured on jiun-mbp (2026-11-15..18): a capped recipient, resumed by
    /// the default `resume-after-limit` rule every ~20 minutes, worked for a
    /// moment and hit its limit again. Each blip ended the episode, closed
    /// the person's item and, two minutes later, opened a new one: 990 items
    /// for one session. The episode now survives the blip, so the person
    /// has one item for the whole capped stretch.
    #[tokio::test]
    async fn a_capped_recipient_resumed_for_a_moment_keeps_one_item() {
        let mailbox = CollaborationStore::in_memory(CollaborationOptions::default());
        let (sender, mut coordinator) = actor("%1", "sender").await;
        let (recipient, mut peer) = actor("%2", "peer").await;
        let request = mailbox
            .create(
                sender.clone(),
                recipient.clone(),
                NewRequest {
                    body: "work".into(),
                    ..NewRequest::default()
                },
            )
            .await
            .unwrap();
        mailbox.claim_for(&recipient).await.unwrap();
        // The coordinator cannot act, so the person is asked at once.
        coordinator.state = AgentState::Error;
        let mut items = std::collections::BTreeSet::new();
        for _cycle in 0..5 {
            peer.state = AgentState::Error;
            peer.rate_limit_scope = Some(RateLimitScope::FiveHour);
            mailbox
                .reconcile_peer_interruptions(&[coordinator.clone(), peer.clone()])
                .await
                .unwrap();
            for item in mailbox.pending_human_notifications().await {
                items.insert(item.id);
            }
            let (open, _) = mailbox.open_human_requests(10).await.unwrap();
            assert_eq!(open.len(), 1, "one open item at a time");
            // `continue`: a few seconds of work, then the limit again.
            peer.state = AgentState::Working;
            peer.rate_limit_scope = None;
            mailbox
                .reconcile_peer_interruptions(&[coordinator.clone(), peer.clone()])
                .await
                .unwrap();
            let (open, _) = mailbox.open_human_requests(10).await.unwrap();
            assert_eq!(open.len(), 1, "the blip does not close the item");
            assert!(mailbox
                .get_for(&sender, &request.id)
                .await
                .unwrap()
                .peer_interrupted());
        }
        let (open, _) = mailbox.open_human_requests(10).await.unwrap();
        assert_eq!(items.len(), 1, "one item across five cycles: {items:?}");
        assert_eq!(open[0].id, *items.iter().next().unwrap());
    }

    /// A healthy stretch must be continuous: a pass without the recipient
    /// (or in a state that is neither healthy nor a known reason) breaks it,
    /// and the next healthy pass starts a new ten minutes.
    #[tokio::test]
    async fn an_unknown_pass_breaks_the_healthy_stretch() {
        let mailbox = CollaborationStore::in_memory(CollaborationOptions::default());
        let (sender, mut coordinator) = actor("%1", "sender").await;
        let (recipient, mut peer) = actor("%2", "peer").await;
        let request = mailbox
            .create(
                sender.clone(),
                recipient.clone(),
                NewRequest {
                    body: "work".into(),
                    ..NewRequest::default()
                },
            )
            .await
            .unwrap();
        mailbox.claim_for(&recipient).await.unwrap();
        coordinator.state = AgentState::Error;
        peer.state = AgentState::Error;
        peer.rate_limit_scope = Some(RateLimitScope::FiveHour);
        mailbox
            .reconcile_peer_interruptions(&[coordinator.clone(), peer.clone()])
            .await
            .unwrap();
        peer.state = AgentState::Working;
        peer.rate_limit_scope = None;
        mailbox
            .reconcile_peer_interruptions(&[coordinator.clone(), peer.clone()])
            .await
            .unwrap();
        let age_stretch = || async {
            let mut aged = mailbox
                .requests
                .read()
                .await
                .get(&request.id)
                .cloned()
                .unwrap();
            if let Some(since) = aged.interruption.as_mut().unwrap().healthy_since.as_mut() {
                *since -= RECOVERED_AFTER;
            }
            mailbox.commit_request_rows(&[aged]).await.unwrap();
        };
        age_stretch().await;
        // The recipient is not seen in this pass.
        mailbox
            .reconcile_peer_interruptions(std::slice::from_ref(&coordinator))
            .await
            .unwrap();
        assert!(mailbox
            .get_for(&sender, &request.id)
            .await
            .unwrap()
            .peer_interrupted());
        // Back and healthy: a new stretch, not the old timer.
        mailbox
            .reconcile_peer_interruptions(&[coordinator.clone(), peer.clone()])
            .await
            .unwrap();
        assert!(
            mailbox
                .get_for(&sender, &request.id)
                .await
                .unwrap()
                .peer_interrupted(),
            "the old timer does not end the episode"
        );
        let (open, _) = mailbox.open_human_requests(10).await.unwrap();
        assert_eq!(open.len(), 1, "the item stays");
        age_stretch().await;
        mailbox
            .reconcile_peer_interruptions(&[coordinator, peer])
            .await
            .unwrap();
        assert!(!mailbox
            .get_for(&sender, &request.id)
            .await
            .unwrap()
            .peer_interrupted());
    }

    /// Other reasons end at once, as before: an answered approval prompt is
    /// over when the agent works again.
    #[tokio::test]
    async fn an_episode_that_does_not_flap_ends_when_the_recipient_works() {
        let mailbox = CollaborationStore::in_memory(CollaborationOptions::default());
        let (sender, coordinator) = actor("%1", "sender").await;
        let (recipient, mut peer) = actor("%2", "peer").await;
        let request = mailbox
            .create(
                sender.clone(),
                recipient.clone(),
                NewRequest {
                    body: "work".into(),
                    ..NewRequest::default()
                },
            )
            .await
            .unwrap();
        mailbox.claim_for(&recipient).await.unwrap();
        peer.state = AgentState::Stopped;
        mailbox
            .reconcile_peer_interruptions(&[coordinator.clone(), peer.clone()])
            .await
            .unwrap();
        assert!(mailbox
            .get_for(&sender, &request.id)
            .await
            .unwrap()
            .peer_interrupted());
        peer.state = AgentState::Working;
        mailbox
            .reconcile_peer_interruptions(&[coordinator, peer])
            .await
            .unwrap();
        assert!(!mailbox
            .get_for(&sender, &request.id)
            .await
            .unwrap()
            .peer_interrupted());
    }

    #[tokio::test]
    async fn a_managed_claude_permission_card_reads_as_an_approval_in_either_hook_order() {
        use crate::adapters::claude::{ClaudeAdapter, Event as ClaudeEvent, Input};
        use crate::adapters::hook::HookAdapter;
        use crate::decision_queue::{assemble_queue, PendingItem};
        use crate::event::NotificationLevel;
        use crate::provider_approval::{self, Choice};
        // On a Tend-launched Claude both PermissionRequest hooks run in
        // parallel: the deciding one (a card, and the row's OPEN_AGENT
        // notice) and init's notify-only one. Either may land last.
        for (n, notice_last) in [(0, true), (1, false)] {
            let store = crate::state::Store::default();
            let now = OffsetDateTime::now_utc();
            let id = AgentId {
                kind: AgentKind::ClaudeCode,
                session_id: format!("managed-permission-order-{n}"),
                surface: None,
                pane: Some(format!("%8{n}")),
                tmux_socket: None,
                cwd: None,
            };
            store
                .apply(&AgentEvent::Started {
                    id: id.clone(),
                    at: now,
                })
                .await;
            let (lease, answer) =
                provider_approval::register(id.clone(), "Bash".into(), "{}".into()).unwrap();
            let card = AgentEvent::NotificationFired {
                id: id.clone(),
                level: NotificationLevel::NeedsChoice,
                message: provider_approval::OPEN_AGENT.into(),
                at: now,
            };
            let input: Input = serde_json::from_value(serde_json::json!({
                "session_id": id.session_id, "tool_name": "Bash",
            }))
            .unwrap();
            let notice =
                ClaudeAdapter::normalize(ClaudeEvent::PermissionNotice, input, id.pane.clone());
            let (first, last) = if notice_last {
                (&card, &notice)
            } else {
                (&notice, &card)
            };
            store.apply(first).await;
            store.apply(last).await;

            let agents = store.snapshot().await;
            let agent = agents
                .iter()
                .find(|a| a.session_id == id.session_id)
                .unwrap();
            assert_eq!(agent.state, AgentState::WaitingChoice, "order {n}");
            assert_eq!(reason(agent), Some("approval_required"), "order {n}");
            let queue = assemble_queue(&[], &agents, Vec::new(), 10);
            assert!(
                queue.items.iter().any(|item| matches!(item,
                    PendingItem::AgentWaiting(entry) if entry.session_id == id.session_id)),
                "order {n}: the agent waits in the queue"
            );
            let cards = provider_approval::for_agent(agent);
            assert_eq!(cards.len(), 1, "order {n}: its card, once");

            // The person answers in Tend; Claude runs the tool.
            assert!(provider_approval::decide(
                lease.id(),
                &id.session_id,
                Choice::AllowOnce
            ));
            assert_eq!(answer.await.unwrap(), Choice::AllowOnce);
            drop(lease);
            store
                .apply(&AgentEvent::ToolCompleted {
                    id: id.clone(),
                    tool: "Bash".into(),
                    success: true,
                    at: now,
                })
                .await;
            let agents = store.snapshot().await;
            let agent = agents
                .iter()
                .find(|a| a.session_id == id.session_id)
                .unwrap();
            assert_ne!(agent.state, AgentState::WaitingChoice, "order {n}");
            assert_eq!(reason(agent), None, "order {n}");
            assert!(provider_approval::for_agent(agent).is_empty(), "order {n}");
            let queue = assemble_queue(&[], &agents, Vec::new(), 10);
            assert!(!queue.items.iter().any(|item| matches!(item,
                PendingItem::AgentWaiting(entry) if entry.session_id == id.session_id)));
        }
    }

    #[tokio::test]
    async fn an_open_question_holds_the_request_as_input_and_an_open_dialog_as_approval() {
        // A card that outlived its hook leaves OPEN_AGENT on the row (and
        // Claude's own dialog open): still an approval.
        let mut expired = actor("%9", "expired").await.1;
        expired.kind = AgentKind::ClaudeCode;
        expired.state = AgentState::WaitingChoice;
        expired.last_notification = Some(crate::provider_approval::OPEN_AGENT.into());
        assert_eq!(reason(&expired), Some("approval_required"));
        // A question Claude asks holds the request too, as input.
        expired.last_notification = Some("Claude asks: Which database?".into());
        assert_eq!(reason(&expired), Some("input_required"));
        expired.last_notification = Some("waiting on AskUserQuestion".into());
        assert_eq!(reason(&expired), Some("input_required"));
        expired.last_notification = Some("Claude asks: Which database?".into());
        // A rule written for what an agent reports never reads its words.
        assert_eq!(
            crate::automation::AutomationSubject::from_agent(&expired)
                .last_notification
                .as_deref(),
            Some("waiting on AskUserQuestion")
        );
    }

    #[tokio::test]
    async fn provider_approval_is_durable_and_resumes_the_same_request_without_a_resend() {
        let dir = tempfile::tempdir().unwrap();
        let options = CollaborationOptions {
            path: Some(dir.path().join("mailbox.json")),
            ..CollaborationOptions::default()
        };
        let mailbox = CollaborationStore::load(options.clone()).await.unwrap();
        let (sender, coordinator) = actor("%1", "sender").await;
        let (mut recipient, mut peer) = actor("%2", "peer").await;
        recipient.agent_kind = AgentKind::ClaudeCode;
        peer.kind = AgentKind::ClaudeCode;
        peer.last_notification = Some(format!(
            "{}Cross-session message requires approval",
            crate::adapters::claude::APPROVAL_NOTIFICATION_PREFIX
        ));
        let request = mailbox
            .create(
                sender.clone(),
                recipient.clone(),
                NewRequest {
                    body: "review only".into(),
                    ..NewRequest::default()
                },
            )
            .await
            .unwrap();
        peer.state = AgentState::WaitingChoice;
        mailbox
            .reconcile_peer_interruptions(&[coordinator.clone(), peer.clone()])
            .await
            .unwrap();
        let queued = mailbox.get_for(&sender, &request.id).await.unwrap();
        assert!(
            !queued.peer_interrupted(),
            "a startup choice before delivery is not a failed delivery"
        );
        mailbox.claim_by_id(&recipient, &request.id).await.unwrap();
        mailbox
            .reconcile_peer_interruptions(&[coordinator.clone(), peer.clone()])
            .await
            .unwrap();
        let held = mailbox
            .wait_for_terminal(&sender, &request.id, Duration::from_secs(1))
            .await
            .unwrap();
        assert_eq!(held.status, RequestStatus::Claimed);
        assert!(held.peer_interrupted());
        let info = held.interruption.as_ref().unwrap();
        assert_eq!(info.reason, "approval_required");
        let action_id = info
            .action_request_id
            .clone()
            .expect("approval must reach the operator immediately");
        let human = Participant::console(sender.room.clone());
        let action = mailbox.get_for(&human, &action_id).await.unwrap();
        assert!(action.needs_human_response());
        assert!(action.body.contains("do not resend"));
        drop(mailbox);
        let mailbox = CollaborationStore::load(options).await.unwrap();
        mailbox
            .reconcile_peer_interruptions(&[coordinator.clone(), peer.clone()])
            .await
            .unwrap();
        assert_eq!(
            mailbox
                .get_for(&sender, &request.id)
                .await
                .unwrap()
                .interruption
                .unwrap()
                .action_request_id
                .as_deref(),
            Some(action_id.as_str())
        );
        // Notifications persisted by older adapters used WaitingInput. They
        // must retain the same recovery item rather than silently lose a hold.
        peer.state = AgentState::WaitingInput;
        mailbox
            .reconcile_peer_interruptions(&[coordinator.clone(), peer.clone()])
            .await
            .unwrap();
        let legacy = mailbox.get_for(&sender, &request.id).await.unwrap();
        let interruption = legacy.interruption.as_ref().unwrap();
        assert_eq!(interruption.reason, "input_required");
        assert_eq!(
            interruption.action_request_id.as_deref(),
            Some(action_id.as_str())
        );
        peer.state = AgentState::Working;
        mailbox
            .reconcile_peer_interruptions(&[coordinator, peer])
            .await
            .unwrap();
        let resumed = mailbox.get_for(&sender, &request.id).await.unwrap();
        assert_eq!(resumed.id, request.id);
        assert_eq!(resumed.status, RequestStatus::Claimed);
        assert!(resumed.reply.is_none());
        assert!(!resumed.peer_interrupted());
        assert_eq!(
            mailbox.get_for(&human, &action_id).await.unwrap().status,
            RequestStatus::Cancelled
        );
    }

    // Keep the restart, authorization and recovery assertions on one episode.
    #[allow(clippy::too_many_lines)]
    #[tokio::test]
    async fn interrupted_wait_durable_action_decision_and_recovery() {
        let dir = tempfile::tempdir().unwrap();
        let options = CollaborationOptions {
            path: Some(dir.path().join("mailbox.json")),
            ..CollaborationOptions::default()
        };
        let mailbox = CollaborationStore::load(options.clone()).await.unwrap();
        let (sender, mut coordinator) = actor("%1", "sender").await;
        let (recipient, mut peer) = actor("%2", "peer").await;
        let request = mailbox
            .create(
                sender.clone(),
                recipient.clone(),
                NewRequest {
                    body: "review".into(),
                    ..NewRequest::default()
                },
            )
            .await
            .unwrap();
        mailbox.claim_for(&recipient).await.unwrap();
        peer.state = AgentState::Error;
        peer.rate_limit_scope = Some(RateLimitScope::FiveHour);
        mailbox
            .reconcile_peer_interruptions(&[coordinator.clone(), peer.clone()])
            .await
            .unwrap();
        let waiting = mailbox.wait_for_terminal(&sender, &request.id, Duration::from_secs(300));
        let interrupted = tokio::time::timeout(Duration::from_secs(1), waiting)
            .await
            .unwrap()
            .unwrap();
        assert!(interrupted.peer_interrupted());
        assert_eq!(interrupted.status, RequestStatus::Claimed);
        assert!(interrupted.reply.is_none());
        assert!(mailbox.pending_human_notifications().await.is_empty());
        coordinator.state = AgentState::Error;
        mailbox
            .reconcile_peer_interruptions(&[coordinator.clone(), peer.clone()])
            .await
            .unwrap();
        let action = mailbox.pending_human_notifications().await.remove(0);
        assert_eq!(action.from.agent_session_id, "tend:peer-recovery");
        assert_eq!(
            action.parent_request_id.as_deref(),
            Some(request.id.as_str())
        );
        assert_eq!(action.thread_id, request.thread_id);
        assert!(mailbox.get_for(&sender, &action.id).await.is_ok());
        let (unrelated, _) = actor("%9", "unrelated").await;
        assert!(mailbox.get_for(&unrelated, &action.id).await.is_err());
        assert!(!action.peer_interrupted());
        let restored = CollaborationStore::load(options).await.unwrap();
        restored
            .reconcile_peer_interruptions(&[coordinator.clone(), peer.clone()])
            .await
            .unwrap();
        assert_eq!(restored.pending_human_notifications().await.len(), 1);
        assert!(restored
            .reply(
                &recipient,
                &action.id,
                RequestStatus::Completed,
                "spoof".into(),
                vec![]
            )
            .await
            .is_err());
        restored
            .reply(
                &action.to,
                &action.id,
                RequestStatus::Completed,
                "Wait; do not reassign".into(),
                vec![],
            )
            .await
            .unwrap();
        let answer = restored
            .wait_for_terminal(&sender, &action.id, Duration::from_secs(1))
            .await
            .unwrap();
        assert_eq!(answer.reply.as_ref().unwrap().body, "Wait; do not reassign");
        restored
            .reconcile_peer_interruptions(&[coordinator.clone(), peer.clone()])
            .await
            .unwrap();
        let parent = restored.get_for(&sender, &request.id).await.unwrap();
        assert_eq!(
            parent.interruption.unwrap().decision.unwrap().body,
            "Wait; do not reassign"
        );
        assert_eq!(parent.status, RequestStatus::Claimed);
        // Working again after a rate limit: a capped agent resumed by
        // `continue` often hits the limit again within seconds, so the
        // episode holds until it has stayed healthy for RECOVERED_AFTER.
        peer.state = AgentState::Working;
        restored
            .reconcile_peer_interruptions(&[coordinator.clone(), peer.clone()])
            .await
            .unwrap();
        let held = restored.get_for(&sender, &request.id).await.unwrap();
        assert!(held.peer_interrupted(), "a healthy blip ends nothing");
        let mut aged = restored
            .requests
            .read()
            .await
            .get(&request.id)
            .cloned()
            .unwrap();
        let info = aged.interruption.as_mut().unwrap();
        *info.healthy_since.as_mut().unwrap() -= RECOVERED_AFTER;
        restored.commit_request_rows(&[aged]).await.unwrap();
        restored
            .reconcile_peer_interruptions(&[coordinator, peer])
            .await
            .unwrap();
        assert!(!restored
            .get_for(&sender, &request.id)
            .await
            .unwrap()
            .peer_interrupted());
        let archived_action = restored.get_for(&action.to, &action.id).await.unwrap();
        assert!(!archived_action.interruption.unwrap().active);
        assert!(archived_action.reply_read_at.is_some());
        assert!(restored.pending_reply_unnotified().await.is_empty());
        assert!(restored.pending_human_notifications().await.is_empty());
    }

    #[tokio::test]
    async fn fleet_initiator_gets_recovery_grace_without_gaining_authority() {
        let mailbox = CollaborationStore::in_memory(CollaborationOptions::default());
        let (initiator, _) = actor("%1", "controller-agent").await;
        let (recipient, mut peer) = actor("%2", "peer").await;
        let console = Participant::console(recipient.room.clone());
        let request = mailbox
            .create(
                console.clone(),
                recipient,
                NewRequest {
                    initiator: Some(Box::new(initiator.clone())),
                    body: "remote review".into(),
                    ..NewRequest::default()
                },
            )
            .await
            .unwrap();
        peer.state = AgentState::Error;
        mailbox
            .reconcile_peer_interruptions(&[peer.clone()])
            .await
            .unwrap();
        assert!(mailbox
            .get_for(&console, &request.id)
            .await
            .unwrap()
            .peer_interrupted());
        assert!(mailbox.pending_human_notifications().await.is_empty());
        assert!(mailbox
            .update_request(&initiator, &request.id, "spoof".into())
            .await
            .is_err());
        mailbox
            .requests
            .write()
            .await
            .get_mut(&request.id)
            .unwrap()
            .interruption
            .as_mut()
            .unwrap()
            .observed_at -= time::Duration::minutes(3);
        mailbox
            .update_request(&console, &request.id, "Controller handling recovery".into())
            .await
            .unwrap();
        mailbox.reconcile_peer_interruptions(&[peer]).await.unwrap();
        assert!(mailbox.pending_human_notifications().await.is_empty());
    }

    #[tokio::test]
    async fn terminal_interrupted_parent_still_closes_its_recovery_action() {
        let mailbox = CollaborationStore::in_memory(CollaborationOptions::default());
        let (sender, mut coordinator) = actor("%1", "sender").await;
        let (recipient, mut peer) = actor("%2", "peer").await;
        let request = mailbox
            .create(
                sender.clone(),
                recipient.clone(),
                NewRequest {
                    body: "finish during recovery".into(),
                    ..NewRequest::default()
                },
            )
            .await
            .unwrap();
        coordinator.state = AgentState::Stopped;
        peer.state = AgentState::Stopped;
        let agents = [coordinator, peer];
        mailbox.reconcile_peer_interruptions(&agents).await.unwrap();
        let parent = mailbox.peek_for(&sender, &request.id).await.unwrap();
        let action = parent.interruption.unwrap().action_request_id.unwrap();
        mailbox
            .reply(
                &recipient,
                &request.id,
                RequestStatus::Completed,
                "finished".into(),
                vec![],
            )
            .await
            .unwrap();
        mailbox.reconcile_peer_interruptions(&agents).await.unwrap();
        let rows = mailbox.requests.read().await;
        assert!(!rows[&request.id].interruption.as_ref().unwrap().active);
        assert_eq!(rows[&action].status, RequestStatus::Cancelled);
        drop(rows);
        let changes = mailbox.subscribe();
        mailbox.reconcile_peer_interruptions(&agents).await.unwrap();
        assert!(!changes.has_changed().unwrap());
    }

    #[tokio::test]
    async fn missing_delivered_binding_has_grace_and_never_reassigns_or_replays() {
        use crate::collaboration::WakeDeliveryState;
        let mailbox = CollaborationStore::in_memory(CollaborationOptions::default());
        let (sender, coordinator) = actor("%1", "sender").await;
        let (recipient, peer) = actor("%2", "peer").await;
        for (delivery, returned_state) in [
            (None, AgentState::WaitingInput),
            (Some(WakeDeliveryState::Prepared), AgentState::WaitingChoice),
            (Some(WakeDeliveryState::PromptWritten), AgentState::Starting),
        ] {
            let request = mailbox
                .create(
                    sender.clone(),
                    recipient.clone(),
                    NewRequest {
                        body: "already delivered work".into(),
                        ..Default::default()
                    },
                )
                .await
                .unwrap();
            mailbox.claim_by_id(&recipient, &request.id).await.unwrap();
            mailbox
                .requests
                .write()
                .await
                .get_mut(&request.id)
                .unwrap()
                .wake_delivery = delivery;
            let before = mailbox.peek_for(&sender, &request.id).await.unwrap();
            mailbox
                .reconcile_peer_interruptions(std::slice::from_ref(&coordinator))
                .await
                .unwrap();
            assert!(!mailbox
                .peek_for(&sender, &request.id)
                .await
                .unwrap()
                .peer_interrupted());
            *mailbox
                .missing_recipients
                .lock()
                .await
                .get_mut(&request.id)
                .unwrap() -= time::Duration::minutes(3);
            mailbox
                .reconcile_peer_interruptions(std::slice::from_ref(&coordinator))
                .await
                .unwrap();
            let uncertain = mailbox.peek_for(&sender, &request.id).await.unwrap();
            assert!(uncertain.peer_interrupted());
            assert_eq!(
                uncertain.interruption.as_ref().unwrap().reason,
                "binding_unavailable"
            );
            assert_eq!(uncertain.status, before.status);
            assert_eq!(uncertain.to, before.to);
            assert_eq!(uncertain.wake_delivery, delivery);
            assert_eq!(uncertain.reply, before.reply);
            assert!(
                mailbox.pending_human_notifications().await.is_empty(),
                "the coordinator receives the first recovery opportunity"
            );
            mailbox.missing_recipients.lock().await.remove(&request.id);
            // A persisted active uncertainty remains visible after tracker reset.
            mailbox
                .reconcile_peer_interruptions(std::slice::from_ref(&coordinator))
                .await
                .unwrap();
            assert!(mailbox
                .peek_for(&sender, &request.id)
                .await
                .unwrap()
                .peer_interrupted());
            let mut returned = peer.clone();
            returned.state = returned_state;
            mailbox
                .reconcile_peer_interruptions(&[coordinator.clone(), returned])
                .await
                .unwrap();
            assert!(!mailbox
                .peek_for(&sender, &request.id)
                .await
                .unwrap()
                .peer_interrupted());
            assert!(!mailbox
                .missing_recipients
                .lock()
                .await
                .contains_key(&request.id));
        }
    }

    /// A stopped recipient resumed straight into a dialog (or seen only then,
    /// after a daemon restart) is live: its undelivered request is no longer
    /// held as sent to a dead session. A missing row, or another session in
    /// its pane, is no such evidence.
    #[tokio::test]
    async fn a_stopped_episode_ends_when_its_exact_session_is_live_in_any_state() {
        for live in [
            AgentState::WaitingInput,
            AgentState::WaitingChoice,
            AgentState::Starting,
        ] {
            let mailbox = CollaborationStore::in_memory(CollaborationOptions::default());
            let (sender, mut coordinator) = actor("%1", "sender").await;
            let (recipient, mut peer) = actor("%2", "peer").await;
            let (_, mut stranger) = actor("%2", "stranger").await;
            stranger.state = live;
            let sent = mailbox
                .create(
                    sender,
                    recipient,
                    NewRequest {
                        body: "never delivered".into(),
                        ..NewRequest::default()
                    },
                )
                .await
                .unwrap();
            // The coordinator cannot act, so the person is asked at once.
            coordinator.state = AgentState::Stopped;
            peer.state = AgentState::Stopped;
            let stopped = [coordinator.clone(), peer.clone()];
            mailbox
                .reconcile_peer_interruptions(&stopped)
                .await
                .unwrap();
            let item = mailbox.pending_human_notifications().await.remove(0);

            for agents in [
                vec![coordinator.clone()],
                vec![coordinator.clone(), stranger],
            ] {
                mailbox.reconcile_peer_interruptions(&agents).await.unwrap();
                let rows = mailbox.requests.read().await;
                assert!(rows[&sent.id].peer_interrupted(), "{live}: not back");
                assert!(rows[&item.id].needs_human_response(), "{live}");
            }

            peer.state = live;
            let returned = [coordinator, peer];
            mailbox
                .reconcile_peer_interruptions(&returned)
                .await
                .unwrap();
            {
                let rows = mailbox.requests.read().await;
                let parent = &rows[&sent.id];
                assert!(!parent.peer_interrupted(), "{live}: its session is back");
                assert_eq!(parent.status, RequestStatus::Queued, "{live}");
                assert_eq!(parent.to, sent.to, "{live}: not rebound");
                assert!(parent.notified_at.is_none(), "{live}: nothing was sent");
                assert!(parent.wake_delivery.is_none(), "{live}");
                let closed = &rows[&item.id];
                assert_eq!(closed.status, RequestStatus::Cancelled, "{live}");
                assert!(closed.reply.is_none(), "{live}: not an answer");
            }
            let changes = mailbox.subscribe();
            mailbox
                .reconcile_peer_interruptions(&returned)
                .await
                .unwrap();
            assert!(!changes.has_changed().unwrap(), "{live}: settled");

            // Stopped again: a new episode asks once, not once per pass.
            for _pass in 0..2 {
                mailbox
                    .reconcile_peer_interruptions(&stopped)
                    .await
                    .unwrap();
            }
            let open = mailbox.pending_human_notifications().await;
            assert_eq!(open.len(), 1, "{live}");
            assert_ne!(open[0].id, item.id, "{live}");
        }
    }

    #[tokio::test]
    async fn notified_unclaimed_binding_is_uncertain_and_return_cancels_recovery_action() {
        let mailbox = CollaborationStore::in_memory(CollaborationOptions::default());
        let (sender, coordinator) = actor("%1", "sender").await;
        let (recipient, mut peer) = actor("%2", "peer").await;
        let request = mailbox
            .create(
                sender.clone(),
                recipient,
                NewRequest {
                    body: "inbox notification delivered".into(),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        mailbox.mark_notified(&request.id).await.unwrap();
        mailbox
            .reconcile_peer_interruptions(std::slice::from_ref(&coordinator))
            .await
            .unwrap();
        *mailbox
            .missing_recipients
            .lock()
            .await
            .get_mut(&request.id)
            .unwrap() -= time::Duration::minutes(3);
        mailbox
            .reconcile_peer_interruptions(std::slice::from_ref(&coordinator))
            .await
            .unwrap();
        let uncertain = mailbox.peek_for(&sender, &request.id).await.unwrap();
        assert!(uncertain.peer_interrupted());
        assert_eq!(uncertain.status, RequestStatus::Queued);
        mailbox
            .requests
            .write()
            .await
            .get_mut(&request.id)
            .unwrap()
            .interruption
            .as_mut()
            .unwrap()
            .observed_at -= time::Duration::minutes(3);
        mailbox
            .reconcile_peer_interruptions(std::slice::from_ref(&coordinator))
            .await
            .unwrap();
        let action = mailbox.pending_human_notifications().await.remove(0);
        assert!(action.body.contains("process exit is not established"));
        peer.state = AgentState::Stopped;
        mailbox
            .reconcile_peer_interruptions(&[coordinator.clone(), peer.clone()])
            .await
            .unwrap();
        let current_action = mailbox.peek_for(&sender, &action.id).await.unwrap();
        assert!(current_action.body.contains("(stopped)"));
        assert!(!current_action
            .body
            .contains("cannot verify the recipient binding"));
        peer.state = AgentState::Working;
        mailbox
            .reconcile_peer_interruptions(&[coordinator, peer])
            .await
            .unwrap();
        assert!(!mailbox
            .peek_for(&sender, &request.id)
            .await
            .unwrap()
            .peer_interrupted());
        assert_eq!(
            mailbox.peek_for(&sender, &action.id).await.unwrap().status,
            RequestStatus::Cancelled
        );
        assert!(mailbox.pending_human_notifications().await.is_empty());
    }

    #[tokio::test]
    async fn missing_queued_and_pending_recipients_are_not_interrupted() {
        let mailbox = CollaborationStore::in_memory(CollaborationOptions::default());
        let (sender, coordinator) = actor("%1", "sender").await;
        let (recipient, _) = actor("%2", "peer").await;
        let queued = mailbox
            .create(
                sender.clone(),
                recipient.clone(),
                NewRequest {
                    body: "not yet delivered".into(),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        mailbox
            .reconcile_peer_interruptions(std::slice::from_ref(&coordinator))
            .await
            .unwrap();
        assert!(mailbox.missing_recipients.lock().await.is_empty());
        assert!(!mailbox
            .peek_for(&sender, &queued.id)
            .await
            .unwrap()
            .peer_interrupted());
        let mut pending = recipient;
        pending.agent_session_id =
            format!("{}default:%2", crate::collaboration::PENDING_SESSION_PREFIX);
        let request = mailbox
            .create(
                sender.clone(),
                pending,
                NewRequest {
                    body: "pending agent startup".into(),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        mailbox
            .requests
            .write()
            .await
            .get_mut(&request.id)
            .unwrap()
            .wake_delivery = Some(crate::collaboration::WakeDeliveryState::Prepared);
        mailbox
            .reconcile_peer_interruptions(&[coordinator])
            .await
            .unwrap();
        assert!(mailbox.missing_recipients.lock().await.is_empty());
        assert!(!mailbox
            .peek_for(&sender, &request.id)
            .await
            .unwrap()
            .peer_interrupted());
    }

    #[tokio::test]
    async fn expired_unanswered_recovery_is_restored_once_but_cancellation_and_completion_stay_final(
    ) {
        let mailbox = CollaborationStore::in_memory(CollaborationOptions::default());
        let (sender, mut coordinator) = actor("%1", "sender").await;
        let (recipient, mut peer) = actor("%2", "peer").await;
        let request = mailbox
            .create(
                sender.clone(),
                recipient.clone(),
                NewRequest {
                    body: "review".into(),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        coordinator.state = AgentState::Stopped;
        peer.state = AgentState::Stopped;
        let agents = [coordinator, peer];
        mailbox.reconcile_peer_interruptions(&agents).await.unwrap();
        let action = mailbox.pending_human_notifications().await.remove(0);
        {
            let mut rows = mailbox.requests.write().await;
            let expired = rows.get_mut(&action.id).unwrap();
            expired.status = RequestStatus::Expired;
            expired.notified_at = Some(OffsetDateTime::now_utc());
        }
        mailbox.reconcile_peer_interruptions(&agents).await.unwrap();
        let restored = mailbox.peek_for(&sender, &action.id).await.unwrap();
        assert_eq!(restored.status, RequestStatus::Queued);
        assert!(restored.notified_at.is_none());
        assert_eq!(mailbox.requests.read().await.len(), 2);
        let changes = mailbox.subscribe();
        mailbox.reconcile_peer_interruptions(&agents).await.unwrap();
        assert!(
            !changes.has_changed().unwrap(),
            "restoration must not repeat"
        );
        mailbox
            .requests
            .write()
            .await
            .get_mut(&action.id)
            .unwrap()
            .status = RequestStatus::Cancelled;
        mailbox.reconcile_peer_interruptions(&agents).await.unwrap();
        assert_eq!(
            mailbox.peek_for(&sender, &action.id).await.unwrap().status,
            RequestStatus::Cancelled
        );
        mailbox
            .requests
            .write()
            .await
            .get_mut(&action.id)
            .unwrap()
            .status = RequestStatus::Expired;
        mailbox
            .reply(
                &recipient,
                &request.id,
                RequestStatus::Completed,
                "done".into(),
                vec![],
            )
            .await
            .unwrap();
        mailbox.reconcile_peer_interruptions(&agents).await.unwrap();
        assert_eq!(
            mailbox.peek_for(&sender, &action.id).await.unwrap().status,
            RequestStatus::Expired
        );
    }

    #[tokio::test]
    async fn grace_ack_identity_and_obsolete_action() {
        let mailbox = CollaborationStore::in_memory(CollaborationOptions::default());
        let (sender, coordinator) = actor("%1", "sender").await;
        let (recipient, mut peer) = actor("%2", "peer").await;
        let request = mailbox
            .create(
                sender.clone(),
                recipient,
                NewRequest {
                    body: "task".into(),
                    ..NewRequest::default()
                },
            )
            .await
            .unwrap();
        peer.state = AgentState::Stopped;
        let mut reused = peer.clone();
        reused.session_id = "another-session".into();
        mailbox
            .reconcile_peer_interruptions(&[coordinator.clone(), reused])
            .await
            .unwrap();
        assert!(!mailbox
            .get_for(&sender, &request.id)
            .await
            .unwrap()
            .peer_interrupted());
        mailbox
            .reconcile_peer_interruptions(&[coordinator.clone(), peer.clone()])
            .await
            .unwrap();
        mailbox
            .requests
            .write()
            .await
            .get_mut(&request.id)
            .unwrap()
            .interruption
            .as_mut()
            .unwrap()
            .observed_at -= time::Duration::minutes(3);
        mailbox
            .update_request(&sender, &request.id, "Handling recovery".into())
            .await
            .unwrap();
        mailbox
            .reconcile_peer_interruptions(&[coordinator.clone(), peer.clone()])
            .await
            .unwrap();
        assert!(mailbox.pending_human_notifications().await.is_empty());
        mailbox
            .requests
            .write()
            .await
            .get_mut(&request.id)
            .unwrap()
            .updates
            .clear();
        mailbox
            .reconcile_peer_interruptions(&[coordinator.clone(), peer.clone()])
            .await
            .unwrap();
        assert_eq!(mailbox.pending_human_notifications().await.len(), 1);
        peer.state = AgentState::Working;
        mailbox
            .reconcile_peer_interruptions(&[coordinator, peer])
            .await
            .unwrap();
        assert!(mailbox.pending_human_notifications().await.is_empty());
    }
    #[tokio::test]
    async fn recovery_follows_real_session_moves_but_not_cross_socket_synthetic_ids() {
        let (participant, mut agent) = actor("%1", "real-session").await;
        agent.pane = Some("%9".into());
        assert!(exact_agent(&participant, std::slice::from_ref(&agent)).is_some());
        let mut synthetic = participant;
        synthetic.agent_session_id = format!("{}%1", crate::state::SYNTHETIC_SESSION_PREFIX);
        agent.session_id = synthetic.agent_session_id.clone();
        agent.pane = Some("%1".into());
        agent.tmux_socket = Some("other-server".into());
        assert!(exact_agent(&synthetic, &[agent]).is_none());
    }

    async fn age_reminders(mailbox: &CollaborationStore, by: time::Duration) {
        let mut requests = mailbox.requests.write().await;
        for request in requests.values_mut() {
            if let Some(offer) = request.turn_offer.as_mut() {
                offer.last_reply_reminder_at = offer.last_reply_reminder_at.map(|at| at - by);
                offer.unanswered_stop_at = offer.unanswered_stop_at.map(|at| at - by);
            }
        }
    }

    #[tokio::test]
    async fn a_recipient_that_reported_progress_is_not_overdue() {
        use crate::collaboration::turn_offer::{TurnBoundaryEvent, OFFER_BACKOFF, PROGRESS_QUIET};
        let mailbox = CollaborationStore::in_memory(CollaborationOptions::default());
        let (sender, coordinator) = actor("%1", "sender").await;
        let (recipient, mut peer) = actor("%2", "peer").await;
        let request = mailbox
            .create(
                sender.clone(),
                recipient.clone(),
                NewRequest {
                    body: "long review".into(),
                    ..NewRequest::default()
                },
            )
            .await
            .unwrap();
        mailbox.claim_by_id(&recipient, &request.id).await.unwrap();
        peer.state = AgentState::Idle;
        let reminders = mailbox
            .offer_turn_boundary(&recipient, TurnBoundaryEvent::Stop, None, None)
            .await
            .unwrap();
        assert_eq!(reminders.len(), 1);
        mailbox
            .update_request(&recipient, &request.id, "halfway, still going".into())
            .await
            .unwrap();
        age_reminders(&mailbox, OFFER_BACKOFF).await;
        let agents = [coordinator.clone(), peer.clone()];
        mailbox.reconcile_peer_interruptions(&agents).await.unwrap();
        assert!(
            !mailbox
                .get_for(&sender, &request.id)
                .await
                .unwrap()
                .peer_interrupted(),
            "a fresh progress update is not a stall"
        );
        {
            let mut requests = mailbox.requests.write().await;
            for update in &mut requests.get_mut(&request.id).unwrap().updates {
                update.at -= PROGRESS_QUIET;
            }
        }
        mailbox.reconcile_peer_interruptions(&agents).await.unwrap();
        let held = mailbox.get_for(&sender, &request.id).await.unwrap();
        assert_eq!(held.interruption.as_ref().unwrap().reason, "reply_overdue");
    }

    #[tokio::test]
    async fn a_recipient_that_reports_progress_then_goes_quiet_is_still_overdue() {
        use crate::collaboration::turn_offer::{TurnBoundaryEvent, OFFER_BACKOFF, PROGRESS_QUIET};
        let mailbox = CollaborationStore::in_memory(CollaborationOptions::default());
        let (sender, coordinator) = actor("%1", "sender").await;
        let (recipient, mut peer) = actor("%2", "peer").await;
        let request = mailbox
            .create(
                sender.clone(),
                recipient.clone(),
                NewRequest {
                    body: "long review".into(),
                    ..NewRequest::default()
                },
            )
            .await
            .unwrap();
        mailbox.claim_by_id(&recipient, &request.id).await.unwrap();
        // Progress before the first Stop: that Stop is never reminded, and
        // the claimant then stays Idle with no further Stop.
        mailbox
            .update_request(&recipient, &request.id, "on it".into())
            .await
            .unwrap();
        peer.state = AgentState::Idle;
        assert!(mailbox
            .offer_turn_boundary(&recipient, TurnBoundaryEvent::Stop, None, None)
            .await
            .unwrap()
            .is_empty());
        age_reminders(&mailbox, OFFER_BACKOFF).await;
        let agents = [coordinator.clone(), peer.clone()];
        mailbox.reconcile_peer_interruptions(&agents).await.unwrap();
        assert!(!mailbox
            .get_for(&sender, &request.id)
            .await
            .unwrap()
            .peer_interrupted());
        {
            let mut requests = mailbox.requests.write().await;
            for update in &mut requests.get_mut(&request.id).unwrap().updates {
                update.at -= PROGRESS_QUIET;
            }
        }
        mailbox.reconcile_peer_interruptions(&agents).await.unwrap();
        let held = mailbox.get_for(&sender, &request.id).await.unwrap();
        assert_eq!(
            held.interruption.as_ref().map(|i| i.reason.as_str()),
            Some("reply_overdue"),
            "a claim must not be silently abandoned after the quiet window"
        );
    }

    #[tokio::test]
    async fn a_reminded_recipient_that_stays_idle_without_replying_is_interrupted() {
        use crate::collaboration::turn_offer::{TurnBoundaryEvent, OFFER_BACKOFF};
        let mailbox = CollaborationStore::in_memory(CollaborationOptions::default());
        let (sender, coordinator) = actor("%1", "sender").await;
        let (recipient, mut peer) = actor("%2", "peer").await;
        let request = mailbox
            .create(
                sender.clone(),
                recipient.clone(),
                NewRequest {
                    body: "review".into(),
                    ..NewRequest::default()
                },
            )
            .await
            .unwrap();
        mailbox.claim_by_id(&recipient, &request.id).await.unwrap();
        peer.state = AgentState::Idle;
        // Idle without a reminder yet: not ours to judge (no Stop hook seen).
        mailbox
            .reconcile_peer_interruptions(&[coordinator.clone(), peer.clone()])
            .await
            .unwrap();
        assert!(!mailbox
            .get_for(&sender, &request.id)
            .await
            .unwrap()
            .peer_interrupted());
        let reminders = mailbox
            .offer_turn_boundary(&recipient, TurnBoundaryEvent::Stop, None, None)
            .await
            .unwrap();
        assert_eq!(reminders.len(), 1);
        // The reminder gets a full backoff to produce a reply.
        mailbox
            .reconcile_peer_interruptions(&[coordinator.clone(), peer.clone()])
            .await
            .unwrap();
        assert!(!mailbox
            .get_for(&sender, &request.id)
            .await
            .unwrap()
            .peer_interrupted());
        age_reminders(&mailbox, OFFER_BACKOFF).await;
        mailbox
            .reconcile_peer_interruptions(&[coordinator.clone(), peer.clone()])
            .await
            .unwrap();
        let held = mailbox.get_for(&sender, &request.id).await.unwrap();
        assert!(held.peer_interrupted(), "the silent stall now has an owner");
        assert_eq!(held.status, RequestStatus::Claimed);
        assert_eq!(held.interruption.as_ref().unwrap().reason, "reply_overdue");
        // The healthy sender sees it first; the human item follows the grace.
        assert!(mailbox.pending_human_notifications().await.is_empty());
        {
            let mut requests = mailbox.requests.write().await;
            let row = requests.get_mut(&request.id).unwrap();
            let info = row.interruption.as_mut().unwrap();
            info.observed_at -= time::Duration::minutes(2);
        }
        mailbox
            .reconcile_peer_interruptions(&[coordinator.clone(), peer.clone()])
            .await
            .unwrap();
        let action = mailbox.pending_human_notifications().await.remove(0);
        assert!(action.body.contains("was reminded to reply"));
        // The recipient resumes: the hold and its human item clear.
        peer.state = AgentState::Working;
        mailbox
            .reconcile_peer_interruptions(&[coordinator.clone(), peer.clone()])
            .await
            .unwrap();
        assert!(!mailbox
            .get_for(&sender, &request.id)
            .await
            .unwrap()
            .peer_interrupted());
        assert!(mailbox.pending_human_notifications().await.is_empty());
        // Idle again without a new Stop (e.g. inferred by a timeout): the old
        // episode's evidence is gone, so nothing re-raises.
        peer.state = AgentState::Idle;
        age_reminders(&mailbox, OFFER_BACKOFF).await;
        mailbox
            .reconcile_peer_interruptions(&[coordinator.clone(), peer.clone()])
            .await
            .unwrap();
        assert!(!mailbox
            .get_for(&sender, &request.id)
            .await
            .unwrap()
            .peer_interrupted());
        // A new Stop without a reply is a new episode and is judged again.
        mailbox
            .offer_turn_boundary(&recipient, TurnBoundaryEvent::Stop, None, None)
            .await
            .unwrap();
        age_reminders(&mailbox, OFFER_BACKOFF).await;
        mailbox
            .reconcile_peer_interruptions(&[coordinator.clone(), peer.clone()])
            .await
            .unwrap();
        assert!(mailbox
            .get_for(&sender, &request.id)
            .await
            .unwrap()
            .peer_interrupted());
    }

    #[tokio::test]
    async fn waiting_on_a_child_reply_or_its_wake_is_not_overdue() {
        use crate::collaboration::turn_offer::{TurnBoundaryEvent, OFFER_BACKOFF};
        let mailbox = CollaborationStore::in_memory(CollaborationOptions::default());
        let (sender, coordinator) = actor("%1", "sender").await;
        let (recipient, mut peer) = actor("%2", "peer").await;
        let (child_peer, _) = actor("%3", "child").await;
        let request = mailbox
            .create(
                sender.clone(),
                recipient.clone(),
                NewRequest {
                    body: "review".into(),
                    ..NewRequest::default()
                },
            )
            .await
            .unwrap();
        mailbox.claim_by_id(&recipient, &request.id).await.unwrap();
        // Reminded at a Stop, then (without any observed Working) it
        // delegates and ends its turn to wait for the child.
        mailbox
            .offer_turn_boundary(&recipient, TurnBoundaryEvent::Stop, None, None)
            .await
            .unwrap();
        let child = mailbox
            .create(
                recipient.clone(),
                child_peer.clone(),
                NewRequest {
                    body: "sub-review".into(),
                    ..NewRequest::default()
                },
            )
            .await
            .unwrap();
        assert!(mailbox
            .offer_turn_boundary(&recipient, TurnBoundaryEvent::Stop, None, None)
            .await
            .unwrap()
            .is_empty());
        age_reminders(&mailbox, OFFER_BACKOFF).await;
        peer.state = AgentState::Idle;
        let agents = [coordinator.clone(), peer.clone()];
        mailbox.reconcile_peer_interruptions(&agents).await.unwrap();
        assert!(!mailbox
            .get_for(&sender, &request.id)
            .await
            .unwrap()
            .peer_interrupted());
        // The child replies; its wake to the recipient is still owed.
        mailbox.claim_by_id(&child_peer, &child.id).await.unwrap();
        mailbox
            .reply(
                &child_peer,
                &child.id,
                RequestStatus::Completed,
                "ok".into(),
                vec![],
            )
            .await
            .unwrap();
        mailbox.reconcile_peer_interruptions(&agents).await.unwrap();
        assert!(
            !mailbox
                .get_for(&sender, &request.id)
                .await
                .unwrap()
                .peer_interrupted(),
            "an undelivered reply wake is still a wait, not a stall"
        );
        // The wake lands as a new prompt: the old Stop no longer counts.
        mailbox
            .requests
            .write()
            .await
            .get_mut(&child.id)
            .unwrap()
            .mark_reply_read(OffsetDateTime::now_utc());
        peer.last_prompt_at = Some(OffsetDateTime::now_utc());
        mailbox
            .reconcile_peer_interruptions(&[coordinator, peer])
            .await
            .unwrap();
        assert!(!mailbox
            .get_for(&sender, &request.id)
            .await
            .unwrap()
            .peer_interrupted());
    }

    /// Recovery items this store minted for `parent`, oldest first.
    async fn overdue_items(
        mailbox: &CollaborationStore,
        parent: &str,
    ) -> Vec<CollaborationRequest> {
        let mut items: Vec<_> = mailbox
            .requests
            .read()
            .await
            .values()
            .filter(|r| {
                r.from.agent_session_id == "tend:peer-recovery"
                    && r.parent_request_id.as_deref() == Some(parent)
            })
            .cloned()
            .collect();
        items.sort_by_key(|r| r.created_at);
        items
    }

    async fn age_items(mailbox: &CollaborationStore, parent: &str, by: time::Duration) {
        let mut requests = mailbox.requests.write().await;
        for r in requests.values_mut() {
            if r.parent_request_id.as_deref() == Some(parent)
                && r.from.agent_session_id == "tend:peer-recovery"
            {
                r.created_at -= by;
            }
        }
    }

    /// One idle stall of an otherwise active claimant: reminded at a Stop,
    /// idle past the backoff and the coordinator's grace, then it resumes.
    /// Returns whether the stall was recorded as an episode.
    async fn stall(
        mailbox: &CollaborationStore,
        sender: &Participant,
        recipient: &Participant,
        request: &str,
        coordinator: &Agent,
        peer: &mut Agent,
    ) -> bool {
        use crate::collaboration::turn_offer::{TurnBoundaryEvent, OFFER_BACKOFF};
        peer.state = AgentState::Idle;
        mailbox
            .offer_turn_boundary(recipient, TurnBoundaryEvent::Stop, None, None)
            .await
            .unwrap();
        age_reminders(mailbox, OFFER_BACKOFF).await;
        mailbox
            .reconcile_peer_interruptions(&[coordinator.clone(), peer.clone()])
            .await
            .unwrap();
        let interrupted = mailbox
            .get_for(sender, request)
            .await
            .unwrap()
            .peer_interrupted();
        {
            let mut requests = mailbox.requests.write().await;
            if let Some(info) = requests.get_mut(request).unwrap().interruption.as_mut() {
                info.observed_at -= time::Duration::minutes(2);
            }
        }
        mailbox
            .reconcile_peer_interruptions(&[coordinator.clone(), peer.clone()])
            .await
            .unwrap();
        // A burst of real work.
        peer.state = AgentState::Working;
        peer.state_entered_at = OffsetDateTime::now_utc();
        mailbox
            .reconcile_peer_interruptions(&[coordinator.clone(), peer.clone()])
            .await
            .unwrap();
        assert!(!mailbox
            .get_for(sender, request)
            .await
            .unwrap()
            .peer_interrupted());
        assert!(
            mailbox.pending_human_notifications().await.is_empty(),
            "work clears the hold and its item"
        );
        interrupted
    }

    /// Measured: 11 `reply_overdue` items created and cancelled over ~12h
    /// for one active claimed task. Each stall is still an episode (the
    /// sender's wait sees it), but only the first raises an item until the
    /// bounded cooldown runs out; then the next stall is raised again.
    #[tokio::test]
    async fn an_active_claimant_stalling_repeatedly_gets_one_item_per_cooldown() {
        let mailbox = CollaborationStore::in_memory(CollaborationOptions::default());
        let (sender, coordinator) = actor("%1", "sender").await;
        let (recipient, mut peer) = actor("%2", "peer").await;
        let request = mailbox
            .create(
                sender.clone(),
                recipient.clone(),
                NewRequest {
                    body: "long task".into(),
                    ..NewRequest::default()
                },
            )
            .await
            .unwrap();
        mailbox.claim_by_id(&recipient, &request.id).await.unwrap();
        for cycle in 0..11 {
            assert!(
                stall(
                    &mailbox,
                    &sender,
                    &recipient,
                    &request.id,
                    &coordinator,
                    &mut peer
                )
                .await,
                "stall {cycle} is still recorded"
            );
        }
        let items = overdue_items(&mailbox, &request.id).await;
        assert_eq!(items.len(), 1, "one item across 11 stalls");
        let first_created = items[0].created_at;
        assert!(items[0].status.is_terminal());

        // Re-escalation: the first cooldown runs out.
        age_items(&mailbox, &request.id, overdue_cooldown::COOLDOWN_FIRST).await;
        stall(
            &mailbox,
            &sender,
            &recipient,
            &request.id,
            &coordinator,
            &mut peer,
        )
        .await;
        let items = overdue_items(&mailbox, &request.id).await;
        assert_eq!(items.len(), 2, "raised again after the cooldown");
        assert_eq!(
            items[0].created_at,
            first_created - overdue_cooldown::COOLDOWN_FIRST,
            "earlier items' timestamps are only read"
        );
        // The second hold is longer: one first-cooldown is not enough.
        age_items(&mailbox, &request.id, overdue_cooldown::COOLDOWN_FIRST).await;
        stall(
            &mailbox,
            &sender,
            &recipient,
            &request.id,
            &coordinator,
            &mut peer,
        )
        .await;
        assert_eq!(overdue_items(&mailbox, &request.id).await.len(), 2);
        age_items(&mailbox, &request.id, overdue_cooldown::COOLDOWN_FIRST).await;
        stall(
            &mailbox,
            &sender,
            &recipient,
            &request.id,
            &coordinator,
            &mut peer,
        )
        .await;
        assert_eq!(overdue_items(&mailbox, &request.id).await.len(), 3);
    }

    /// While a `reply_overdue` item is held back, progress still ends the
    /// episode, and a distinct reason is raised at once.
    #[tokio::test]
    async fn a_held_overdue_stall_honors_progress_and_never_hides_other_reasons() {
        use crate::collaboration::turn_offer::{TurnBoundaryEvent, OFFER_BACKOFF};
        let mailbox = CollaborationStore::in_memory(CollaborationOptions::default());
        let (sender, coordinator) = actor("%1", "sender").await;
        let (recipient, mut peer) = actor("%2", "peer").await;
        let request = mailbox
            .create(
                sender.clone(),
                recipient.clone(),
                NewRequest {
                    body: "long task".into(),
                    ..NewRequest::default()
                },
            )
            .await
            .unwrap();
        mailbox.claim_by_id(&recipient, &request.id).await.unwrap();
        stall(
            &mailbox,
            &sender,
            &recipient,
            &request.id,
            &coordinator,
            &mut peer,
        )
        .await;
        assert_eq!(overdue_items(&mailbox, &request.id).await.len(), 1);

        // A second stall, past its grace: held, no item.
        peer.state = AgentState::Idle;
        mailbox
            .offer_turn_boundary(&recipient, TurnBoundaryEvent::Stop, None, None)
            .await
            .unwrap();
        age_reminders(&mailbox, OFFER_BACKOFF).await;
        let agents = [coordinator.clone(), peer.clone()];
        mailbox.reconcile_peer_interruptions(&agents).await.unwrap();
        let observed = {
            let mut requests = mailbox.requests.write().await;
            let info = requests
                .get_mut(&request.id)
                .unwrap()
                .interruption
                .as_mut()
                .unwrap();
            info.observed_at -= time::Duration::minutes(2);
            info.observed_at
        };
        mailbox.reconcile_peer_interruptions(&agents).await.unwrap();
        let held = mailbox.get_for(&sender, &request.id).await.unwrap();
        assert!(held.peer_interrupted());
        let info = held.interruption.as_ref().unwrap();
        assert_eq!(info.reason, "reply_overdue");
        assert_eq!(info.observed_at, observed, "the episode start is kept");
        assert!(info.action_request_id.is_none());
        assert!(mailbox.pending_human_notifications().await.is_empty());

        // Progress ends the held episode.
        mailbox
            .update_request(&recipient, &request.id, "still going".into())
            .await
            .unwrap();
        mailbox.reconcile_peer_interruptions(&agents).await.unwrap();
        assert!(!mailbox
            .get_for(&sender, &request.id)
            .await
            .unwrap()
            .peer_interrupted());

        // A distinct reason inside the cooldown is raised as before.
        peer.state = AgentState::Error;
        mailbox
            .reconcile_peer_interruptions(&[coordinator.clone(), peer.clone()])
            .await
            .unwrap();
        {
            let mut requests = mailbox.requests.write().await;
            let info = requests
                .get_mut(&request.id)
                .unwrap()
                .interruption
                .as_mut()
                .unwrap();
            info.observed_at -= time::Duration::minutes(2);
        }
        mailbox
            .reconcile_peer_interruptions(&[coordinator.clone(), peer.clone()])
            .await
            .unwrap();
        let items = overdue_items(&mailbox, &request.id).await;
        assert_eq!(items.len(), 2, "the error episode gets its own item");
        assert!(items[1].body.contains("(error)"), "{}", items[1].body);
        assert!(!items[1].status.is_terminal());
    }

    /// An item stamped in the future (the clock stepped back) holds nothing.
    #[tokio::test]
    async fn a_future_item_does_not_hold_back_a_new_one() {
        let mailbox = CollaborationStore::in_memory(CollaborationOptions::default());
        let (sender, _) = actor("%1", "sender").await;
        let (recipient, _) = actor("%2", "peer").await;
        let mut item = mailbox
            .create(
                sender,
                recipient,
                NewRequest {
                    body: "template".into(),
                    ..NewRequest::default()
                },
            )
            .await
            .unwrap();
        let now = OffsetDateTime::now_utc();
        item.from.agent_session_id = "tend:peer-recovery".into();
        item.parent_request_id = Some("parent".into());
        item.body = "recipient x claimed it, was reminded to reply".into();
        item.created_at = now - time::Duration::minutes(5);
        assert!(overdue_cooldown::held("parent", [&item], now));
        assert!(!overdue_cooldown::held("other", [&item], now));
        item.created_at = now + time::Duration::hours(3);
        assert!(!overdue_cooldown::held("parent", [&item], now));
    }

    /// The Stop hook asks for offers before the stop is recorded: a
    /// reconcile that runs in between sees the ending turn as Working and
    /// must keep the Stop marker, so the idle episode can still be judged.
    #[tokio::test]
    async fn a_reconcile_between_the_stop_offer_and_the_recorded_stop_keeps_the_marker() {
        use crate::collaboration::turn_offer::{TurnBoundaryEvent, OFFER_BACKOFF};
        let mailbox = CollaborationStore::in_memory(CollaborationOptions::default());
        let (sender, coordinator) = actor("%1", "sender").await;
        let (recipient, mut peer) = actor("%2", "peer").await;
        let request = mailbox
            .create(
                sender.clone(),
                recipient.clone(),
                NewRequest {
                    body: "review".into(),
                    ..NewRequest::default()
                },
            )
            .await
            .unwrap();
        mailbox.claim_by_id(&recipient, &request.id).await.unwrap();
        // The turn began before the Stop: Working, entered earlier.
        peer.state = AgentState::Working;
        peer.state_entered_at = OffsetDateTime::now_utc() - time::Duration::seconds(30);
        mailbox
            .offer_turn_boundary(&recipient, TurnBoundaryEvent::Stop, None, None)
            .await
            .unwrap();
        mailbox
            .reconcile_peer_interruptions(&[coordinator.clone(), peer.clone()])
            .await
            .unwrap();
        // Now the stop is recorded: Idle.
        peer.state = AgentState::Idle;
        peer.state_entered_at = OffsetDateTime::now_utc();
        age_reminders(&mailbox, OFFER_BACKOFF).await;
        mailbox
            .reconcile_peer_interruptions(&[coordinator, peer])
            .await
            .unwrap();
        let held = mailbox.get_for(&sender, &request.id).await.unwrap();
        assert_eq!(held.interruption.unwrap().reason, "reply_overdue");
    }
}
