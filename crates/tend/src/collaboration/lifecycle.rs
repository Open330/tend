//! The shared, read-only recovery lifecycle of an interrupted original.
//!
//! One answer for every reader (review backlog, inbox, dashboards): whether
//! an original's recovery item is open for a person, already answered, closed,
//! or cannot be verified from what the reader holds. Nothing here mutates or
//! persists, and nothing reads a body: a body-free (metadata) view of the
//! same rows yields the same state.
use super::{
    external_id_shape, involves_external,
    spawn_coordination::LAUNCH_CLOSED_AFTER_WAKE,
    system_asks::{system_ask_kind, SystemAskKind},
    CollaborationRequest, HumanAction, PeerInterruption, RequestKind, RequestStatus, WorkMode,
};
use serde::{Deserialize, Serialize};

/// The one next step an operator surface may offer for an interrupted
/// original. Guidance only: it confers no authority, and every mutation
/// still goes through the daemon's own checks (`tend msg retire` rechecks
/// under its transaction lock).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RecoveryGuidance {
    /// Look before acting: nothing here is safe to offer.
    Inspect,
    /// Its verified recovery item waits on a person: answer it.
    Answer,
    /// An execute request: review it with `tend msg hold <id>`. Paths are
    /// redacted in a metadata view, so the reservation is never guessed.
    InspectHold,
    /// An answered or closed episode on a retirable original: a
    /// `tend msg retire --dry-run` preview may be offered.
    RetirePreview,
}

/// Where an interrupted original's recovery stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RecoveryState {
    /// Not an actively interrupted original (healthy, terminal, or a
    /// recovery item mirroring someone else's episode).
    Inactive,
    /// Interrupted, but no recovery item was opened yet.
    Unlinked,
    /// It names a recovery item that is not at hand or is not a recovery
    /// item for this original. Never read as open.
    Unverified,
    /// The linked recovery item waits on a person: the only answerable state.
    Open,
    /// A person answered (on the item, or recorded on the original).
    Answered,
    /// The linked item ended without an answer.
    Closed,
}

/// Why an interrupted original is held, as the review backlog groups it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RecoveryKind {
    /// The recipient's agent binding vanished after delivery began.
    BindingUnavailable,
    /// A queued original whose worker launch closed after delivery began.
    WorkerLaunchClosed,
    Other,
}

impl CollaborationRequest {
    /// This original's recovery state, judged against `action`, the row its
    /// interruption names (`None` when the caller does not hold it).
    pub fn recovery_state(&self, action: Option<&CollaborationRequest>) -> RecoveryState {
        if !self.peer_interrupted() {
            return RecoveryState::Inactive;
        }
        let Some(info) = self.interruption.as_ref() else {
            return RecoveryState::Inactive;
        };
        if info.decision.is_some() {
            return RecoveryState::Answered;
        }
        let Some(id) = info
            .action_request_id
            .as_deref()
            .filter(|id| !id.is_empty())
        else {
            return RecoveryState::Unlinked;
        };
        let Some(action) = action.filter(|action| action.id == id && self.recovered_by(action))
        else {
            return RecoveryState::Unverified;
        };
        let managed_closed = action
            .system_ask
            .as_ref()
            .is_some_and(|state| state.closed.is_some());
        if action.reply.is_some() {
            RecoveryState::Answered
        } else if !managed_closed && restorable_expired_recovery_item(action, info) {
            // The reconciler restores this exact item to queued on its next
            // pass (`recovery::refresh_recovery_action`): it is not an end,
            // so never offer a retire preview on it, nor read it open yet.
            RecoveryState::Unverified
        } else if action.status.is_terminal() || managed_closed {
            // A daemon closure mark is an end even on a row whose status
            // never caught up: never read as open.
            RecoveryState::Closed
        } else if action.superseded_by.is_some() || action.retirement.is_some() {
            // The daemon never writes these on its own item.
            RecoveryState::Unverified
        } else if action.needs_human_response() {
            RecoveryState::Open
        } else {
            RecoveryState::Unverified
        }
    }

