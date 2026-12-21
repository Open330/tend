//! Recovery lifecycle counts over the exact interrupted originals in one
//! mailbox snapshot. Bodies are never read: the shared classifier sees only
//! the original and the action row its interruption links to.
use super::super::{CollaborationRequest, RecoveryKind, RecoveryState};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

/// How the recovery of each actively interrupted original stands. Every
/// active original lands in exactly one state, so the fields sum to
/// [`super::CollaborationHealth::interrupted_requests`]. Human recovery
/// records mirror their parent's interruption and are never counted here.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecoveryActionCounts {
    /// The linked action is open: the only answerable state.
    #[serde(default)]
    pub open: usize,
    /// The action (or a recorded decision on the parent) answered it.
    #[serde(default)]
    pub answered: usize,
    /// The action ended without an answer.
    #[serde(default)]
    pub closed: usize,
    /// No action has been linked yet.
    #[serde(default)]
    pub unlinked: usize,
    /// A link exists but its target is missing or does not match. Never
    /// read as open.
    #[serde(default)]
    pub unverified: usize,
}

impl RecoveryActionCounts {
    pub fn total(&self) -> usize {
        self.open + self.answered + self.closed + self.unlinked + self.unverified
    }

    fn record(&mut self, state: RecoveryState) {
        match state {
            RecoveryState::Inactive => {}
            RecoveryState::Unlinked => self.unlinked += 1,
            RecoveryState::Unverified => self.unverified += 1,
            RecoveryState::Open => self.open += 1,
            RecoveryState::Answered => self.answered += 1,
            RecoveryState::Closed => self.closed += 1,
        }
    }
}

/// An exact, actively interrupted original, per the shared classifier.
pub(super) fn is_active_original(request: &CollaborationRequest) -> bool {
    request.recovery_kind().is_some()
}

/// Classify one row against the snapshot it came from. `None` for anything
/// that is not an active original (including mirrors). The linked action is
/// one map lookup; a dangling link reaches the classifier as `None` and
/// comes back unverified, never inferred open.
pub(super) fn classify(
    request: &CollaborationRequest,
    snapshot: &HashMap<String, CollaborationRequest>,
) -> Option<(RecoveryKind, RecoveryState)> {
    let kind = request.recovery_kind()?;
    let action = request
        .interruption
        .as_ref()
        .and_then(|info| info.action_request_id.as_deref())
        .and_then(|id| snapshot.get(id));
    let state = request.recovery_state(action);
    (state != RecoveryState::Inactive).then_some((kind, state))
}

/// Accumulates counts during the single health pass.
#[derive(Default)]
pub(super) struct RecoveryTally {
    counts: RecoveryActionCounts,
    binding_unavailable: usize,
    active: usize,
}

impl RecoveryTally {
    /// Returns whether `request` is an active original, so the caller can
    /// sample it without classifying twice. Call once per snapshot row.
    pub(super) fn record(
        &mut self,
        request: &CollaborationRequest,
        snapshot: &HashMap<String, CollaborationRequest>,
    ) -> bool {
        let Some((kind, state)) = classify(request, snapshot) else {
            return false;
        };
        self.active += 1;
        self.binding_unavailable += usize::from(kind == RecoveryKind::BindingUnavailable);
        self.counts.record(state);
        true
    }

    pub(super) fn active(&self) -> usize {
        self.active
    }

    pub(super) fn binding_unavailable(&self) -> usize {
        self.binding_unavailable
    }

