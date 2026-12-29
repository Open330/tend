//! Desktop warnings that an outbound approval is about to expire, for an owner
//! with no dashboard open. Run by the relay's own loop, and only when the
//! desktop notifier is on (`[notifier]`): without it nothing here is built.
//!
//! An approval warns once at each of [`STAGES`], for its engagement's current
//! deadline, and only at the most urgent stage reached: one first seen with 20
//! minutes left does not also warn about 3 and 24 hours. The receipt is written
//! before the notice is posted, so a stop in between loses one notice rather
//! than repeating it after every restart.
use super::store::{AwaitingCard, Reminder};
use super::{relay_console, Engagement, Relay, OUTBOUND_SESSION};
use crate::notify::DesktopNotice;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// How long before the deadline to warn (seconds), the most urgent first.
const STAGES: [(i64, &str); 3] = [
    (30 * 60, "30 minutes"),
    (3 * 60 * 60, "3 hours"),
    (24 * 60 * 60, "24 hours"),
];
/// The relay wakes on every mailbox change; the approvals are read this often.
const SCAN_EVERY: Duration = Duration::from_secs(60);
/// A stuck notification service must not hold up the relay's sends.
const POST_TIMEOUT: Duration = Duration::from_secs(5);
const TITLE: &str = "tend: approval expiring";

pub(super) struct Reminders {
    notice: DesktopNotice,
    next: Option<Instant>,
}

impl Reminders {
    pub(super) fn new(notice: DesktopNotice) -> Self {
        Self { notice, next: None }
    }

    /// Warn about what is due at `now` (Unix seconds), at most once per
    /// [`SCAN_EVERY`] of the monotonic clock `at`.
    pub(super) async fn tick(&mut self, relay: &Relay, at: Instant, now: i64) {
        if self.next.is_some_and(|next| at < next) {
            return;
        }
        self.next = Some(at + SCAN_EVERY);
        let claimed = claim_due(relay, now).await;
        let Some(soonest) = claimed.iter().map(|reminder| reminder.stage).min() else {
            return;
        };
        if self.post(body(claimed.len(), soonest)).await {
            return;
        }
        for reminder in &claimed {
            if let Err(error) = relay.store.retry_reminder(reminder, now) {
                tracing::warn!(%error, row = %reminder.row_id, "an expiry warning's retry could not be recorded; it is not repeated");
            }
        }
    }

    /// Whether the notice is done with: posted, or possibly still to appear.
    async fn post(&self, body: String) -> bool {
        let notice = Arc::clone(&self.notice);
        let posting = tokio::task::spawn_blocking(move || notice(TITLE, &body));
        match tokio::time::timeout(POST_TIMEOUT, posting).await {
            Ok(Ok(Ok(()))) => true,
            Ok(Ok(Err(error))) => {
                tracing::warn!(%error, "an expiry warning could not be posted");
                false
            }
            Ok(Err(error)) => {
                tracing::warn!(%error, "posting an expiry warning failed");
                false
            }
            Err(_) => {
                tracing::warn!("the desktop did not confirm an expiry warning; it is not repeated");
                true
            }
        }
    }
}

/// Every warning due now, its receipt already written.
async fn claim_due(relay: &Relay, now: i64) -> Vec<Reminder> {
    let mut claimed = Vec::new();
    let cards = match relay.store.awaiting_cards() {
        Ok(cards) if cards.is_empty() => return claimed,
        Ok(cards) => cards,
        Err(error) => {
            tracing::warn!(%error, "the approvals about to expire could not be read");
            return claimed;
        }
    };
    let engagements = relay.external.engagements();
    for card in cards {
        let Some(reminder) = due(&card, &engagements, now) else {
            continue;
        };
        match claim(relay, &card, &reminder, now).await {
            Ok(true) => claimed.push(reminder),
            Ok(false) => {}
            Err(error) => {
                tracing::warn!(%error, row = %card.row_id, "an expiry warning's receipt could not be used; not warning");
            }
        }
    }
    claimed
}

/// The receipt is looked at first: most scans find it written, and need
/// nothing from the mailbox.
async fn claim(
    relay: &Relay,
    card: &AwaitingCard,
    reminder: &Reminder,
    now: i64,
) -> std::io::Result<bool> {
    Ok(relay.store.reminder_open(reminder, now)?
        && unanswered(relay, &card.approval_request_id).await
        && relay.store.claim_reminder(reminder, now)?)
}