    /// Why this original is held; `None` unless it is actively interrupted.
    /// Matches the review backlog's `launch_closed`, then `binding_lost`.
    pub fn recovery_kind(&self) -> Option<RecoveryKind> {
        if !self.peer_interrupted() {
            return None;
        }
        let reason = self.interruption.as_ref()?.reason.as_str();
        Some(
            if self.status == RequestStatus::Queued && reason == LAUNCH_CLOSED_AFTER_WAKE {
                RecoveryKind::WorkerLaunchClosed
            } else if reason == "binding_unavailable" {
                RecoveryKind::BindingUnavailable
            } else {
                RecoveryKind::Other
            },
        )
    }

    /// The operator's next step for this original in `state` (from
    /// [`Self::recovery_state`]). Pure and body-free: a metadata view of the
    /// same row yields the same guidance.
    pub fn recovery_guidance(&self, state: RecoveryState) -> RecoveryGuidance {
        match state {
            RecoveryState::Open if self.peer_interrupted() => RecoveryGuidance::Answer,
            RecoveryState::Answered | RecoveryState::Closed if self.retirable_original() => {
                if self.work_mode == WorkMode::Execute {
                    // With or without `execute_scope`: never guess a hold.
                    RecoveryGuidance::InspectHold
                } else {
                    RecoveryGuidance::RetirePreview
                }
            }
            _ => RecoveryGuidance::Inspect,
        }
    }

    /// The row-local eligibility `retirement.rs` enforces before retiring
    /// (minus the operator's execute-hold check, which needs paths): a
    /// non-terminal, actively interrupted original a peer owes a reply on,
    /// with no wake delivery in flight and no human decision of its own.
    pub(super) fn retirable_original(&self) -> bool {
        !self.status.is_terminal()
            && self.human_action.is_none()
            && !self.to.console
            && self.from.agent_session_id != "tend:peer-recovery"
            && self.wake_delivery.is_none()
            && self.kind != RequestKind::Notice
            && self.expects_reply
            && self.peer_interrupted()
    }

    /// Whether `action` is a recovery item answering for this original.
    /// Identity is the daemon's own ([`system_ask_kind`], tend or legacy muxa
    /// service), shaped as `recovery::recovery_action` writes it: a person's
    /// choice question. It answers for this original when it is its own, the
    /// managed item lists it in `covers`, or it is the shared item the
    /// reconciler joins by the same key it groups on: the sender's room, the
    /// recipient session, and the same external visibility.
    fn recovered_by(&self, action: &CollaborationRequest) -> bool {
        let recovery_item = system_ask_kind(action) == Some(SystemAskKind::Recovery)
            && action.kind == RequestKind::Question
            && action.human_action == Some(HumanAction::Choice);
        if !recovery_item || action.id == self.id {
            return false;
        }
        let own = action.parent_request_id.as_deref() == Some(self.id.as_str());
        let shared = action.system_ask.as_ref().is_some_and(|state| {
            state.covers.contains(&self.id)
                || (!state.subject_session.is_empty()
                    && state.subject_session == self.to.agent_session_id
                    && action.to.room == self.from.room
                    && (state.external || external_id_shape(&action.id)) == involves_external(self))
        });
        own || shared
    }
}