    /// Complete by construction: the caller tallies every row of one
    /// read-locked snapshot of the whole mailbox, which is also the map the
    /// reconciler writes, so no linked action is outside it. A daemon that
    /// cannot take that snapshot reports no health at all, and an older one
    /// omits the field; both read as unknown, never as zero.
    pub(super) fn counts(&self) -> RecoveryActionCounts {
        debug_assert_eq!(self.counts.total(), self.active);
        self.counts
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::collaboration::{
        system_asks::SystemAskState, CollaborationHealth, CollaborationOptions, CollaborationReply,
        CollaborationStore, HumanAction, NewRequest, Participant, PeerInterruption, RequestKind,
        RequestStatus,
    };
    use time::OffsetDateTime;

    fn participant(session: &str) -> Participant {
        serde_json::from_value(
            serde_json::json!({"agent_kind":"codex","agent_session_id":session,
            "pane":"%1","room":{"host":"tmux","window_id":"@1"},"state":"idle"}),
        )
        .unwrap()
    }

    /// A claimed original with an active interruption, linked to `action`.
    async fn original(
        store: &CollaborationStore,
        reason: &str,
        action: Option<&str>,
    ) -> CollaborationRequest {
        let mut parent = store
            .create(
                participant("sender"),
                participant("recipient"),
                NewRequest {
                    body: "PRIVATE original instructions".into(),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        parent.status = RequestStatus::Claimed;
        parent.interruption = Some(PeerInterruption {
            request_id: parent.id.clone(),
            reason: reason.into(),
            active: true,
            observed_at: parent.created_at,
            reset_at: None,
            action_request_id: action.map(str::to_string),
            decision: None,
            healthy_since: None,
            reason_since: None,
        });
        parent
    }

    /// The human recovery record, shaped as the daemon's `recovery_action`
    /// writes it (its exact service identity), mirroring the parent's
    /// interruption.
    fn action_for(parent: &CollaborationRequest, status: RequestStatus) -> CollaborationRequest {
        let mut action = parent.clone();
        action.id = parent
            .interruption
            .as_ref()
            .and_then(|i| i.action_request_id.clone())
            .unwrap();
        action.parent_request_id = Some(parent.id.clone());
        action.from = Participant::console(parent.from.room.clone());
        action.from.console = false;
        action.from.agent_kind = crate::AgentKind::Task;
        action.from.agent_session_id = "tend:peer-recovery".into();
        action.from.pane = "tend-recovery".into();
        action.from.alias = Some("Tend recovery".into());
        action.to = Participant::console(parent.from.room.clone());
        action.initiator = None;
        action.provenance = None;
        action.kind = RequestKind::Question;
        action.human_action = Some(HumanAction::Choice);
        action.status = status;
        action.system_ask = Some(SystemAskState {
            subject_session: parent.to.agent_session_id.clone(),
            ..SystemAskState::default()
        });
        action
    }

    #[tokio::test]
    async fn health_tracks_each_original_through_its_recovery_lifecycle_once() {
        let store = CollaborationStore::in_memory(CollaborationOptions::default());
        let open = original(&store, "binding_unavailable", Some("act-open")).await;
        let mut unlinked = original(&store, "worker_launch_closed", None).await;
        let mut dangling = original(&store, "stopped", Some("act-gone")).await;
        let closed = original(&store, "reply_overdue", Some("act-closed")).await;
        let answered = original(&store, "stopped", Some("act-answered")).await;
        // An original still waiting on a never-registered launch, and one
        // queued for days: interruptions, not registration or cleanup.
        let two_days_ago = OffsetDateTime::now_utc() - time::Duration::days(2);
        unlinked.status = RequestStatus::Queued;
        unlinked.to.agent_session_id = "pending-launch:l1".into();
        unlinked.created_at = two_days_ago;
        dangling.status = RequestStatus::Queued;
        dangling.created_at = two_days_ago;
        let mut answer = action_for(&answered, RequestStatus::Completed);
        answer.reply = Some(CollaborationReply {
            submission: None,
            status: RequestStatus::Completed,
            body: "PRIVATE choice".into(),
            report: None,
            operator_approval: None,
            artifacts: Vec::new(),
            at: OffsetDateTime::now_utc(),
        });
        let mut rows: Vec<CollaborationRequest> = [&open, &unlinked, &dangling, &closed, &answered]
            .into_iter()
            .cloned()
            .collect();
        rows.push(action_for(&open, RequestStatus::Queued));
        rows.push(action_for(&closed, RequestStatus::Cancelled));
        rows.push(answer);
        store.commit_request_rows(&rows).await.unwrap();

        let before = store.requests.read().await.clone();
        let changes = store.subscribe();
        let health = store.health().await.unwrap();
        assert_eq!(
            health.recovery_actions,
            Some(RecoveryActionCounts {
                open: 1,
                answered: 1,
                closed: 1,
                unlinked: 1,
                unverified: 1,
            })
        );
        // Mirrors carry the parent's interruption but are not counted.
        assert_eq!(health.interrupted_requests, 5);
        assert_eq!(health.recovery_actions.unwrap().total(), 5);
        assert_eq!(health.binding_unavailable, 1);
        assert_eq!(health.example_request_ids.len(), 3);
        assert_eq!(health.awaiting_registration, 0);
        assert_eq!(health.stale_queued, 0);
        assert_eq!(health.pending_recovery_decisions, 1);
        let serialized = serde_json::to_string(&health).unwrap();
        assert!(!serialized.contains("PRIVATE"));
        assert!(!serialized.contains("act-"), "counts only, no links");
        assert_eq!(*store.requests.read().await, before, "read-only");
        assert!(!changes.has_changed().unwrap());

        // Retiring the open original ends its episode and cancels its
        // action: it leaves every interruption count, not moved to closed.
        store
            .retire_request(&open.id, "verified handoff", "replacement", false)
            .await
            .unwrap();
        let health = store.health().await.unwrap();
        assert_eq!(
            health.recovery_actions,
            Some(RecoveryActionCounts {
                answered: 1,
                closed: 1,
                unlinked: 1,
                unverified: 1,
                ..Default::default()
            })
        );
        assert_eq!(health.interrupted_requests, 4);
        assert_eq!(health.binding_unavailable, 0);
        assert_eq!(health.pending_recovery_decisions, 0);

        // The episode resets on the still-pending launch: it is now an
        // ordinary registration wait and old queued backlog instead.
        let mut reset = store.requests.read().await[&unlinked.id].clone();
        reset.interruption.as_mut().unwrap().active = false;
        store.commit_request_rows(&[reset]).await.unwrap();
        let health = store.health().await.unwrap();
        assert_eq!(health.interrupted_requests, 3);
        assert_eq!(health.recovery_actions.unwrap().unlinked, 0);
        assert_eq!(health.recovery_actions.unwrap().total(), 3);
        assert_eq!(health.awaiting_registration, 1);
        assert_eq!(health.stale_queued, 1);

        // A clean mailbox reports a known zero, distinct from unknown.
        let empty = CollaborationStore::in_memory(CollaborationOptions::default());
        let health = empty.health().await.unwrap();
        assert_eq!(
            health.recovery_actions,
            Some(RecoveryActionCounts::default())
        );
    }

    #[test]
    fn counts_are_additive_on_the_wire() {
        let legacy: CollaborationHealth = serde_json::from_value(serde_json::json!({
            "interrupted_requests": 0, "binding_unavailable": 0,
            "pending_recovery_decisions": 0, "example_request_ids": [],
            "stale_queued": 0, "stale_quiet_notices": 0, "example_quiet_notice_ids": []
        }))
        .unwrap();
        assert!(legacy.recovery_actions.is_none(), "older daemon = unknown");
        let empty = serde_json::to_value(CollaborationHealth::default()).unwrap();
        assert!(empty.get("recovery_actions").is_none());
        let partial: RecoveryActionCounts =
            serde_json::from_value(serde_json::json!({"open": 2})).unwrap();
        assert_eq!(partial.open, 2);
        assert_eq!(partial.total(), 2);
        let value = serde_json::to_value(RecoveryActionCounts {
            unverified: 1,
            ..Default::default()
        })
        .unwrap();
        assert_eq!(
            value,
            serde_json::json!({"open":0,"answered":0,"closed":0,"unlinked":0,"unverified":1})
        );
    }
}
