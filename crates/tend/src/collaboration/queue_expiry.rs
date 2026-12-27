//! `[collaboration] expire_queued_after`: tend expires requests that sat
//! `Queued` (never claimed) past a bounded age, so a mailbox does not keep
//! months of notices nobody will take. Only what the operator's own `tend
//! msg expire` would expire is touched: human decisions, interrupted
//! originals and execute reservations are left for their own reviewed
//! closes, and a claimed request is never expired. Nor is one the user
//! authorized: it is the user's to close, so it stays for `tend msg expire`.
//! The one addition: an interrupted original that nobody was asked about
//! ([`interrupted_with_no_way_out`]).
//! Each expired row records why in a console update; its sender sees it
//! `expired` (a `tend msg wait` on it returns), as with `tend msg expire`.

use std::sync::atomic::Ordering;

use time::OffsetDateTime;

use super::{
    CollaborationError, CollaborationRequest, CollaborationStore, Participant, RequestStatus,
    WorkMode,
};

/// The default of `[collaboration] expire_queued_after`.
pub const EXPIRE_QUEUED_AFTER: time::Duration = time::Duration::days(7);

/// The prefix of the console update an automatic expiry records.
pub const QUEUE_EXPIRED_PREFIX: &str = "expired by tend: ";

/// Whether tend may expire `request` by age alone. The same gates as the
/// operator's `expire_queued_filtered`, plus rows with a lifecycle of their
/// own: console-addressed items, external endpoints and tend's own asks.
fn expirable(request: &CollaborationRequest, cutoff: OffsetDateTime) -> bool {
    request.status == RequestStatus::Queued
        && request.claimed_at.is_none()
        && request.created_at < cutoff
        && !request.needs_human_response()
        && (!request.peer_interrupted() || interrupted_with_no_way_out(request))
        && !super::hold_review::is_execute_hold(request)
        // Held for a protected session's review: its decision card is open.
        && !request.review_held()
        && !request.to.console
        && !request.to.is_external()
        && !request.from.is_external()
        && request.system_ask.is_none()
        && !request.user_authorized
}

/// A read-only question to a session that stopped before it was shown any of
/// it, with no recovery item for a person and no decision on it. An
/// interrupted original is otherwise left alone because its item decides;
/// with none (its sender acknowledged the interruption) and a recipient that
/// never comes back, it would stay queued for good.
///
/// Read from the work mode, not from what it reserves: a request that may
/// edit is never expired here, also one that holds no reservation. A capped
/// or failed recipient is expected back, so only `stopped` counts, and a
/// recipient that is gone with only a stranger in its window id.
fn interrupted_with_no_way_out(request: &CollaborationRequest) -> bool {
    let shown = request.notified_at.is_some()
        || request.wake_delivery.is_some()
        || request.wake_prompt_observed_at.is_some()
        || request
            .turn_offer
            .as_ref()
            .is_some_and(|offer| offer.latest_offer_at().is_some());
    request.work_mode == WorkMode::ReadOnly
        && !shown
        && request.interruption.as_ref().is_some_and(|info| {
            (info.reason == "stopped"
                || info.reason == super::undelivered::RECIPIENT_WINDOW_UNCONFIRMED)
                && info.decision.is_none()
                && info.action_request_id.as_deref().is_none_or(str::is_empty)
        })
}

fn reason(after: time::Duration) -> String {
    format!(
        "queued and never claimed for longer than [collaboration] expire_queued_after ({})",
        crate::automation::render_duration(after)
    )
}

impl CollaborationStore {
    /// Set `[collaboration] expire_queued_after`. `None` is off.
    pub fn set_expire_queued_after(&self, after: Option<time::Duration>) {
        let seconds = after.map_or(0, |after| after.whole_seconds().max(1).unsigned_abs());
        self.expire_queued_after.store(seconds, Ordering::SeqCst);
    }

    #[must_use]
    pub fn expire_queued_after(&self) -> Option<time::Duration> {
        match self.expire_queued_after.load(Ordering::SeqCst) {
            0 => None,
            seconds => Some(time::Duration::seconds(
                i64::try_from(seconds).unwrap_or(i64::MAX),
            )),
        }
    }

