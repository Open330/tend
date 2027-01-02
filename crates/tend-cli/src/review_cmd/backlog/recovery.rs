//! Recovery state for backlog rows, read off the shared classifier
//! ([`CollaborationRequest::recovery_kind`], [`CollaborationRequest::recovery_state`]).
//!
//! The daemon projects each linked original's state on the same metadata
//! page that lists it ([`Actions`]); nothing is looked up per id. A linked
//! original missing from the projection (older daemon, a read that was not
//! eligible) reaches the classifier with no item and stays `unverified`:
//! only a projected `open` is ever offered as something to answer.
//!
//! What each row and plan batch offers next follows the shared policy
//! ([`CollaborationRequest::recovery_guidance`]): a retire preview only where
//! it says so, never for an execute request or a wake delivery in flight.

use super::{
    clean, shell_word, BINDING_UNAVAILABLE, INTERRUPTED, RECOVERY_QUEUE, WORKER_LAUNCH_CLOSED,
};
use serde::Serialize;
use std::collections::HashMap;
use tend::collaboration::{
    CollaborationRequest, RecoveryGuidance, RecoveryKind, RecoveryState, RequestStatus,
};

/// Projected recovery states, keyed by original request id; the first page
/// occurrence wins.
pub(super) type Actions = HashMap<String, RecoveryState>;

/// Adds one page's states to `into`, keeping a state already taken from an
/// earlier page (a shifted page may repeat an original).
pub(super) fn absorb(into: &mut Actions, page: Actions) {
    for (id, state) in page {
        into.entry(id).or_insert(state);
    }
}

/// A row's recovery, present only for an actively interrupted original.
#[derive(Debug, Serialize)]
pub(in crate::review_cmd) struct Recovery {
    pub state: RecoveryState,
    pub kind: RecoveryKind,
    /// The shared policy's one next step for this original in `state`
    /// ([`CollaborationRequest::recovery_guidance`]); it confers no authority.
    pub guidance: RecoveryGuidance,
    /// The linked recovery item's id, as recorded; not proof it exists.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub action_request_id: Option<String>,
}

/// The recovery item id an active interruption of this exact request links.
fn link(request: &CollaborationRequest) -> Option<&str> {
    request
        .interruption
        .as_ref()
        .filter(|info| info.active && info.request_id == request.id)
        .and_then(|info| info.action_request_id.as_deref())
        .filter(|id| !id.is_empty())
}

/// The signal a recovery kind shows as.
pub(super) fn signal(kind: RecoveryKind) -> &'static str {
    match kind {
        RecoveryKind::WorkerLaunchClosed => WORKER_LAUNCH_CLOSED,
        RecoveryKind::BindingUnavailable => BINDING_UNAVAILABLE,
        RecoveryKind::Other => INTERRUPTED,
    }
}

/// A held P0 recovery: never expired, retired or resent blindly.
pub(super) fn held(request: &CollaborationRequest) -> bool {
    matches!(
        request.recovery_kind(),
        Some(RecoveryKind::WorkerLaunchClosed | RecoveryKind::BindingUnavailable)
    )
}

pub(super) fn state_name(state: RecoveryState) -> &'static str {
    match state {
        RecoveryState::Inactive => "inactive",
        RecoveryState::Unlinked => "unlinked",
        RecoveryState::Unverified => "unverified",
        RecoveryState::Open => "open",
        RecoveryState::Answered => "answered",
        RecoveryState::Closed => "closed",
    }
}

/// Most actionable first; the plan orders a section's batches by it.
pub(super) fn rank(state: RecoveryState) -> u8 {
    match state {
        RecoveryState::Open => 0,
        RecoveryState::Answered => 1,
        RecoveryState::Closed => 2,
        RecoveryState::Unverified => 3,
        RecoveryState::Unlinked => 4,
        RecoveryState::Inactive => 5,
    }
}

/// The recovery of `request`. Its own fields decide it (no link: unlinked;
/// a recorded decision: answered); only a linked active original, whose
/// item only the daemon holds, takes the projected state, and without one
/// it stays unverified. A projection that contradicts the link (inactive,
/// unlinked) is ignored.
pub(super) fn of(request: &CollaborationRequest, actions: &Actions) -> Option<Recovery> {
    let kind = request.recovery_kind()?;
    let link = link(request);
    let local = request.recovery_state(None);
    let state = match (local, link) {
        (RecoveryState::Unverified, Some(_)) => actions
            .get(&request.id)
            .copied()
            .filter(|state| !matches!(state, RecoveryState::Inactive | RecoveryState::Unlinked))
            .unwrap_or(local),
        _ => local,
    };
    (state != RecoveryState::Inactive).then(|| Recovery {
        state,
        kind,
        guidance: request.recovery_guidance(state),
        action_request_id: link.map(str::to_owned),
    })
}

