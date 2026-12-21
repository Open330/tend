//! `[collaboration] expire_queued_after`: tend expires requests that sat
//! `Queued` (never claimed) past a bounded age, so a mailbox does not keep
//! months of notices nobody will take. Only what the operator's own `tend
//! msg expire` would expire is touched: human decisions, interrupted
//! originals and execute reservations are left for their own reviewed
//! closes, and a claimed request is never expired. Each row records why, and
//! a sender owed an answer (a request expecting a reply, or one the user
//! authorized) gets the expiry as its terminal reply, so it is told rather
//! than left waiting.

use std::sync::atomic::Ordering;

use time::OffsetDateTime;

use super::{
    CollaborationError, CollaborationReply, CollaborationRequest, CollaborationStore, Participant,
    RequestStatus,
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
        && !request.peer_interrupted()
        && !super::hold_review::is_execute_hold(request)
        // Held for a protected session's review: its decision card is open.
        && !request.review_held()
        && !request.to.console
        && !request.to.is_external()
        && !request.from.is_external()
        && request.system_ask.is_none()
}

fn reason(after: time::Duration) -> String {
    format!(
        "queued and never claimed for longer than [collaboration] expire_queued_after ({})",
        crate::automation::render_duration(after)
    )
}

/// Whether `request` was expired by [`CollaborationStore::expire_stale_queued`]:
/// its reply is tend's notice, not an answer, so it does not hold the thread
/// back from retention once that is due.
#[must_use]
pub fn is_queue_expiry(request: &CollaborationRequest) -> bool {
    request.status == RequestStatus::Expired
        && request.reply.as_ref().is_some_and(|reply| {
            reply.status == RequestStatus::Expired && reply.body.starts_with(QUEUE_EXPIRED_PREFIX)
        })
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
                request.append_update(
                    Participant::console(request.from.room.clone()),
                    format!("{QUEUE_EXPIRED_PREFIX}{why}"),
                    now,
                );
                // A sender waiting on an answer, or one the user told to
                // deliver this, is told: the expiry is its terminal reply.
                if (request.expects_reply || request.user_authorized)
                    && !request.from.console
                    && request.reply.is_none()
                {
                    request.reply = Some(CollaborationReply {
                        status: RequestStatus::Expired,
                        body: format!("{QUEUE_EXPIRED_PREFIX}{why}"),
                        report: None,
                        operator_approval: None,
                        artifacts: Vec::new(),
                        at: now,
                        submission: None,
                    });
                }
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
    async fn expires_only_old_unclaimed_requests_and_tells_owed_senders() {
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
        assert_eq!(expired.len(), 3, "{ids:?}");
        assert!(
            !ids.contains(&claimed.id.as_str()),
            "a claim is never expired"
        );
        for request in &expired {
            assert_eq!(request.status, RequestStatus::Expired);
            assert!(request
                .updates
                .iter()
                .any(|u| u.author.console && u.body.starts_with(QUEUE_EXPIRED_PREFIX)));
        }
        let by_id = |id: &str| expired.iter().find(|r| r.id == id).unwrap().clone();
        assert!(
            by_id(&notice.id).reply.is_none(),
            "a one-way notice owes nobody"
        );
        for owed in [&ask.id, &authorized.id] {
            let row = by_id(owed);
            assert_eq!(row.reply.as_ref().unwrap().status, RequestStatus::Expired);
            assert!(row.reply_wake_owed(), "the sender is woken with the expiry");
            assert!(is_queue_expiry(&row));
        }
        assert!(!is_queue_expiry(&by_id(&notice.id)));
        // Health counts the expiry as expired, not as an answer.
        let week = &store.health().await.unwrap().weekly_outcomes[0];
        assert_eq!((week.expired, week.replied), (1, 0), "{week:?}");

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
}
