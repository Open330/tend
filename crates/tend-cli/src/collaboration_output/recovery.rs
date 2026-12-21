//! Guidance for an interrupted original, read off the shared
//! [`RecoveryState`]. Only `open` means the linked recovery request is
//! answerable; every unproven link stays `unverified` or `unlinked`.
//!
//! The recovery request itself is a person's item (Tend recovery to the
//! console), so an agent caller is not a participant of it. Callers pass the
//! action only when they read it under their own identity; otherwise `None`,
//! and the state never claims the action is open. The projection carries ids,
//! the state and the kind only: no action body or decision text.
use serde_json::{json, Value};
use tend::collaboration::{CollaborationRequest, RecoveryKind, RecoveryState};

pub(crate) const UNLINKED: &str = "No recovery request is linked yet; a running coordinator or the daemon may still create one. Keep this request ID, check the recipient's actual state, and use a bounded wait. Do not resend or open a separate ask.";
pub(crate) const UNVERIFIED: &str = "A recovery request ID is recorded, but its state was not verified for this caller. Do not treat it as open, answered or approved. Keep both IDs and inspect the actual state: a bounded wait on this request ID and the recipient's status.";
pub(crate) const OPEN: &str = "The linked recovery request is open for the person to answer. Keep this request ID and point to recovery.action_request_id instead of asking again; an open item is not approval.";
pub(crate) const ANSWERED: &str = "A recovery decision is recorded in interruption.decision. Read it as the recorded choice for this recovery only, not as approval of other work or execution. Keep this request ID and do not ask again.";
pub(crate) const CLOSED: &str = "The linked recovery request is closed without a recorded decision. Do not reuse it or infer approval; inspect this request's actual state and the recipient before any new request.";

/// The next step for one recovery state. `Inactive` has none.
pub(crate) fn next_step(state: RecoveryState) -> Option<&'static str> {
    match state {
        RecoveryState::Inactive => None,
        RecoveryState::Unlinked => Some(UNLINKED),
        RecoveryState::Unverified => Some(UNVERIFIED),
        RecoveryState::Open => Some(OPEN),
        RecoveryState::Answered => Some(ANSWERED),
        RecoveryState::Closed => Some(CLOSED),
    }
}

/// The recorded recovery request id of an active interruption of this exact
/// request. An id, not a claim that the request exists or is open.
fn action_request_id(request: &CollaborationRequest) -> Option<&str> {
    request
        .interruption
        .as_ref()
        .filter(|info| info.active && info.request_id == request.id)
        .and_then(|info| info.action_request_id.as_deref())
}

/// Compact state for list and mutation receipts. `None` when inactive.
pub(crate) fn compact(request: &CollaborationRequest) -> Option<Value> {
    let state = request.recovery_state(None);
    (state != RecoveryState::Inactive).then(|| {
        let mut value = json!({ "state": state });
        if let Some(kind) = request.recovery_kind() {
            value["kind"] = json!(kind);
        }
        value
    })
}

/// Full recovery projection for an exact read. `action` is the linked
/// recovery request only when this caller read it under its own identity.
pub(crate) fn value(
    request: &CollaborationRequest,
    action: Option<&CollaborationRequest>,
) -> Option<Value> {
    let state = request.recovery_state(action);
    let next_step = next_step(state)?;
    let mut value = json!({ "state": state, "next_step": next_step });
    if let Some(kind) = request.recovery_kind() {
        value["kind"] = json!(kind);
    }
    if let Some(id) = action_request_id(request) {
        value["action_request_id"] = json!(id);
    }
    Some(value)
}