/// Within one state, the order a plan's guidance splits appear in.
pub(super) fn guidance_rank(guidance: RecoveryGuidance) -> u8 {
    match guidance {
        RecoveryGuidance::Answer => 0,
        RecoveryGuidance::RetirePreview => 1,
        RecoveryGuidance::InspectHold => 2,
        RecoveryGuidance::Inspect => 3,
    }
}

const OPEN_MANUAL: &str = "a verified open recovery item waits for you: answer it in tend review \
     queue --filter questions --limit 500 with an explicit decision (wait and recheck, safe \
     handoff, or stop), one id at a time; an answer records a decision, not an approval, and \
     nothing is resent or retried";
const ANSWERED_MANUAL: &str = "a decision is recorded: read the original and that decision \
     (inspect), then act on it yourself one id at a time; if it was to wait, wait and recheck; \
     do not answer again, resend or retry automatically, and treat it as approval of nothing \
     else; retire (preview) only if the decision was to stop, citing it as --evidence";
const CLOSED_MANUAL: &str = "its recovery item closed without a decision and no question \
     remains to answer: inspect the original and the recipient (tend status --all, tend \
     workers); retire (preview) one id at a time only with evidence the work must stop; never \
     resend blindly and infer no approval";
const HOLD_MANUAL: &str = "an execute request: review its reservation read-only with tend msg \
     hold ID (inspect), one id at a time; retire is not offered here (tendd refuses to retire \
     past an execute hold; one that holds no paths is told its next step there), nothing is released, replayed or resent automatically, and a \
     recorded decision approves nothing else";
const SETTLED_INSPECT_MANUAL: &str = "its recovery item was answered or closed, but this \
     original cannot be retired now (a wake delivery may be in flight, or it is not a retirable \
     original): inspect it one id at a time; do not retire, resend or retry, and infer no \
     approval";
const UNVERIFIED_MANUAL: &str = "its recovery item could not be verified (missing, mismatched \
     or unreadable from this tendd): inspect it by id; do not treat it as open, answered or \
     approved, and do not retire, expire or resend until it is verified";

/// The per-item step for a batch whose rows all share `state` and
/// `guidance`: the policy's when one applies, else the table's own
/// (`fallback`, e.g. no recovery item linked yet).
pub(super) fn manual(
    state: Option<RecoveryState>,
    guidance: Option<RecoveryGuidance>,
    fallback: &'static str,
) -> &'static str {
    use RecoveryGuidance::{Answer, InspectHold, RetirePreview};
    use RecoveryState::{Answered, Closed, Open, Unverified};
    match (state, guidance) {
        (Some(Open), Some(Answer)) => OPEN_MANUAL,
        (Some(Answered), Some(RetirePreview)) => ANSWERED_MANUAL,
        (Some(Closed), Some(RetirePreview)) => CLOSED_MANUAL,
        (Some(Answered | Closed), Some(InspectHold)) => HOLD_MANUAL,
        (Some(Answered | Closed), _) => SETTLED_INSPECT_MANUAL,
        (Some(Unverified), _) => UNVERIFIED_MANUAL,
        _ => fallback,
    }
}

/// The kind's own inspect step, pushed onto `steps`, and the guard clause
/// every later step repeats.
fn kind_guard(
    request: &CollaborationRequest,
    kind: RecoveryKind,
    steps: &mut Vec<String>,
) -> String {
    match kind {
        RecoveryKind::BindingUnavailable => {
            let session = clean(&request.to.agent_session_id);
            steps.push(format!(
                "tend status --all   (look for recipient {} in pane {}; a missing agent row does \
                 not prove the process exited)",
                if session.is_empty() {
                    "?"
                } else {
                    session.as_str()
                },
                clean(&request.to.pane)
            ));
            let why = if request.status == RequestStatus::Claimed {
                "it was claimed, so work may have run"
            } else if request.wake_delivery.is_some() || request.notified_at.is_some() {
                "a wake was recorded, so the recipient may have read it"
            } else {
                "delivery is uncertain"
            };
            format!("{why}: do not retire or resend blindly")
        }
        RecoveryKind::WorkerLaunchClosed => {
            steps.push("tend workers   (inspect the closed launch and its pane)".into());
            "delivery is uncertain: do not expire or resend".to_owned()
        }
        RecoveryKind::Other => match super::diagnosis::delivery(request) {
            super::Delivery::NotRecorded => {
                "no delivery is recorded, but it is still queued: do not resend".to_owned()
            }
            delivery => delivery.why().to_owned(),
        },
    }
}