    /// Expire every request queued and unclaimed past `expire_queued_after`,
    /// as of `now`, and return them. Nothing while the setting is off.
    pub async fn expire_stale_queued(
        &self,
        now: OffsetDateTime,
    ) -> Result<Vec<CollaborationRequest>, CollaborationError> {
        // Collaboration switched off is not a failure to report hourly.
        if !self.opts.enabled {
            return Ok(Vec::new());
        }
        self.ensure_enabled()?;
        let Some(after) = self.expire_queued_after() else {
            return Ok(Vec::new());
        };
        let Some(cutoff) = now.checked_sub(after) else {
            return Ok(Vec::new());
        };
        let _transaction = self.transaction_lock.lock().await;
        let why = reason(after);
        let mut expired: Vec<CollaborationRequest> = self
            .requests
            .read()
            .await
            .values()
            .filter(|request| expirable(request, cutoff))
            .map(|request| {
                let mut request = request.clone();
                request.status = RequestStatus::Expired;
                // Its episode ends with it, as when it is retired.
                if let Some(info) = &mut request.interruption {
                    info.active = false;
                }
                request.append_update(
                    Participant::console(request.from.room.clone()),
                    format!("{QUEUE_EXPIRED_PREFIX}{why}"),
                    now,
                );
                request
            })
            .collect();
        if expired.is_empty() {
            return Ok(expired);
        }
        expired.sort_by_key(|request| request.created_at);
        self.commit_request_rows(&expired).await?;
        self.publish_change();
        Ok(expired)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::collaboration::{CollaborationOptions, NewRequest, RequestKind};

    fn participant(pane: &str, session: &str) -> Participant {
        serde_json::from_value(serde_json::json!({
            "agent_kind": "codex", "agent_session_id": session, "pane": pane,
            "room": {"host": "tmux", "window_id": "@1"}, "state": "idle",
        }))
        .unwrap()
    }

    #[tokio::test]
    async fn expires_only_old_unclaimed_requests_visibly_to_the_sender() {
        let store = CollaborationStore::in_memory(CollaborationOptions::default());
        store.set_expire_queued_after(Some(EXPIRE_QUEUED_AFTER));
        let sender = participant("%1", "sender");
        let recipient = participant("%2", "recipient");
        let other = participant("%3", "other");
        let send = |to: &Participant, kind, expects_reply, user_authorized| {
            let (store, sender, to) = (&store, sender.clone(), to.clone());
            async move {
                store
                    .create(
                        sender,
                        to,
                        NewRequest {
                            body: "hello".into(),
                            kind,
                            expects_reply,
                            user_authorized,
                            ..NewRequest::default()
                        },
                    )
                    .await
                    .unwrap()
            }
        };
        let notice = send(&recipient, RequestKind::Notice, false, false).await;
        let ask = send(&recipient, RequestKind::Question, true, false).await;
        let authorized = send(&recipient, RequestKind::Notice, false, true).await;
        let claimed = send(&other, RequestKind::Question, true, false).await;
        let taken = store.claim_by_id(&other, &claimed.id).await.unwrap();
        assert_eq!(taken.status, RequestStatus::Claimed);

        let now = OffsetDateTime::now_utc();
        assert!(
            store.expire_stale_queued(now).await.unwrap().is_empty(),
            "nothing is old enough yet"
        );

        let later = now + EXPIRE_QUEUED_AFTER + time::Duration::hours(1);
        let expired = store.expire_stale_queued(later).await.unwrap();
        let ids: Vec<_> = expired.iter().map(|r| r.id.as_str()).collect();
        assert_eq!(ids, [notice.id.as_str(), ask.id.as_str()]);
        for request in &expired {
            assert_eq!(request.status, RequestStatus::Expired);
            assert!(request.reply.is_none(), "nobody answered it");
            assert!(request
                .updates
                .iter()
                .any(|u| u.author.console && u.body.starts_with(QUEUE_EXPIRED_PREFIX)));
        }
        let outbox = store
            .list_for(
                &sender,
                crate::collaboration::RequestMailbox::Sent,
                crate::collaboration::MailboxScope::Caller,
            )
            .await
            .unwrap();
        let status = |id: &str| outbox.iter().find(|r| r.id == id).unwrap().status;
        assert_eq!(
            status(&ask.id),
            RequestStatus::Expired,
            "the sender sees it"
        );
        assert_eq!(
            status(&authorized.id),
            RequestStatus::Queued,
            "a user-authorized request is the user's to close"
        );
        assert_eq!(
            status(&claimed.id),
            RequestStatus::Claimed,
            "a claim is never expired"
        );

        store.set_expire_queued_after(None);
        let much_later = later + time::Duration::days(365);
        assert!(store
            .expire_stale_queued(much_later)
            .await
            .unwrap()
            .is_empty());
    }

    #[tokio::test]
    async fn a_request_held_for_protected_review_is_not_expired() {
        let store = CollaborationStore::in_memory(CollaborationOptions::default());
        let mut held = store
            .create(
                participant("%1", "sender"),
                participant("%2", "primary"),
                NewRequest {
                    body: "held".into(),
                    ..NewRequest::default()
                },
            )
            .await
            .unwrap();
        let later = held.created_at + EXPIRE_QUEUED_AFTER + time::Duration::hours(1);
        assert!(
            expirable(&held, later),
            "an ordinary row past the bound expires"
        );
        held.protected_review = Some(crate::collaboration::protected_review::Route::Held);
        assert!(
            !expirable(&held, later),
            "its review card would close as ParentClosed"
        );
    }

    #[tokio::test]
    async fn an_interrupted_request_expires_only_when_nothing_else_can_close_it() {
        let store = CollaborationStore::in_memory(CollaborationOptions::default());
        let mut stuck = store
            .create(
                participant("%1", "sender"),
                participant("%2", "stopped"),
                NewRequest {
                    body: "question".into(),
                    kind: RequestKind::Question,
                    expects_reply: true,
                    ..NewRequest::default()
                },
            )
            .await
            .unwrap();
        let now = stuck.created_at;
        let later = now + EXPIRE_QUEUED_AFTER + time::Duration::hours(1);
        stuck.interruption = Some(
            serde_json::from_value(serde_json::json!({
                "request_id": stuck.id, "reason": "stopped", "active": true,
                "observed_at": now
                    .format(&time::format_description::well_known::Rfc3339)
                    .unwrap(),
            }))
            .unwrap(),
        );
        assert!(stuck.peer_interrupted());
        assert!(expirable(&stuck, later), "no item, no decision, never sent");
        assert!(!expirable(&stuck, now), "not before the bound");

        let mut linked = stuck.clone();
        linked.interruption.as_mut().unwrap().action_request_id = Some("req_item".into());
        assert!(!expirable(&linked, later), "its recovery item decides");

        let mut reached = stuck.clone();
        reached.notified_at = Some(now);
        assert!(!expirable(&reached, later), "its delivery is uncertain");

        let mut offered = stuck.clone();
        offered.turn_offer = Some(
            serde_json::from_value(serde_json::json!({ "first_offer_at": now
                .format(&time::format_description::well_known::Rfc3339)
                .unwrap() }))
            .unwrap(),
        );
        assert!(!expirable(&offered, later), "its recipient saw the body");

        let mut capped = stuck.clone();
        capped.interruption.as_mut().unwrap().reason = "rate_limited".into();
        assert!(!expirable(&capped, later), "its recipient comes back");

        let mut execute = stuck.clone();
        execute.work_mode = WorkMode::Execute;
        assert!(!expirable(&execute, later), "a hold has its own review");
        execute.allow_path_overlap = true;
        assert!(
            !crate::collaboration::hold_review::is_execute_hold(&execute),
            "reserves nothing"
        );
        assert!(!expirable(&execute, later), "but it may still edit");

        stuck.user_authorized = true;
        assert!(!expirable(&stuck, later), "the user's to close");
    }

    async fn agent(pane: &str, session: &str, state: crate::AgentState) -> crate::Agent {
        let store = crate::state::Store::shared();
        store
            .apply(&crate::AgentEvent::Started {
                id: crate::AgentId {
                    kind: crate::AgentKind::Codex,
                    session_id: session.into(),
                    surface: None,
                    pane: Some(pane.into()),
                    tmux_socket: None,
                    cwd: None,
                },
                at: OffsetDateTime::now_utc(),
            })
            .await;
        let mut agent = store.snapshot().await.remove(0);
        agent.state = state;
        agent
    }

    /// Through the reconciler, not a hand-built row: while the
    /// stopped recipient's request has no item yet (the sender still has its
    /// grace) it expires; once a person is asked, it is left to them.
    #[tokio::test]
    async fn a_stopped_recipients_request_expires_unless_a_person_was_asked() {
        use crate::AgentState::{Stopped, Working};
        let peer = agent("%2", "peer", Stopped).await;
        for (sender_state, expires) in [(Working, true), (Stopped, false)] {
            let store = CollaborationStore::in_memory(CollaborationOptions::default());
            store.set_expire_queued_after(Some(EXPIRE_QUEUED_AFTER));
            let sender = participant("%1", "sender");
            let request = store
                .create(
                    sender.clone(),
                    participant("%2", "peer"),
                    NewRequest {
                        body: "question".into(),
                        kind: RequestKind::Question,
                        expects_reply: true,
                        ..NewRequest::default()
                    },
                )
                .await
                .unwrap();
            let agents = [agent("%1", "sender", sender_state).await, peer.clone()];
            store.reconcile_peer_interruptions(&agents).await.unwrap();
            let row = store.get_for(&sender, &request.id).await.unwrap();
            assert!(row.peer_interrupted());
            let item = &row.interruption.as_ref().unwrap().action_request_id;
            assert_eq!(item.is_none(), expires);

            let later = OffsetDateTime::now_utc() + EXPIRE_QUEUED_AFTER + time::Duration::hours(1);
            let expired = store.expire_stale_queued(later).await.unwrap();
            assert_eq!(expired.iter().any(|r| r.id == request.id), expires);
            if expires {
                let row = store.get_for(&sender, &request.id).await.unwrap();
                assert_eq!(row.status, RequestStatus::Expired);
                assert!(!row.interruption.unwrap().active, "its episode ended");
            }
        }
    }
}