/// The warning `card` has reached. `None` without a live engagement on record
/// that is the row's own: its deadline is then unknown, or no longer matters.
fn due(card: &AwaitingCard, engagements: &[Engagement], now: i64) -> Option<Reminder> {
    let engagement = engagements.iter().find(|e| {
        e.id == card.engagement_id
            && e.participant_id == card.participant_id
            && e.workspace_id == card.workspace_id
            && e.work_id == card.work_id
            && e.revoked_at.is_none()
    })?;
    Some(Reminder {
        row_id: card.row_id.clone(),
        expires_at: engagement.expires_at,
        stage: stage(engagement.expires_at.saturating_sub(now))?,
    })
}

/// The most urgent stage reached with `left` seconds to go.
fn stage(left: i64) -> Option<i64> {
    STAGES
        .iter()
        .map(|(within, _)| *within)
        .find(|within| left > 0 && left <= *within)
}

/// Whether the relay's own card still waits for the owner. One that cannot be
/// read is not warned about; the next scan reads it again.
async fn unanswered(relay: &Relay, approval_request_id: &str) -> bool {
    relay
        .collaboration
        .peek_for(&relay_console(), approval_request_id)
        .await
        .is_ok_and(|card| {
            card.from.agent_session_id == OUTBOUND_SESSION
                && card.needs_human_response()
                && card.reply.is_none()
        })
}

/// Counts and time only: a desktop may show it on a locked screen.
fn body(count: usize, soonest: i64) -> String {
    let within = STAGES
        .iter()
        .find(|(stage, _)| *stage == soonest)
        .map_or("24 hours", |&(_, label)| label);
    if count == 1 {
        format!("An approval waiting for you expires within {within}. Open the Tend dashboard to decide.")
    } else {
        format!("{count} approvals waiting for you expire soon, the first within {within}. Open the Tend dashboard to decide.")
    }
}

#[cfg(test)]
mod tests {
    // As in `external_work::tests`: boxing every call would hide the steps.
    #![allow(clippy::large_futures)]
    use super::super::store::Store;
    use super::super::{now_unix, Payload};
    use super::*;
    use crate::collaboration::{
        ApprovalCredential, ApprovalDecision, CollaborationOptions, CollaborationStore,
        OperatorApproval,
    };
    use crate::dashboard::external::{Action, InputLevel, ParticipantKind};
    use crate::dashboard::server::{AppState, DashboardRuntimeConfig};
    use crate::dashboard::DashboardConfig;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Mutex;

    const MINUTE: i64 = 60;
    const HOUR: i64 = 60 * MINUTE;

    /// Stands in for the desktop: nothing is ever posted from a test.
    #[derive(Default)]
    struct Desktop {
        posts: Mutex<Vec<String>>,
        down: AtomicBool,
    }

    impl Desktop {
        fn notice(self: &Arc<Self>) -> DesktopNotice {
            let desktop = Arc::clone(self);
            Arc::new(move |title, body| {
                desktop
                    .posts
                    .lock()
                    .unwrap()
                    .push(format!("{title}\n{body}"));
                if desktop.down.load(Ordering::SeqCst) {
                    return Err("no desktop".into());
                }
                Ok(())
            })
        }

        fn count(&self) -> usize {
            self.posts.lock().unwrap().len()
        }

        fn last(&self) -> String {
            self.posts.lock().unwrap().last().unwrap().clone()
        }
    }

    struct Env {
        relay: Relay,
        engagement: Engagement,
        /// The engagement's deadline.
        end: i64,
        desktop: Arc<Desktop>,
    }

    impl Env {
        fn new() -> Self {
            let state = AppState::new(
                crate::Store::shared(),
                Arc::new(DashboardConfig::loopback_default()),
                Arc::new(crate::tmux::scanner::PaneCache::new(Duration::from_secs(
                    60,
                ))),
                crate::session::PtySessionBackend::shared(),
            )
            .with_collaboration(CollaborationStore::in_memory(
                CollaborationOptions::default(),
            ))
            .with_proof_node("node-local");
            let relay = Relay::from_state(&state);
            let (participant, _) = relay
                .external
                .approve_participant("dots", ParticipantKind::Agent, "client-ref", &[7u8; 32])
                .unwrap()
                .unwrap();
            let end = now_unix() + 48 * HOUR;
            let engagement = relay
                .external
                .open_engagement(
                    &participant.id,
                    "local",
                    "ws",
                    "work-1",
                    end,
                    vec![Action::Converse, Action::TextResult],
                    InputLevel::Excerpts,
                    "owner-cli",
                )
                .unwrap()
                .unwrap();
            Self {
                relay,
                engagement,
                end,
                desktop: Arc::default(),
            }
        }