/// A settled state's last step, following the shared guidance: a retire
/// preview only where the original is retirable, a read-only hold review for
/// an execute request, else inspect only (e.g. a wake in flight).
fn settled_step(id: &str, guidance: RecoveryGuidance, wake: bool, when: &str) -> String {
    match guidance {
        RecoveryGuidance::RetirePreview => format!(
            "tend msg retire {id} --reason TEXT --evidence TEXT   (preview, {when}; --execute \
             retires; nothing is retried or resent)"
        ),
        RecoveryGuidance::InspectHold => format!(
            "tend msg hold {id}   (read-only: an execute request; review its reservation; \
             retire is not offered and nothing is released, replayed or resent automatically; if \
             it holds no paths, that review names the next step)"
        ),
        RecoveryGuidance::Inspect | RecoveryGuidance::Answer if wake => format!(
            "tend msg list --scope all --request-id {id}   (not retirable now: a wake to its \
             recipient was started and is not confirmed; open the recipient's pane and ask it to \
             reply to {id}, or resume its session first if it is not there; only if neither is \
             possible may the person preview retiring it, after tendd restarted; do not resend \
             or retry)"
        ),
        RecoveryGuidance::Inspect | RecoveryGuidance::Answer => format!(
            "tend msg list --scope all --request-id {id}   (not retirable now: a wake delivery \
             may be in flight or it is not a retirable original; do not retire, resend or retry)"
        ),
    }
}

/// Read-only (or previewing) steps for an interrupted original, after the
/// caller's own inspect line. Only a verified open item is "answer it".
pub(super) fn steps(request: &CollaborationRequest, recovery: &Recovery) -> Vec<String> {
    let id = shell_word(&clean(&request.id));
    let mut steps = Vec::new();
    let guard = kind_guard(request, recovery.kind, &mut steps);
    let action = recovery
        .action_request_id
        .as_deref()
        .map(|action| shell_word(&clean(action)));
    let read = |note: String| match &action {
        Some(action) => format!("tend msg list --scope all --request-id {action}   ({note})"),
        None => format!("tend msg list --scope all --request-id {id}   ({note})"),
    };
    let named = action.as_deref().unwrap_or("?");
    let wake = request.wake_delivery.is_some();
    let settled = |when: &str| settled_step(&id, recovery.guidance, wake, when);
    match recovery.state {
        RecoveryState::Open => {
            steps.push(read(format!("read recovery item {named} before deciding")));
            steps.push(format!(
                "{RECOVERY_QUEUE}   (recovery {named} is open; answer it with an explicit \
                 decision: wait and recheck, safe handoff to a worker you checked, or stop; an \
                 answer is not an approval; {guard})"
            ));
        }
        RecoveryState::Answered => {
            let whose = if action.is_some() {
                format!("recovery {named} was answered")
            } else {
                "a recovery decision is recorded on this request".to_owned()
            };
            steps.push(read(format!(
                "{whose}: read the recorded decision; if it was to wait, wait and recheck; do not \
                 answer again or treat it as approval of anything else"
            )));
            steps.push(settled(
                "only if the recorded decision was to stop; cite it as --evidence",
            ));
        }
        RecoveryState::Closed => {
            steps.push(read(format!(
                "recovery {named} closed without a decision; no question remains to answer and \
                 no approval is implied"
            )));
            if recovery.kind != RecoveryKind::Other {
                steps.push(format!(
                    "tend review backlog --critical   (recheck whether the hold persists; \
                     {guard})"
                ));
            }
            steps.push(settled(
                "only with evidence the work must stop, such as what tend status --all or tend \
                 workers showed",
            ));
        }
        RecoveryState::Unverified => {
            steps.push(read(format!(
                "recovery {named} could not be verified: missing, mismatched or unreadable from \
                 this tendd; do not treat it as open, answered or approved, and do not retire, \
                 expire or resend until it is verified; {guard}"
            )));
        }
        RecoveryState::Unlinked | RecoveryState::Inactive => {
            // Inspect only: nothing to answer, and no recovery item is
            // promised.
            if recovery.kind == RecoveryKind::Other {
                steps.push(format!(
                    "tend status --all   (no recovery item is linked yet: inspect the original \
                     and its recipient before acting; {guard})"
                ));
            } else {
                steps.push(format!(
                    "tend review backlog --critical   (no recovery item is linked yet: wait and \
                     recheck; {guard})"
                ));
            }
        }
    }
    steps
}