/// Whether the reconciler restores `action` to queued for the interruption
/// `info`: older bulk expiry could retire an unanswered daemon-owned
/// recovery question while its original stayed interrupted, and that exact
/// question comes back. Explicit cancellation and actual replies stay
/// terminal. Pure: the one predicate `recovery::refresh_recovery_action`
/// applies and [`CollaborationRequest::recovery_state`] anticipates.
pub(super) fn restorable_expired_recovery_item(
    action: &CollaborationRequest,
    info: &PeerInterruption,
) -> bool {
    info.active
        && action.from.agent_session_id == "tend:peer-recovery"
        && action.status == RequestStatus::Expired
        && action.reply.is_none()
        && action.kind == RequestKind::Question
        && action.to.console
        && action.parent_request_id.as_deref() == Some(info.request_id.as_str())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::collaboration::{
        system_asks::{SystemAskCloseReason, SystemAskCloser, SystemAskClosure, SystemAskState},
        CollaborationOptions, CollaborationReply, CollaborationStore, HumanAction, NewRequest,
        Participant, PeerInterruption, RequestKind,
    };
    use crate::AgentKind;

    fn participant(session: &str) -> Participant {
        serde_json::from_value(serde_json::json!({
            "agent_kind":"codex", "agent_session_id":session, "pane":"%1",
            "room":{"host":"tmux","window_id":"@1"}, "state":"idle"
        }))
        .unwrap()
    }

    /// An original from `sender` to `recipient`, claimed and interrupted
    /// for `reason`, naming `action-<recipient>` as its recovery item.
    async fn original(recipient: &str, reason: &str) -> CollaborationRequest {
        let store = CollaborationStore::in_memory(CollaborationOptions::default());
        let mut parent = store
            .create(
                participant("sender"),
                participant(recipient),
                NewRequest {
                    body: "x".into(),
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
            action_request_id: Some(format!("action-{recipient}")),
            decision: None,
            healthy_since: None,
            reason_since: None,
        });
        parent
    }

    /// The recovery item tend opens for `parent`, shaped as `recovery_action`.
    fn action(parent: &CollaborationRequest) -> CollaborationRequest {
        let mut action = parent.clone();
        action.id = format!("action-{}", parent.to.agent_session_id);
        action.parent_request_id = Some(parent.id.clone());
        action.from = Participant::console(parent.from.room.clone());
        action.from.console = false;
        action.from.agent_kind = AgentKind::Task;
        action.from.agent_session_id = "tend:peer-recovery".into();
        action.from.pane = "tend-recovery".into();
        action.to = Participant::console(parent.from.room.clone());
        action.initiator = None;
        action.provenance = None;
        action.kind = RequestKind::Question;
        action.human_action = Some(HumanAction::Choice);
        action.status = RequestStatus::Queued;
        action.body = String::new(); // a metadata view carries no body
        action.system_ask = Some(SystemAskState {
            subject_session: parent.to.agent_session_id.clone(),
            ..SystemAskState::default()
        });
        action
    }

    fn reply() -> CollaborationReply {
        CollaborationReply {
            status: RequestStatus::Completed,
            body: String::new(),
            report: None,
            operator_approval: None,
            artifacts: Vec::new(),
            at: time::OffsetDateTime::now_utc(),
            submission: None,
        }
    }

    #[tokio::test]
    async fn only_a_linked_waiting_item_is_open() {
        let parent = original("b", "stopped").await;
        let open = action(&parent);
        assert_eq!(parent.recovery_state(Some(&open)), RecoveryState::Open);
        let mut claimed = open.clone();
        claimed.status = RequestStatus::Claimed;
        assert_eq!(parent.recovery_state(Some(&claimed)), RecoveryState::Open);
    }

    #[tokio::test]
    async fn an_active_parent_with_a_closed_child_is_closed() {
        let parent = original("b", "stopped").await;
        let mut cancelled = action(&parent);
        cancelled.status = RequestStatus::Cancelled;
        assert_eq!(
            parent.recovery_state(Some(&cancelled)),
            RecoveryState::Closed
        );

        // The daemon's own unanswered item that merely expired is restored
        // by the reconciler, so it is not an end: unverified, never closed.
        let mut expired = action(&parent);
        expired.status = RequestStatus::Expired;
        assert!(restorable_expired_recovery_item(
            &expired,
            parent.interruption.as_ref().unwrap()
        ));
        assert_eq!(
            parent.recovery_state(Some(&expired)),
            RecoveryState::Unverified
        );

        // A managed closure mark reads closed: the mark takes precedence in
        // `recovery_state`, whatever the restore predicate says about it.
        let mut marked = expired.clone();
        marked.system_ask.as_mut().unwrap().closed = Some(SystemAskClosure {
            reason: SystemAskCloseReason::Collapsed,
            at: marked.created_at,
            by: SystemAskCloser::Daemon,
            into: None,
            subject_gone: None,
        });
        assert_eq!(parent.recovery_state(Some(&marked)), RecoveryState::Closed);

        // An expired item the reconciler leaves alone also reads closed: the
        // legacy muxa service (refresh only rewrites `tend:peer-recovery`),
        // or a shared item that is not this original's own.
        let mut legacy = expired.clone();
        legacy.from.agent_session_id = "muxa:peer-recovery".into();
        legacy.from.pane = "muxa-recovery".into();
        let mut second = original("b", "stopped").await;
        second.interruption.as_mut().unwrap().action_request_id = Some(expired.id.clone());
        for (row, parent) in [(&legacy, &parent), (&expired, &second)] {
            assert!(!restorable_expired_recovery_item(
                row,
                parent.interruption.as_ref().unwrap()
            ));
            assert_eq!(parent.recovery_state(Some(row)), RecoveryState::Closed);
        }
        // An answer still outranks everything.
        let mut answered = expired.clone();
        answered.reply = Some(reply());
        assert_eq!(
            parent.recovery_state(Some(&answered)),
            RecoveryState::Answered
        );
    }

    /// An expired, unanswered daemon item offers no retire preview before
    /// the reconciler restores it, and reads open after the real restore.
    #[tokio::test]
    async fn an_expired_daemon_item_is_restored_not_retired() {
        use crate::event::RateLimitScope;
        let store = CollaborationStore::in_memory(CollaborationOptions::default());
        let (sender, mut coordinator) = agent("%1", "sender").await;
        let (recipient, mut peer) = agent("%2", "peer").await;
        let id = store
            .create(
                sender,
                recipient.clone(),
                NewRequest {
                    body: "one".into(),
                    ..NewRequest::default()
                },
            )
            .await
            .unwrap()
            .id;
        store.claim_for(&recipient).await.unwrap();
        peer.state = crate::AgentState::Error;
        peer.rate_limit_scope = Some(RateLimitScope::FiveHour);
        coordinator.state = crate::AgentState::Error;
        let agents = [coordinator, peer];
        // As the generated-rows test: the second pass mints and links.
        store.reconcile_peer_interruptions(&agents).await.unwrap();
        store.reconcile_peer_interruptions(&agents).await.unwrap();
        let link = store.requests.read().await[&id]
            .interruption
            .as_ref()
            .and_then(|i| i.action_request_id.clone())
            .expect("the reconciler linked a recovery item");

        // Older bulk expiry retired the unanswered item.
        store.requests.write().await.get_mut(&link).unwrap().status = RequestStatus::Expired;
        let rows = store.requests.read().await.clone();
        let (parent, item) = (&rows[&id], &rows[&link]);
        assert!(parent.retirable_original());
        let before = parent.recovery_state(Some(item));
        assert_eq!(before, RecoveryState::Unverified);
        assert_eq!(parent.recovery_guidance(before), RecoveryGuidance::Inspect);

        store.reconcile_peer_interruptions(&agents).await.unwrap();
        let rows = store.requests.read().await.clone();
        let (parent, item) = (&rows[&id], &rows[&link]);
        assert_eq!(item.status, RequestStatus::Queued);
        let after = parent.recovery_state(Some(item));
        assert_eq!(after, RecoveryState::Open);
        assert_eq!(parent.recovery_guidance(after), RecoveryGuidance::Answer);
    }

    #[tokio::test]
    async fn answers_on_the_item_or_the_parent_are_answered() {
        let mut parent = original("b", "stopped").await;
        let mut answered = action(&parent);
        answered.reply = Some(reply());
        answered.status = RequestStatus::Completed;
        assert_eq!(
            parent.recovery_state(Some(&answered)),
            RecoveryState::Answered
        );
        // The decision the daemon copied onto the original suffices alone.
        parent.interruption.as_mut().unwrap().decision = Some(reply());
        assert_eq!(parent.recovery_state(None), RecoveryState::Answered);
        assert_eq!(
            parent.recovery_state(Some(&action(&parent))),
            RecoveryState::Answered
        );
    }

    #[tokio::test]
    async fn missing_or_unrelated_items_are_unverified_never_open() {
        let parent = original("b", "stopped").await;
        assert_eq!(parent.recovery_state(None), RecoveryState::Unverified);

        let mut other_id = action(&parent);
        other_id.id = "action-other".into();
        assert_eq!(
            parent.recovery_state(Some(&other_id)),
            RecoveryState::Unverified
        );

        // Same id, but an agent's own console question.
        let mut foreign = action(&parent);
        foreign.from = participant("sender");
        assert_eq!(
            parent.recovery_state(Some(&foreign)),
            RecoveryState::Unverified
        );

        // Same id and sender, about a different original and recipient.
        let unrelated_parent = original("c", "stopped").await;
        let mut unrelated = action(&unrelated_parent);
        unrelated.id = action(&parent).id;
        assert_eq!(
            parent.recovery_state(Some(&unrelated)),
            RecoveryState::Unverified
        );

        // Shaped as a recovery item but not addressed to a person.
        let mut not_human = action(&parent);
        not_human.human_action = None;
        assert_eq!(
            parent.recovery_state(Some(&not_human)),
            RecoveryState::Unverified
        );

        // Linked, open, but not something a person can answer.
        let mut notice = action(&parent);
        notice.kind = RequestKind::Notice;
        assert_eq!(
            parent.recovery_state(Some(&notice)),
            RecoveryState::Unverified
        );
    }

    #[tokio::test]
    async fn only_the_daemons_exact_service_identity_is_a_recovery_item() {
        let parent = original("b", "stopped").await;
        // The legacy muxa service is still the daemon's own.
        let mut muxa = action(&parent);
        muxa.from.agent_session_id = "muxa:peer-recovery".into();
        muxa.from.pane = "muxa-recovery".into();
        assert_eq!(parent.recovery_state(Some(&muxa)), RecoveryState::Open);

        // Each partial imitation of the service identity is not.
        let malformed: [fn(&mut CollaborationRequest); 8] = [
            |a| a.from.pane = "%7".into(),
            |a| a.from.pane = "muxa-recovery".into(), // tend session, muxa pane
            |a| a.from.agent_kind = AgentKind::Codex,
            |a| a.from.console = true,
            |a| a.to.console = false,
            |a| a.parent_request_id = None,
            |a| a.human_action = Some(HumanAction::Approval),
            |a| a.kind = RequestKind::Task,
        ];
        for (i, mutate) in malformed.into_iter().enumerate() {
            let mut fake = action(&parent);
            mutate(&mut fake);
            assert_eq!(
                parent.recovery_state(Some(&fake)),
                RecoveryState::Unverified,
                "case {i}"
            );
        }
        // IPC provenance means an agent created it, whatever it claims.
        let mut ipc = action(&parent);
        ipc.provenance = Some(
            serde_json::from_value(serde_json::json!({
                "client_kind": "mcp", "origin_match": "matched"
            }))
            .unwrap(),
        );
        assert_eq!(parent.recovery_state(Some(&ipc)), RecoveryState::Unverified);
    }

    #[tokio::test]
    async fn a_managed_closure_or_supersession_is_never_open() {
        let parent = original("b", "stopped").await;
        let mut closed = action(&parent);
        closed.system_ask.as_mut().unwrap().closed = Some(SystemAskClosure {
            reason: SystemAskCloseReason::Collapsed,
            at: closed.created_at,
            by: SystemAskCloser::Daemon,
            into: Some("action-newer".into()),
            subject_gone: None,
        });
        // Status not yet caught up (queued) still reads closed.
        assert_eq!(parent.recovery_state(Some(&closed)), RecoveryState::Closed);
        closed.status = RequestStatus::Cancelled;
        assert_eq!(parent.recovery_state(Some(&closed)), RecoveryState::Closed);

        let mut superseded = action(&parent);
        superseded.superseded_by = Some("other".into());
        assert_eq!(
            parent.recovery_state(Some(&superseded)),
            RecoveryState::Unverified
        );
    }

    #[tokio::test]
    async fn a_shared_item_joins_only_its_external_partition() {
        let first = original("b", "stopped").await;
        let mut second = original("b", "stopped").await;
        let mut shared = action(&first);
        second.interruption.as_mut().unwrap().action_request_id = Some(shared.id.clone());
        assert_eq!(second.recovery_state(Some(&shared)), RecoveryState::Open);
        // An external item for the same session and room does not join an
        // ordinary original by subject...
        shared.system_ask.as_mut().unwrap().external = true;
        assert_eq!(
            second.recovery_state(Some(&shared)),
            RecoveryState::Unverified
        );
        // ...but its own original and listed covers still link.
        assert_eq!(first.recovery_state(Some(&shared)), RecoveryState::Open);
        shared.system_ask.as_mut().unwrap().covers = vec![second.id.clone()];
        assert_eq!(second.recovery_state(Some(&shared)), RecoveryState::Open);
        // An empty subject never matches by subject.
        let mut blank = action(&first);
        blank.system_ask.as_mut().unwrap().subject_session = String::new();
        let mut unnamed = second.clone();
        unnamed.to.agent_session_id = String::new();
        unnamed.interruption.as_mut().unwrap().action_request_id = Some(blank.id.clone());
        assert_eq!(
            unnamed.recovery_state(Some(&blank)),
            RecoveryState::Unverified
        );
    }

    async fn agent(pane: &str, session: &str) -> (Participant, crate::Agent) {
        use crate::event::{AgentEvent, AgentId};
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
                at: time::OffsetDateTime::now_utc(),
            })
            .await;
        let agent = store.snapshot().await.remove(0);
        let participant = serde_json::from_value(serde_json::json!({
            "launch_purpose":"worker", "agent_kind":"codex", "agent_session_id":session,
            "pane":pane, "socket":"default",
            "room":{"host":"tmux","socket":"default","window_id":"@1"}, "state":"working"
        }))
        .unwrap();
        (participant, agent)
    }

    /// No false negative on what the reconciler actually writes: its own
    /// item, the second original it joins by subject, body-free views.
    #[tokio::test]
    async fn real_generated_rows_classify_open_body_free() {
        use crate::event::RateLimitScope;
        let store = CollaborationStore::in_memory(CollaborationOptions::default());
        let (sender, mut coordinator) = agent("%1", "sender").await;
        let (recipient, mut peer) = agent("%2", "peer").await;
        let mut ids = Vec::new();
        for body in ["one", "two"] {
            let request = store
                .create(
                    sender.clone(),
                    recipient.clone(),
                    NewRequest {
                        body: body.into(),
                        ..NewRequest::default()
                    },
                )
                .await
                .unwrap();
            ids.push(request.id);
        }
        store.claim_for(&recipient).await.unwrap();
        peer.state = crate::AgentState::Error;
        peer.rate_limit_scope = Some(RateLimitScope::FiveHour);
        coordinator.state = crate::AgentState::Error;
        let agents = [coordinator, peer];
        store.reconcile_peer_interruptions(&agents).await.unwrap();
        store.reconcile_peer_interruptions(&agents).await.unwrap();
        let rows = store.requests.read().await.clone();
        let mut open = 0;
        for id in &ids {
            let parent = &rows[id];
            if !parent.peer_interrupted() {
                continue; // the second may still be queued, not delivered
            }
            let link = parent
                .interruption
                .as_ref()
                .and_then(|i| i.action_request_id.clone())
                .expect("the reconciler linked a recovery item");
            let mut action = rows[&link].clone();
            assert_eq!(system_ask_kind(&action), Some(SystemAskKind::Recovery));
            assert_eq!(
                parent.recovery_state(Some(&action)),
                RecoveryState::Open,
                "{id}"
            );
            action.body.clear();
            assert_eq!(
                parent.recovery_state(Some(&action)),
                RecoveryState::Open,
                "{id}"
            );
            open += 1;
        }
        assert!(open >= 1, "{rows:#?}");
    }

    #[tokio::test]
    async fn unlinked_and_inactive_rows() {
        let mut parent = original("b", "stopped").await;
        let linked = action(&parent);
        parent.interruption.as_mut().unwrap().action_request_id = Some(String::new());
        assert_eq!(
            parent.recovery_state(Some(&linked)),
            RecoveryState::Unlinked
        );
        parent.interruption.as_mut().unwrap().action_request_id = None;
        assert_eq!(
            parent.recovery_state(Some(&linked)),
            RecoveryState::Unlinked
        );

        // Terminal originals and ended episodes are inactive.
        let mut done = original("b", "stopped").await;
        done.status = RequestStatus::Completed;
        assert_eq!(
            done.recovery_state(Some(&action(&done))),
            RecoveryState::Inactive
        );
        assert_eq!(done.recovery_kind(), None);
        let mut recovered = original("b", "stopped").await;
        recovered.interruption.as_mut().unwrap().active = false;
        assert_eq!(recovered.recovery_state(None), RecoveryState::Inactive);

        // The item mirrors the episode but is not the interrupted original.
        let mut mirror = action(&original("b", "stopped").await);
        mirror.interruption = original("b", "stopped").await.interruption;
        assert_eq!(mirror.recovery_state(None), RecoveryState::Inactive);
        assert_eq!(mirror.recovery_kind(), None);
    }

    #[tokio::test]
    async fn a_shared_item_answers_for_every_original_it_covers() {
        let first = original("b", "stopped").await;
        let mut second = original("b", "stopped").await;
        let shared = action(&first);
        second.interruption.as_mut().unwrap().action_request_id = Some(shared.id.clone());
        // Joined by subject before `covers` caught up.
        assert_eq!(second.recovery_state(Some(&shared)), RecoveryState::Open);
        // Listed in `covers`, even when the subject no longer matches.
        let mut covering = shared.clone();
        covering.system_ask.as_mut().unwrap().subject_session = "elsewhere".into();
        assert_eq!(
            second.recovery_state(Some(&covering)),
            RecoveryState::Unverified
        );
        covering.system_ask.as_mut().unwrap().covers = vec![second.id.clone()];
        assert_eq!(second.recovery_state(Some(&covering)), RecoveryState::Open);
        // Another room's item for the same session does not cover it.
        let mut other_room = shared.clone();
        other_room.to.room.window_id = "@9".into();
        assert_eq!(
            second.recovery_state(Some(&other_room)),
            RecoveryState::Unverified
        );
        // A legacy item without managed state links only by parent.
        let mut legacy = shared;
        legacy.system_ask = None;
        assert_eq!(first.recovery_state(Some(&legacy)), RecoveryState::Open);
        assert_eq!(
            second.recovery_state(Some(&legacy)),
            RecoveryState::Unverified
        );
    }

    #[tokio::test]
    async fn kinds_match_the_review_backlog() {
        let binding = original("b", "binding_unavailable").await;
        assert_eq!(
            binding.recovery_kind(),
            Some(RecoveryKind::BindingUnavailable)
        );
        let mut launch = original("b", LAUNCH_CLOSED_AFTER_WAKE).await;
        assert_eq!(launch.recovery_kind(), Some(RecoveryKind::Other), "claimed");
        launch.status = RequestStatus::Queued;
        assert_eq!(
            launch.recovery_kind(),
            Some(RecoveryKind::WorkerLaunchClosed)
        );
        let stopped = original("b", "stopped").await;
        assert_eq!(stopped.recovery_kind(), Some(RecoveryKind::Other));
    }

    #[tokio::test]
    async fn guidance_answers_only_a_verified_open_active_original() {
        let parent = original("b", "stopped").await;
        let open = parent.recovery_state(Some(&action(&parent)));
        assert_eq!(parent.recovery_guidance(open), RecoveryGuidance::Answer);
        for state in [
            RecoveryState::Inactive,
            RecoveryState::Unlinked,
            RecoveryState::Unverified,
        ] {
            assert_eq!(parent.recovery_guidance(state), RecoveryGuidance::Inspect);
        }
        // A stale Open handed in for a row no longer interrupted.
        let mut ended = parent.clone();
        ended.interruption.as_mut().unwrap().active = false;
        assert_eq!(
            ended.recovery_guidance(RecoveryState::Open),
            RecoveryGuidance::Inspect
        );
    }

    #[tokio::test]
    async fn guidance_previews_retirement_only_for_an_eligible_original() {
        use crate::collaboration::{WakeDeliveryState, WorkMode};
        let mut parent = original("b", "stopped").await;
        parent.interruption.as_mut().unwrap().decision = Some(reply());
        let answered = parent.recovery_state(None);
        assert_eq!(answered, RecoveryState::Answered);
        assert_eq!(
            parent.recovery_guidance(answered),
            RecoveryGuidance::RetirePreview
        );
        assert_eq!(
            parent.recovery_guidance(RecoveryState::Closed),
            RecoveryGuidance::RetirePreview
        );
        // Body-free view: same guidance.
        let mut metadata = parent.clone();
        metadata.omit_list_bodies();
        assert_eq!(
            metadata.recovery_guidance(answered),
            RecoveryGuidance::RetirePreview
        );

        // Each disqualifier `retire` enforces reads Inspect.
        let disqualified: [fn(&mut CollaborationRequest); 7] = [
            |r| r.wake_delivery = Some(WakeDeliveryState::Prepared),
            |r| r.human_action = Some(HumanAction::Approval),
            |r| r.to.console = true,
            |r| r.from.agent_session_id = "tend:peer-recovery".into(),
            |r| r.kind = RequestKind::Notice,
            |r| r.expects_reply = false,
            |r| r.status = RequestStatus::Cancelled,
        ];
        for (i, mutate) in disqualified.into_iter().enumerate() {
            let mut row = parent.clone();
            mutate(&mut row);
            assert!(!row.retirable_original(), "case {i}");
            assert_eq!(
                row.recovery_guidance(answered),
                RecoveryGuidance::Inspect,
                "case {i}"
            );
        }
        // The recovery item itself is never retire-previewed.
        assert_eq!(
            action(&parent).recovery_guidance(RecoveryState::Closed),
            RecoveryGuidance::Inspect
        );

        // Execute holds are inspected, with or without a scope.
        let mut execute = parent.clone();
        execute.work_mode = WorkMode::Execute;
        for scope in [None, Some(vec!["src".to_string()])] {
            execute.execute_scope = scope;
            for state in [RecoveryState::Answered, RecoveryState::Closed] {
                assert_eq!(
                    execute.recovery_guidance(state),
                    RecoveryGuidance::InspectHold
                );
            }
        }
        // An in-flight wake still outranks the hold review.
        execute.wake_delivery = Some(WakeDeliveryState::Prepared);
        assert_eq!(
            execute.recovery_guidance(answered),
            RecoveryGuidance::Inspect
        );
    }

    #[test]
    fn states_serialize_snake_case() {
        assert_eq!(
            serde_json::to_value(RecoveryGuidance::InspectHold).unwrap(),
            "inspect_hold"
        );
        assert_eq!(
            serde_json::to_value(RecoveryState::Unverified).unwrap(),
            "unverified"
        );
        assert_eq!(
            serde_json::to_value(RecoveryKind::WorkerLaunchClosed).unwrap(),
            "worker_launch_closed"
        );
    }
}
