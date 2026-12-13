//! Decide or FYI: what a person's open request asks of them (C1-A,
//! `apps/shared/Design/COUNTS.md`).
//!
//! Every open human request is one of two things, read only from what the
//! asker declared, never inferred from prose:
//!
//! - **FYI**: information to see, no answer owed. Only a request declared
//!   FYI: `tend msg attention --fyi` or MCP `fyi: true`. Its sender is
//!   never woken for it.
//! - **Decide**: everything else, including every request stored before
//!   the flag existed: an empty `decision.needed` is missing structure, not
//!   a sign that nobody waits.
//!
//! An FYI is not counted as the person's turn. It clears once **seen**: an
//! explicit open or acknowledgement recorded here in tendd ([`SeenMark`]),
//! which completes the request with [`SEEN_REPLY`], so every client reading
//! this host stops listing it and history shows it seen. Seen never
//! answers a decision.

use serde::{Deserialize, Serialize};
use time::OffsetDateTime;

use super::{
    CollaborationError, CollaborationRequest, CollaborationStore, HumanAction, NewRequest,
};

/// Daemons that store [`CollaborationRequest::fyi`], classify open requests
/// as Decide or FYI and record [`SeenMark`] (`decision_seen`).
pub const FYI_CAPABILITY: &str = "collaboration_fyi_v1";

/// Surfaces a Seen may come from.
pub const SURFACES: [&str; 4] = ["cli", "mac", "web", "ios"];

/// Decide or FYI.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Attention {
    Decide,
    Fyi,
}

impl Attention {
    #[must_use]
    pub fn is_fyi(self) -> bool {
        self == Self::Fyi
    }
}

/// The words Seen completes an FYI with. Its sender declared it needs no
/// answer and is not woken for this.
pub const SEEN_REPLY: &str = "Seen by the person. This FYI needed no answer.";

/// Decide or FYI for one request: only the declared flag.
#[must_use]
pub fn attention_of(request: &CollaborationRequest) -> Attention {
    if request.fyi {
        Attention::Fyi
    } else {
        Attention::Decide
    }
}

/// Who marked an FYI seen, and when.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SeenMark {
    #[serde(with = "time::serde::rfc3339")]
    pub at: OffsetDateTime,
    /// `cli`, `mac`, `web` or `ios`.
    pub surface: String,
    /// The person as the surface knows them (a dashboard account, a device
    /// name), when it says.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub by: Option<String>,
}

/// `decision_seen`'s answer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SeenOutcome {
    pub request_id: String,
    pub seen: SeenMark,
    /// It was already seen; this call changed nothing.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub replay: bool,
}

/// Refuse an FYI that asks for something: an FYI is information only.
pub(super) fn validate_new(input: &NewRequest) -> Result<(), CollaborationError> {
    if !input.fyi {
        return Ok(());
    }
    if input.human_action != Some(HumanAction::Information) {
        return Err(CollaborationError::InvalidDecision(
            "fyi needs action information: an approval or a choice is a decision".into(),
        ));
    }
    if let Some(decision) = &input.decision {
        if decision
            .needed
            .as_deref()
            .is_some_and(|needed| !needed.trim().is_empty())
            || !decision.options.is_empty()
        {
            return Err(CollaborationError::InvalidDecision(
                "fyi cannot carry decision.needed or options: ask it as a decision instead".into(),
            ));
        }
    }
    Ok(())
}

impl CollaborationStore {
    /// `decision_seen`: record that the person saw one open FYI. Refused on
    /// a request that is not open or is a decision; a second Seen is a
    /// replay of the first.
    pub async fn mark_seen(
        &self,
        request_id: &str,
        surface: &str,
        by: Option<String>,
    ) -> Result<SeenOutcome, CollaborationError> {
        self.mark_seen_as(request_id, surface, by, false).await
    }

