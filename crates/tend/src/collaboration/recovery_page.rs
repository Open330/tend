//! One operator page of history with the recovery state of every actively
//! interrupted original on it.
//!
//! The page and the states are read under one `transaction_lock`, so a state
//! never describes a row newer or older than the page shows. States come from
//! the shared [`CollaborationRequest::recovery_state`] judged against the
//! action row held in memory: no body is fetched, no row is read twice, and
//! nothing beyond the page's own originals and their linked actions is looked
//! at.
use super::{
    CollaborationError, CollaborationPage, CollaborationQuery, CollaborationStore, MailboxScope,
    Participant, RecoveryState, RequestMailbox,
};
use std::collections::HashMap;

impl CollaborationStore {
    /// The operator's all-scope page at `offset` and, keyed by original id,
    /// the recovery state of each actively interrupted original on it.
    ///
    /// Console callers only, and never a `hide_external` reader: the states
    /// name linked recovery items an external-hiding view must not confirm.
    pub(crate) async fn operator_recovery_page(
        &self,
        caller: &Participant,
        query: &CollaborationQuery,
        offset: usize,
    ) -> Result<(CollaborationPage, HashMap<String, RecoveryState>), CollaborationError> {
        self.ensure_enabled()?;
        if !caller.console || query.hide_external {
            return Err(CollaborationError::ScopeDenied);
        }
        let _transaction = self.transaction_lock.lock().await;
        let page = self
            .query_for_offset_locked(
                caller,
                RequestMailbox::All,
                MailboxScope::All,
                query,
                offset,
            )
            .await?;
        let requests = self.requests.read().await;
        let states = page
            .requests
            .iter()
            .filter_map(|row| {
                // Judge the held row: the page may be a body-free view.
                let original = requests.get(&row.id).unwrap_or(row);
                let action = original
                    .interruption
                    .as_ref()
                    .and_then(|info| info.action_request_id.as_deref())
                    .and_then(|id| requests.get(id));
                match original.recovery_state(action) {
                    RecoveryState::Inactive => None,
                    state => Some((original.id.clone(), state)),
                }
            })
            .collect();
        Ok((page, states))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::collaboration::{
        system_asks::SystemAskState, CollaborationOptions, CollaborationReply,
        CollaborationRequest, HumanAction, NewRequest, PeerInterruption, RequestKind,
        RequestStatus,
    };
    use crate::AgentKind;

    fn participant(session: &str) -> Participant {
        serde_json::from_value(serde_json::json!({
            "agent_kind":"codex", "agent_session_id":session, "pane":"%1",
            "room":{"host":"tmux","window_id":"@1"}, "state":"idle"
        }))
        .unwrap()
    }

    fn console() -> Participant {
        Participant::console(participant("x").room)
    }

    /// Creates an original to `recipient` and marks it claimed and
    /// interrupted, naming `action-<recipient>` as its recovery item.
    async fn interrupted(store: &CollaborationStore, recipient: &str) -> CollaborationRequest {
        let created = store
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
        let mut requests = store.requests.write().await;
        let row = requests.get_mut(&created.id).unwrap();
        row.status = RequestStatus::Claimed;
        row.interruption = Some(PeerInterruption {
            request_id: row.id.clone(),
            reason: "stopped".into(),
            active: true,
            observed_at: row.created_at,
            reset_at: None,
            action_request_id: Some(format!("action-{recipient}")),
            decision: None,
            healthy_since: None,
            reason_since: None,
        });
        row.clone()
    }

    /// Inserts the recovery item tend opens for `parent`.
    async fn insert_action(
        store: &CollaborationStore,
        parent: &CollaborationRequest,
        edit: impl FnOnce(&mut CollaborationRequest),
    ) {
        let mut action = parent.clone();
        action.id = format!("action-{}", parent.to.agent_session_id);
        action.parent_request_id = Some(parent.id.clone());
        action.thread_id = None;
        action.interruption = None;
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
        action.system_ask = Some(SystemAskState {
            subject_session: parent.to.agent_session_id.clone(),
            ..SystemAskState::default()
        });
        edit(&mut action);
        store
            .requests
            .write()
            .await
            .insert(action.id.clone(), action);
    }

    #[tokio::test]
    async fn only_the_unhidden_console_reader_is_served() {
        let store = CollaborationStore::in_memory(CollaborationOptions::default());
        let query = CollaborationQuery::default();
        assert!(matches!(
            store
                .operator_recovery_page(&participant("a"), &query, 0)
                .await,
            Err(CollaborationError::ScopeDenied)
        ));
        let hidden = CollaborationQuery {
            hide_external: true,
            ..CollaborationQuery::default()
        };
        assert!(matches!(
            store.operator_recovery_page(&console(), &hidden, 0).await,
            Err(CollaborationError::ScopeDenied)
        ));
        let (page, states) = store
            .operator_recovery_page(&console(), &query, 0)
            .await
            .unwrap();
        assert!(page.requests.is_empty());
        assert!(states.is_empty());
    }

    #[tokio::test]
    async fn parent_and_child_states_key_by_original() {
        let store = CollaborationStore::in_memory(CollaborationOptions::default());
        let open = interrupted(&store, "b").await;
        insert_action(&store, &open, |_| {}).await;
        let closed = interrupted(&store, "c").await;
        insert_action(&store, &closed, |action| {
            action.status = RequestStatus::Cancelled;
        })
        .await;
        let answered = interrupted(&store, "d").await;
        insert_action(&store, &answered, |action| {
            action.status = RequestStatus::Completed;
            action.reply = Some(CollaborationReply {
                status: RequestStatus::Completed,
                body: String::new(),
                report: None,
                operator_approval: None,
                artifacts: Vec::new(),
                at: time::OffsetDateTime::now_utc(),
                submission: None,
            });
        })
        .await;
        let missing = interrupted(&store, "e").await; // its action is not held
        let healthy = store
            .create(
                participant("sender"),
                participant("f"),
                NewRequest {
                    body: "x".into(),
                    ..Default::default()
                },
            )
            .await
            .unwrap();

        let (page, states) = store
            .operator_recovery_page(&console(), &CollaborationQuery::default(), 0)
            .await
            .unwrap();
        assert_eq!(page.requests.len(), 8, "originals and actions all listed");
        assert_eq!(states.get(&open.id), Some(&RecoveryState::Open));
        assert_eq!(states.get(&closed.id), Some(&RecoveryState::Closed));
        assert_eq!(states.get(&answered.id), Some(&RecoveryState::Answered));
        assert_eq!(states.get(&missing.id), Some(&RecoveryState::Unverified));
        // Healthy originals and the recovery items themselves are inactive.
        assert!(!states.contains_key(&healthy.id));
        assert!(!states.contains_key("action-b"));
        assert_eq!(states.len(), 4);
    }

    #[tokio::test]
    async fn states_cover_only_the_rows_on_the_page() {
        let store = CollaborationStore::in_memory(CollaborationOptions::default());
        let mut ids = Vec::new();
        for recipient in ["b", "c", "d"] {
            ids.push(interrupted(&store, recipient).await.id);
        }
        let query = CollaborationQuery {
            limit: Some(1),
            ..CollaborationQuery::default()
        };
        let mut seen = Vec::new();
        for offset in 0..3 {
            let (page, states) = store
                .operator_recovery_page(&console(), &query, offset)
                .await
                .unwrap();
            assert_eq!(page.requests.len(), 1);
            assert_eq!(page.total, 3);
            let id = page.requests[0].id.clone();
            assert_eq!(states.keys().collect::<Vec<_>>(), vec![&id]);
            assert_eq!(states[&id], RecoveryState::Unverified);
            seen.push(id);
        }
        seen.sort();
        ids.sort();
        assert_eq!(seen, ids);
        let (page, states) = store
            .operator_recovery_page(&console(), &query, 3)
            .await
            .unwrap();
        assert!(page.requests.is_empty() && !page.has_more);
        assert!(states.is_empty());
    }
}