/// Whether this interruption came from a worker launch that closed after its
/// wake began.
pub(crate) fn launch_closed(request: &CollaborationRequest) -> bool {
    request.recovery_kind() == Some(RecoveryKind::WorkerLaunchClosed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::collaboration_output::{delivery_diagnostics, fixture, mutation_receipt, outcome};
    use tend::collaboration::{CollaborationReply, PeerInterruption, RequestStatus};
    use time::OffsetDateTime;

    fn interrupted(action: Option<&str>) -> CollaborationRequest {
        let mut request = fixture();
        request.interruption = Some(PeerInterruption {
            request_id: request.id.clone(),
            reason: "stopped".into(),
            active: true,
            observed_at: OffsetDateTime::UNIX_EPOCH,
            reset_at: None,
            action_request_id: action.map(Into::into),
            decision: None,
            healthy_since: None,
            reason_since: None,
        });
        request
    }

    fn texts(value: &Value) -> Vec<String> {
        let diagnostics = &value["delivery_diagnostics"];
        [
            &value["recovery"]["next_step"],
            &diagnostics["next_action"],
            &value["next_step"],
        ]
        .into_iter()
        .filter_map(Value::as_str)
        .map(str::to_owned)
        .collect()
    }

    #[test]
    fn an_unread_linked_action_is_unverified_never_open() {
        let request = interrupted(Some("human-choice"));
        let observed = outcome(&request);
        assert_eq!(observed["recovery"]["state"], "unverified");
        assert_eq!(observed["recovery"]["action_request_id"], "human-choice");
        // ID kept for compatibility on every surface.
        assert_eq!(
            observed["interruption"]["action_request_id"],
            "human-choice"
        );
        let diagnostics = delivery_diagnostics(&request);
        assert_eq!(diagnostics["recovery_request_id"], "human-choice");
        assert_eq!(diagnostics["recovery_state"], "unverified");
        assert_eq!(
            mutation_receipt(&request)["recovery"]["state"],
            "unverified"
        );
        for text in texts(&observed) {
            assert!(!text.contains("continue through"), "{text}");
            assert!(!text.contains("is open"), "{text}");
        }
        assert!(diagnostics["next_action"]
            .as_str()
            .unwrap()
            .contains("not verified"));
    }

    #[test]
    fn no_link_is_unlinked_and_says_so() {
        let request = interrupted(None);
        let observed = outcome(&request);
        assert_eq!(observed["recovery"]["state"], "unlinked");
        assert!(observed["recovery"].get("action_request_id").is_none());
        assert_eq!(observed["delivery_diagnostics"]["next_action"], UNLINKED);
    }

    #[test]
    fn a_wrong_or_missing_action_object_never_proves_open() {
        let request = interrupted(Some("human-choice"));
        let mut other = fixture();
        other.id = "someone-else".into();
        other.status = RequestStatus::Queued;
        let mismatch = value(&request, Some(&other)).unwrap();
        assert_ne!(mismatch["state"], "open");
        assert_eq!(value(&request, None).unwrap()["state"], "unverified");
    }

    #[test]
    fn only_the_verified_open_action_reads_as_open() {
        let request = interrupted(Some("human-choice"));
        let mut action = fixture();
        action.id = "human-choice".into();
        action.parent_request_id = Some(request.id.clone());
        action.status = RequestStatus::Queued;
        // Shaped as the daemon writes a recovery item (`system_ask_kind`):
        // its task service session and pane, a person's choice question,
        // a parent link and no IPC provenance.
        action.kind = tend::collaboration::RequestKind::Question;
        action.from.agent_kind = tend::AgentKind::Task;
        action.from.agent_session_id = "tend:peer-recovery".into();
        action.from.pane = "tend-recovery".into();
        action.provenance = None;
        action.to = tend::collaboration::Participant::console(request.from.room.clone());
        action.human_action = Some(tend::collaboration::HumanAction::Choice);
        let projected = value(&request, Some(&action)).unwrap();
        assert_eq!(projected["state"], "open");
        assert_eq!(projected["next_step"], OPEN);
        assert!(OPEN.contains("not approval"));
        // The same item without the recovery sender is not proof.
        action.from.agent_session_id = "%9".into();
        assert_eq!(
            value(&request, Some(&action)).unwrap()["state"],
            "unverified"
        );
        // Body-free: no action text rides along.
        assert!(projected.get("body").is_none());
        assert!(projected.get("decision").is_none());
    }

    #[test]
    fn a_recorded_decision_is_answered_without_implying_approval() {
        let mut request = interrupted(Some("human-choice"));
        request.interruption.as_mut().unwrap().decision = Some(CollaborationReply {
            status: RequestStatus::Completed,
            body: "wait".into(),
            report: None,
            operator_approval: None,
            artifacts: Vec::new(),
            at: OffsetDateTime::UNIX_EPOCH,
            submission: None,
        });
        let observed = outcome(&request);
        assert_eq!(observed["recovery"]["state"], "answered");
        assert!(observed["recovery"].get("body").is_none());
        assert!(ANSWERED.contains("not as approval"));
        // The decision stays where callers already read it.
        assert_eq!(observed["interruption"]["decision"]["body"], "wait");
    }

    #[test]
    fn an_inactive_interruption_projects_no_recovery() {
        let mut request = interrupted(Some("human-choice"));
        request.interruption.as_mut().unwrap().active = false;
        assert!(outcome(&request).get("recovery").is_none());
        assert!(mutation_receipt(&request).get("recovery").is_none());
        assert!(delivery_diagnostics(&request)
            .get("recovery_state")
            .is_none());
        // A recovery record mirroring its parent is not itself interrupted.
        let mut mirror = interrupted(Some("human-choice"));
        mirror.interruption.as_mut().unwrap().request_id = "req_parent".into();
        assert!(value(&mirror, None).is_none());
    }

    #[test]
    fn launch_closed_kind_keeps_its_hint_and_state_guidance() {
        let mut request = interrupted(Some("human-choice"));
        request.status = RequestStatus::Queued;
        request.interruption.as_mut().unwrap().reason = "worker_launch_closed".into();
        assert!(launch_closed(&request));
        let observed = outcome(&request);
        assert_eq!(observed["recovery"]["kind"], "worker_launch_closed");
        assert_eq!(observed["recovery"]["state"], "unverified");
        let hint = crate::collaboration_output::LAUNCH_CLOSED_AFTER_WAKE_HINT;
        assert!(hint.contains("only when recovery.state is open"), "{hint}");
    }
}