        /// A send that waits for the owner; its approval card's id.
        async fn ask(&self, objective: &str) -> String {
            let receipt = self
                .relay
                .propose(
                    &relay_console(),
                    &self.engagement,
                    "dots",
                    Payload::Assignment {
                        objective: objective.into(),
                        acceptance_criteria: vec!["Done".into()],
                        basis_revision: None,
                        inputs: Vec::new(),
                        brief: None,
                    },
                    None,
                )
                .await
                .unwrap();
            assert_eq!(receipt["state"], "awaiting_approval", "{receipt}");
            receipt["approval_request_id"].as_str().unwrap().to_owned()
        }

        /// One scan with `left` seconds to the deadline, as after a restart
        /// (nothing kept in memory); how many notices there are now.
        async fn scan(&self, left: i64) -> usize {
            Reminders::new(self.desktop.notice())
                .tick(&self.relay, Instant::now(), self.end - left)
                .await;
            self.desktop.count()
        }
    }

    #[test]
    fn only_the_most_urgent_stage_reached_is_due() {
        assert_eq!(stage(24 * HOUR + 1), None);
        assert_eq!(stage(24 * HOUR), Some(24 * HOUR));
        assert_eq!(stage(3 * HOUR + 1), Some(24 * HOUR));
        assert_eq!(stage(3 * HOUR), Some(3 * HOUR));
        assert_eq!(stage(30 * MINUTE), Some(30 * MINUTE));
        assert_eq!(stage(1), Some(30 * MINUTE));
        assert_eq!(stage(0), None);
        assert_eq!(stage(-1), None);
    }

    #[test]
    fn nothing_warns_unless_a_notifier_is_given() {
        assert!(DashboardRuntimeConfig::default().expiry_notice.is_none());
    }

    #[tokio::test]
    async fn each_stage_warns_once_and_says_nothing_about_the_work() {
        let env = Env::new();
        env.ask("Summarize the secret parser").await;
        assert_eq!(env.scan(25 * HOUR).await, 0);
        assert_eq!(env.scan(23 * HOUR).await, 1);
        assert_eq!(env.scan(22 * HOUR).await, 1);
        assert_eq!(env.scan(2 * HOUR).await, 2);
        assert_eq!(env.scan(HOUR).await, 2);
        assert_eq!(env.scan(20 * MINUTE).await, 3);
        assert_eq!(env.scan(MINUTE).await, 3);
        assert_eq!(env.scan(0).await, 3);
        for post in env.desktop.posts.lock().unwrap().iter() {
            for private in ["secret", "dots", "work-1", "xo_", "engagement"] {
                assert!(!post.contains(private), "{post}");
            }
        }
        assert!(env.desktop.last().contains("within 30 minutes"));
    }

    #[tokio::test]
    async fn a_late_start_warns_only_at_the_most_urgent_stage() {
        let env = Env::new();
        env.ask("One").await;
        assert_eq!(env.scan(20 * MINUTE).await, 1);
        assert_eq!(env.scan(19 * MINUTE).await, 1);
    }

    #[tokio::test]
    async fn approvals_due_together_share_one_notice() {
        let env = Env::new();
        env.ask("One").await;
        env.ask("Two").await;
        assert_eq!(env.scan(2 * HOUR).await, 1);
        let post = env.desktop.last();
        assert!(post.contains("2 approvals"), "{post}");
        assert!(post.contains("within 3 hours"), "{post}");
        assert_eq!(env.scan(HOUR).await, 1);
    }