    /// [`Self::mark_seen`], for a paired device when `device`: an external
    /// participant's card ([`super::hidden_from_devices`]) reads exactly as
    /// an id that does not exist, so the answer says nothing about it.
    pub async fn mark_seen_as(
        &self,
        request_id: &str,
        surface: &str,
        by: Option<String>,
        device: bool,
    ) -> Result<SeenOutcome, CollaborationError> {
        self.ensure_enabled()?;
        if !SURFACES.contains(&surface) {
            return Err(CollaborationError::NotFyi(format!(
                "unknown surface {surface:?}: one of cli, mac, web, ios"
            )));
        }
        let row = self
            .requests
            .read()
            .await
            .get(request_id)
            .filter(|row| !(device && super::hidden_from_devices(row)))
            .cloned()
            .ok_or_else(|| CollaborationError::NotFound(request_id.to_owned()))?;
        if !attention_of(&row).is_fyi() {
            return Err(CollaborationError::NotFyi(format!(
                "request {request_id} is a decision, not an FYI: answer it instead"
            )));
        }
        // Seen already: the same outcome again.
        if let Some(seen) = row.seen.clone() {
            return Ok(SeenOutcome {
                request_id: request_id.to_owned(),
                seen,
                replay: true,
            });
        }
        let seen = SeenMark {
            at: OffsetDateTime::now_utc(),
            surface: surface.to_owned(),
            by,
        };
        // One write: the mark and its reply, rechecked under the store's
        // lock, so nothing is ever hidden and still open. An answer that
        // landed first wins and this is refused as already answered.
        let updated = self
            .reply_seen(&row.to, request_id, SEEN_REPLY.into(), seen.clone())
            .await?;
        let replay = updated.seen.as_ref() != Some(&seen);
        tracing::info!(request_id, surface, "the person saw an FYI");
        Ok(SeenOutcome {
            request_id: request_id.to_owned(),
            seen: updated.seen.unwrap_or(seen),
            replay,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::super::RequestStatus;
    use super::*;
    use crate::decision::Decision;

    fn needed(text: &str) -> Decision {
        Decision {
            needed: Some(text.into()),
            ..Decision::default()
        }
    }

    #[test]
    fn an_fyi_cannot_ask_anything() {
        let fyi = |action, decision| NewRequest {
            fyi: true,
            human_action: action,
            decision,
            ..NewRequest::default()
        };
        assert!(validate_new(&fyi(Some(HumanAction::Information), None)).is_ok());
        assert!(validate_new(&fyi(Some(HumanAction::Choice), None)).is_err());
        assert!(
            validate_new(&fyi(Some(HumanAction::Information), Some(needed("Which?")))).is_err()
        );
        let options = Decision {
            options: vec!["a".into()],
            ..Decision::default()
        };
        assert!(validate_new(&fyi(Some(HumanAction::Information), Some(options))).is_err());
        assert!(validate_new(&NewRequest::default()).is_ok());
    }

    fn room() -> super::super::RoomId {
        super::super::RoomId {
            host: "tmux".into(),
            socket: Some("default".into()),
            window_id: "@1".into(),
        }
    }

    fn agent() -> super::super::Participant {
        let mut agent = super::super::Participant::console(room());
        agent.console = false;
        agent.agent_kind = crate::AgentKind::Codex;
        agent.agent_session_id = "sess-a".into();
        agent.pane = "%1".into();
        agent
    }

    async fn ask(store: &CollaborationStore, fyi: bool, action: HumanAction) -> String {
        store
            .create(
                agent(),
                super::super::Participant::console(room()),
                NewRequest {
                    body: if fyi {
                        "Deployed 1.2 to staging."
                    } else {
                        "Merge #1?"
                    }
                    .into(),
                    human_action: Some(action),
                    fyi,
                    ..NewRequest::default()
                },
            )
            .await
            .unwrap()
            .id
    }

    #[tokio::test]
    async fn seen_clears_an_fyi_everywhere_without_waking_its_sender_and_never_a_decision() {
        let store = CollaborationStore::in_memory(super::super::CollaborationOptions::default());
        let dir = tempfile::tempdir().unwrap();
        let reviews = crate::review::ReviewStore::open(&dir.path().join("reviews")).unwrap();
        let fyi = ask(&store, true, HumanAction::Information).await;
        let decide = ask(&store, false, HumanAction::Information).await;
        let created = store.requests.read().await.get(&fyi).cloned().unwrap();
        assert_eq!(attention_of(&created), Attention::Fyi);
        // Its sender is never owed a wake.
        assert!(created.reply_wake.is_some());
        // Undeclared information is a decision.
        let undeclared = store.requests.read().await.get(&decide).cloned().unwrap();
        assert_eq!(attention_of(&undeclared), Attention::Decide);

        let queue = crate::decision_queue::read_pending(&reviews, &store, &[], 50, true).await;
        assert_eq!(queue.items.len(), 2);

        // Seen refuses a decision and an unknown surface.
        assert!(matches!(
            store.mark_seen(&decide, "mac", None).await,
            Err(CollaborationError::NotFyi(_))
        ));
        assert!(matches!(
            store.mark_seen(&fyi, "pager", None).await,
            Err(CollaborationError::NotFyi(_))
        ));
        let first = store
            .mark_seen(&fyi, "ios", Some("device:phone".into()))
            .await
            .unwrap();
        assert!(!first.replay);
        assert_eq!(first.seen.surface, "ios");
        // A second Seen (another device) is the same outcome.
        let again = store.mark_seen(&fyi, "web", None).await.unwrap();
        assert!(again.replay);
        assert_eq!(again.seen, first.seen);

        let row = store.requests.read().await.get(&fyi).cloned().unwrap();
        assert_eq!(row.status, RequestStatus::Completed);
        assert_eq!(row.reply.as_ref().unwrap().body, SEEN_REPLY);
        assert!(!row.reply_wake_owed());

        let queue = crate::decision_queue::read_pending(&reviews, &store, &[], 50, true).await;
        assert_eq!(queue.items.len(), 1);
        let history = crate::decision_queue::read_history(&reviews, &store, 50, true, false).await;
        let crate::decision_queue::DecidedItem::HumanAnswer(seen) = &history.items[0] else {
            panic!("seen FYI is in history as answered by Seen");
        };
        assert_eq!(seen.request.seen.as_deref(), Some(&first.seen));
        assert_eq!(seen.request.attention, Some(Attention::Fyi));
    }

    #[tokio::test]
    async fn a_gone_senders_fyi_is_never_unanswerable_and_fyis_never_crowd_out_a_decision() {
        let store = CollaborationStore::in_memory(super::super::CollaborationOptions::default());
        let dir = tempfile::tempdir().unwrap();
        let reviews = crate::review::ReviewStore::open(&dir.path().join("reviews")).unwrap();
        let mut fyis = Vec::new();
        for _ in 0..3 {
            fyis.push(ask(&store, true, HumanAction::Information).await);
        }
        let decide = ask(&store, false, HumanAction::Choice).await;
        let gone_decide = ask(&store, false, HumanAction::Choice).await;
        let cause = crate::collaboration::subject_check::GoneCause::PaneGone;
        store.fold_for_test(&fyis[0], cause).await;
        store.fold_for_test(&gone_decide, cause).await;

        let queue = crate::decision_queue::read_pending(&reviews, &store, &[], 50, true).await;
        let ids: Vec<(String, bool, Option<Attention>)> = queue
            .items
            .iter()
            .map(|item| match item {
                crate::decision_queue::PendingItem::HumanRequest(e) => {
                    (e.request_id.clone(), e.unanswerable.is_some(), e.attention)
                }
                _ => unreachable!(),
            })
            .collect();
        // The decision first, then every FYI (the gone sender's too, still
        // live), then only the unanswerable decision.
        assert_eq!(ids[0], (decide.clone(), false, Some(Attention::Decide)));
        assert!(ids[1..4]
            .iter()
            .all(|(_, folded, attention)| !folded && *attention == Some(Attention::Fyi)));
        assert_eq!(ids[4], (gone_decide.clone(), true, Some(Attention::Decide)));
        assert_eq!(queue.unanswerable_count, 1);

        // A page that fits one item holds the decision, not an FYI.
        let page = crate::decision_queue::read_pending(&reviews, &store, &[], 1, true).await;
        assert!(page.truncated);
        assert!(matches!(&page.items[0],
            crate::decision_queue::PendingItem::HumanRequest(e) if e.request_id == decide));

        // The gone sender's FYI is still cleared by Seen.
        assert!(!store.mark_seen(&fyis[0], "mac", None).await.unwrap().replay);
    }

    #[tokio::test]
    async fn an_answer_that_landed_first_wins_over_seen() {
        let store = CollaborationStore::in_memory(super::super::CollaborationOptions::default());
        let fyi = ask(&store, true, HumanAction::Information).await;
        let to = store.requests.read().await.get(&fyi).unwrap().to.clone();
        store
            .reply(
                &to,
                &fyi,
                RequestStatus::Completed,
                "thanks".into(),
                Vec::new(),
            )
            .await
            .unwrap();
        assert!(matches!(
            store.mark_seen(&fyi, "web", None).await,
            Err(CollaborationError::AlreadyTerminal(_))
        ));
        let row = store.requests.read().await.get(&fyi).cloned().unwrap();
        assert!(row.seen.is_none());
        assert_eq!(row.reply.unwrap().body, "thanks");
    }

    #[tokio::test]
    async fn a_failed_write_leaves_the_fyi_open_unseen_and_listed() {
        let dir = tempfile::tempdir().unwrap();
        let store = CollaborationStore::load(super::super::CollaborationOptions {
            path: Some(dir.path().join("collaboration.json")),
            ..super::super::CollaborationOptions::default()
        })
        .await
        .unwrap();
        let fyi = ask(&store, true, HumanAction::Information).await;
        let db = rusqlite::Connection::open(&store.database.as_ref().unwrap().path).unwrap();
        db.execute_batch("CREATE TRIGGER reject_request_write BEFORE INSERT ON collaboration_requests BEGIN SELECT RAISE(ABORT,'injected persistence failure'); END;").unwrap();
        assert!(store.mark_seen(&fyi, "mac", None).await.is_err());
        let row = store.requests.read().await.get(&fyi).cloned().unwrap();
        assert!(row.seen.is_none());
        assert!(row.needs_human_response());
        let dir2 = tempfile::tempdir().unwrap();
        let reviews = crate::review::ReviewStore::open(&dir2.path().join("reviews")).unwrap();
        let queue = crate::decision_queue::read_pending(&reviews, &store, &[], 50, true).await;
        assert_eq!(queue.items.len(), 1);
        // Once writes work again, Seen goes through.
        db.execute_batch("DROP TRIGGER reject_request_write;")
            .unwrap();
        assert!(!store.mark_seen(&fyi, "mac", None).await.unwrap().replay);
    }
}