    #[tokio::test]
    async fn an_answered_card_is_not_warned_about() {
        let env = Env::new();
        let card = env.ask("One").await;
        // The row itself still waits: the relay has not carried this out.
        env.relay
            .collaboration
            .reply_with_operator_approval(
                &relay_console(),
                &card,
                "Recorded.".into(),
                OperatorApproval {
                    decision: ApprovalDecision::Approved,
                    recorded_by: "owner".into(),
                    credential: ApprovalCredential::OperatorToken,
                    attested: None,
                },
            )
            .await
            .unwrap();
        assert_eq!(env.relay.store.awaiting_cards().unwrap().len(), 1);
        assert_eq!(env.scan(HOUR).await, 0);
    }

    #[tokio::test]
    async fn a_revoked_or_unknown_engagement_is_not_warned_about() {
        let env = Env::new();
        env.ask("One").await;
        env.relay
            .external
            .revoke_engagement(&env.engagement.id)
            .unwrap();
        assert_eq!(env.scan(HOUR).await, 0);

        for column in ["engagement_id", "participant_id", "work_id"] {
            let env = Env::new();
            env.ask("One").await;
            env.relay
                .store
                .execute_for_test(&format!("UPDATE outbound SET {column} = 'other'"));
            assert_eq!(env.scan(HOUR).await, 0, "{column}");
        }
    }

    #[tokio::test]
    async fn a_failed_post_is_retried_later_and_only_so_often() {
        let env = Env::new();
        env.ask("One").await;
        env.desktop.down.store(true, Ordering::SeqCst);
        let start = 23 * HOUR;
        assert_eq!(env.scan(start).await, 1);
        assert_eq!(env.scan(start - 59).await, 1);
        assert_eq!(env.scan(start - 60).await, 2);
        assert_eq!(env.scan(start - 2 * MINUTE).await, 2);
        for left in (4 * HOUR..start - 2 * MINUTE).rev().step_by(600) {
            env.scan(left).await;
        }
        assert_eq!(env.desktop.count(), 5);
        // The next stage starts anew, and a post that works ends it.
        env.desktop.down.store(false, Ordering::SeqCst);
        assert_eq!(env.scan(2 * HOUR).await, 6);
        assert_eq!(env.scan(HOUR).await, 6);
    }

    #[tokio::test]
    async fn scans_are_throttled_however_often_the_relay_wakes() {
        let env = Env::new();
        let mut reminders = Reminders::new(env.desktop.notice());
        let at = Instant::now();
        let now = env.end - HOUR;
        reminders.tick(&env.relay, at, now).await;
        env.ask("One").await;
        reminders
            .tick(&env.relay, at + Duration::from_secs(59), now)
            .await;
        assert_eq!(env.desktop.count(), 0);
        reminders.tick(&env.relay, at + SCAN_EVERY, now).await;
        assert_eq!(env.desktop.count(), 1);
    }

    #[tokio::test]
    async fn receipts_outlast_a_restart() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("outbound.sqlite3");
        let mut env = Env::new();
        env.relay.store = Arc::new(Store::open(&path).unwrap());
        env.ask("One").await;
        assert_eq!(env.scan(2 * HOUR).await, 1);
        // Closed before it is opened again: the store holds a lock.
        env.relay.store = Arc::new(Store::memory());
        env.relay.store = Arc::new(Store::open(&path).unwrap());
        assert_eq!(env.relay.store.awaiting_cards().unwrap().len(), 1);
        assert_eq!(env.scan(2 * HOUR - MINUTE).await, 1);
        assert_eq!(env.scan(20 * MINUTE).await, 2);
    }

    #[test]
    fn a_receipt_is_for_one_deadline_of_a_row_still_waiting() {
        let store = Store::memory();
        let reminder = |expires_at| Reminder {
            row_id: "xo_1".into(),
            expires_at,
            stage: 30 * MINUTE,
        };
        assert!(!store.claim_reminder(&reminder(1000), 10).unwrap());
        store.execute_for_test(
            "INSERT INTO outbound (id, kind, engagement_id, participant_id, participant_name, \
             proposer, workspace_id, work_id, payload, state, created_at, updated_at) \
             VALUES ('xo_1', 'answer', 'e', 'p', 'n', '{}', 'ws', 'w', '{}', \
             'awaiting_approval', 1, 1)",
        );
        assert!(store.claim_reminder(&reminder(1000), 10).unwrap());
        assert!(!store.claim_reminder(&reminder(1000), 900).unwrap());
        assert!(store.claim_reminder(&reminder(2000), 900).unwrap());
    }
}
