use super::{RequestBody, Response};
use crate::review::ReviewStore;

/// Serve the `review_*` requests. Kept out of `handle` so the dispatch
/// table's frame does not grow with each review operation.
pub(super) async fn review_response(
    reviews: &ReviewStore,
    body: RequestBody,
) -> (&'static str, Response) {
    let result = match body {
        RequestBody::ReviewCreate { review } => (
            "review_create",
            reviews
                .create(*review)
                .await
                .map(Response::with_review_item),
        ),
        RequestBody::ReviewGet { id } => (
            "review_get",
            reviews.get(id).await.map(Response::with_review_item),
        ),
        RequestBody::ReviewList {
            open_only,
            oldest_first,
            limit,
            offset,
        } => (
            "review_list",
            reviews
                .list(crate::review::ReviewQuery {
                    open_only,
                    oldest_first,
                    limit,
                    offset,
                })
                .await
                .map(Response::with_review_page),
        ),
        RequestBody::ReviewSummary => (
            "review_summary",
            reviews.summary().await.map(Response::with_review_summary),
        ),
        RequestBody::ReviewRecord {
            review,
            disposition,
            note,
        } => (
            "review_record",
            reviews
                .record(*review, disposition, note)
                .await
                .map(Response::with_review_item),
        ),
        _ => return ("review", Response::err("not a review request")),
    };
    match result {
        (kind, Ok(response)) => (kind, response),
        (kind, Err(error)) => (kind, Response::err(error.to_string())),
    }
}

/// Human requests from every room are an operator-console read, the same
/// rule `collaboration_list` applies past the caller's own mailbox.
fn operator_only(
    origin: Option<&crate::collaboration::CollaborationOrigin>,
) -> Option<crate::collaboration::CollaborationError> {
    (!origin.is_some_and(|origin| origin.console))
        .then_some(crate::collaboration::CollaborationError::ScopeDenied)
}

/// The registry rows a queue read with `external` uses. `Only` holds no
/// waiting agents, so it neither locks the registry nor clones its rows.
/// `external` is the filter the read runs with, not the one asked for.
async fn queue_agents(
    store: &super::SharedStore,
    external: crate::collaboration::ExternalCards,
) -> Vec<crate::state::Agent> {
    if external == crate::collaboration::ExternalCards::Only {
        Vec::new()
    } else {
        store.decision_agents().await
    }
}

/// `decision_queue` for `origin`. The whole queue is the operator
/// console's alone; any other caller reads it as a paired device does
/// (external cards out, their text and ids hidden) and without
/// operator-only fields.
async fn scoped_queue(
    reviews: &ReviewStore,
    collaboration: &crate::collaboration::CollaborationStore,
    store: &super::SharedStore,
    limit: usize,
    origin: Option<crate::collaboration::CollaborationOrigin>,
    external: crate::collaboration::ExternalCards,
) -> crate::decision_queue::PendingQueue {
    let operator = operator_only(origin.as_ref()).is_none();
    let external = if operator {
        external
    } else {
        crate::collaboration::ExternalCards::Hide
    };
    let agents = queue_agents(store, external).await;
    let mut queue = crate::decision_queue::read_pending_for(
        reviews,
        collaboration,
        &agents,
        limit,
        operator,
        external,
    )
    .await;
    if !operator {
        queue.strip_operator_fields();
    }
    queue
}

/// Serve `decision_queue` and `decision_history`. A source that cannot be
/// read is named in `unavailable` rather than failing the whole read, so
/// the person still sees what the other sources hold.
pub(super) async fn decision_response(
    reviews: &ReviewStore,
    collaboration: &crate::collaboration::CollaborationStore,
    store: &super::SharedStore,
    body: RequestBody,
) -> (&'static str, Response) {
    match body {
        RequestBody::DecisionQueue {
            limit,
            origin,
            external,
            ..
        } => {
            let queue = scoped_queue(reviews, collaboration, store, limit, origin, external).await;
            (
                "decision_queue",
                Response {
                    decision_queue: Some(Box::new(queue)),
                    ..Response::ok()
                },
            )
        }
        RequestBody::DecisionHistory {
            limit,
            origin,
            include_closures,
            hide_external,
        } => {
            let operator = operator_only(origin.as_ref()).is_none();
            // As the queue: only the operator console reads it unhidden.
            let history = crate::decision_queue::read_history_for(
                reviews,
                collaboration,
                limit,
                operator,
                include_closures,
                hide_external || !operator,
            )
            .await;
            (
                "decision_history",
                Response {
                    decision_history: Some(Box::new(history)),
                    ..Response::ok()
                },
            )
        }
        RequestBody::SystemAskCleanup { apply, origin } => {
            // Declared, not authenticated (see the request's docs): the
            // safety is in what the rules may close, and the ledger names
            // the observed caller.
            if let Some(refused) = operator_only(origin.as_ref()) {
                return ("system_ask_cleanup", Response::err(refused.to_string()));
            }
            let response = match collaboration
                .cleanup_system_asks_checked(store, !apply)
                .await
            {
                Ok(cleanup) => Response {
                    system_ask_cleanup: Some(Box::new(cleanup)),
                    ..Response::ok()
                },
                Err(error) => Response::err(error.to_string()),
            };
            ("system_ask_cleanup", response)
        }
        RequestBody::DecisionSeen {
            request_id,
            origin,
            by_label,
            actor,
            via_fleet,
            ..
        } => {
            if let Some(refused) = operator_only(origin.as_ref()) {
                return ("decision_seen", Response::err(refused.to_string()));
            }
            let surface = by_label.as_deref().unwrap_or("cli");
            let device = crate::collaboration_audit::FleetVia::from_device(via_fleet.as_ref());
            let response = match collaboration
                .mark_seen_as(&request_id, surface, actor, device)
                .await
            {
                Ok(seen) => Response {
                    decision_seen: Some(Box::new(seen)),
                    ..Response::ok()
                },
                Err(error) => Response::err(error.to_string()),
            };
            ("decision_seen", response)
        }
        body @ (RequestBody::DecisionKeep { .. }
        | RequestBody::DecisionCloseUnanswerable { .. }
        | RequestBody::DecisionDecline { .. }) => {
            Box::pin(subject_response(collaboration, store, body)).await
        }
        _ => ("decision", Response::err("not a decision request")),
    }
}

/// Serve `decision_decline`: the person declines one open question as the
/// operator console, as the dashboard's Decline records it. The
/// agent-caller check is the dispatcher's, before this.
async fn decline_response(
    collaboration: &crate::collaboration::CollaborationStore,
    origin: Option<&crate::collaboration::CollaborationOrigin>,
    request_id: &str,
    generation: u64,
    note: Option<String>,
) -> Response {
    if let Some(refused) = operator_only(origin) {
        return Response::err(refused.to_string());
    }
    match collaboration
        .decline_as_operator(request_id, generation, note)
        .await
    {
        Ok(request) => Response {
            decision_decline: Some(Box::new(crate::decision_queue::DeclineReceipt {
                request_id: request.id,
                status: request.status,
            })),
            ..Response::ok()
        },
        Err(error) => Response::err(error.to_string()),
    }
}

/// Serve `decision_keep`, `decision_close_unanswerable` (`subject_check.rs`)
/// and `decision_decline`: operator-console actions, like the cleanup.
async fn subject_response(
    collaboration: &crate::collaboration::CollaborationStore,
    store: &super::SharedStore,
    body: RequestBody,
) -> (&'static str, Response) {
    match body {
        RequestBody::DecisionKeep {
            request_id,
            episode,
            origin,
            via_fleet,
        } => {
            if let Some(refused) = operator_only(origin.as_ref()) {
                return ("decision_keep", Response::err(refused.to_string()));
            }
            let device = crate::collaboration_audit::FleetVia::from_device(via_fleet.as_ref());
            let response = match collaboration
                .keep_unanswerable_as(&request_id, &episode, device)
                .await
            {
                Ok(kept) => Response {
                    decision_keep: Some(Box::new(kept)),
                    ..Response::ok()
                },
                Err(error) => Response::err(error.to_string()),
            };
            ("decision_keep", response)
        }
        RequestBody::DecisionCloseUnanswerable {
            items,
            origin,
            by_label,
            actor,
            via_fleet,
        } => {
            if let Some(refused) = operator_only(origin.as_ref()) {
                return (
                    "decision_close_unanswerable",
                    Response::err(refused.to_string()),
                );
            }
            let surface = by_label.as_deref().unwrap_or("cli");
            let device = crate::collaboration_audit::FleetVia::from_device(via_fleet.as_ref());
            let response = match collaboration
                .close_unanswerable_as(&items, store, surface, actor, device)
                .await
            {
                Ok(outcome) => Response {
                    decision_close_unanswerable: Some(Box::new(outcome)),
                    ..Response::ok()
                },
                Err(error) => Response::err(error.to_string()),
            };
            ("decision_close_unanswerable", response)
        }
        RequestBody::DecisionDecline {
            request_id,
            generation,
            note,
            origin,
        } => (
            "decision_decline",
            Box::pin(decline_response(
                collaboration,
                origin.as_ref(),
                &request_id,
                generation,
                note,
            ))
            .await,
        ),
        _ => ("decision", Response::err("not a decision request")),
    }
}

#[cfg(test)]
mod tests {
    use super::{queue_agents, scoped_queue};
    use crate::collaboration::{
        CollaborationOptions, CollaborationOrigin, CollaborationStore, ExternalCards, HumanAction,
        NewRequest, Participant,
    };
    use crate::decision_queue::{operator_origin, PendingItem, PendingQueue};
    use crate::event::{AgentEvent, AgentId, AgentKind, NotificationLevel};
    use crate::review::ReviewStore;
    use crate::state::{SharedStore, Store};

    const WAITING: &str = "waiting";
    const ORDINARY: &str = "sess-a";
    const EXTERNAL: &str = "external:p1:e1";

    /// A registry holding one agent that waits for the person.
    async fn waiting_store() -> SharedStore {
        let store = Store::shared();
        let id = AgentId {
            tmux_socket: None,
            kind: AgentKind::ClaudeCode,
            session_id: WAITING.into(),
            surface: None,
            pane: Some("%9".into()),
            cwd: None,
        };
        let at = time::OffsetDateTime::now_utc() - time::Duration::minutes(1);
        store
            .apply(&AgentEvent::Started { id: id.clone(), at })
            .await;
        store
            .apply(&AgentEvent::NotificationFired {
                id,
                level: NotificationLevel::NeedsInput,
                message: "Proceed?".into(),
                at: at + time::Duration::seconds(1),
            })
            .await;
        assert_eq!(store.decision_agents().await.len(), 1);
        store
    }

    /// A mailbox holding an ordinary question and an external one.
    async fn asked() -> std::sync::Arc<CollaborationStore> {
        let collaboration = CollaborationStore::in_memory(CollaborationOptions::default());
        for session in [ORDINARY, EXTERNAL] {
            let from: Participant = serde_json::from_value(serde_json::json!({
                "agent_kind": "codex", "agent_session_id": session, "pane": "%1",
                "room": {"host": "tmux", "window_id": "@1"}, "state": "idle",
            }))
            .unwrap();
            collaboration
                .create(
                    from,
                    Participant::operator_console(),
                    NewRequest {
                        body: "Merge?".into(),
                        human_action: Some(HumanAction::Choice),
                        ..Default::default()
                    },
                )
                .await
                .unwrap();
        }
        collaboration
    }

    /// The session each item came from, sorted.
    fn sessions(queue: &PendingQueue) -> Vec<&str> {
        let mut sessions: Vec<_> = queue
            .items
            .iter()
            .map(|item| match item {
                PendingItem::HumanRequest(entry) => entry.from_session_id.as_str(),
                PendingItem::AgentWaiting(entry) => entry.session_id.as_str(),
                PendingItem::Review(_) => panic!("no review was filed"),
            })
            .collect();
        sessions.sort_unstable();
        sessions
    }

    #[tokio::test]
    async fn only_the_external_read_skips_the_registry_snapshot() {
        let store = waiting_store().await;
        assert!(queue_agents(&store, ExternalCards::Only).await.is_empty());
        for external in [
            ExternalCards::Include,
            ExternalCards::Hide,
            ExternalCards::Ordinary,
        ] {
            let agents = queue_agents(&store, external).await;
            assert_eq!(agents.len(), 1, "{external:?}");
        }
    }

    #[tokio::test]
    async fn the_operators_filters_keep_their_cards() {
        let store = waiting_store().await;
        let collaboration = asked().await;
        let reviews = ReviewStore::in_memory();
        for (external, expected) in [
            (ExternalCards::Only, vec![EXTERNAL]),
            (ExternalCards::Include, vec![EXTERNAL, ORDINARY, WAITING]),
            (ExternalCards::Hide, vec![ORDINARY, WAITING]),
            (ExternalCards::Ordinary, vec![ORDINARY, WAITING]),
        ] {
            let origin = Some(operator_origin());
            let queue = scoped_queue(&reviews, &collaboration, &store, 10, origin, external).await;
            assert_eq!(sessions(&queue), expected, "{external:?}");
            assert!(queue.unavailable.is_empty(), "{queue:?}");
        }
    }

    /// Any other caller reads as `Hide` whatever it asks for, so asking for
    /// `Only` must not drop the waiting agents that read holds.
    #[tokio::test]
    async fn a_forced_hide_keeps_waiting_agents_when_only_was_asked_for() {
        let store = waiting_store().await;
        let collaboration = asked().await;
        let reviews = ReviewStore::in_memory();
        let pane = CollaborationOrigin {
            pane: "%1".into(),
            console: false,
            ..operator_origin()
        };
        for origin in [None, Some(pane)] {
            let read = |external| {
                scoped_queue(
                    &reviews,
                    &collaboration,
                    &store,
                    10,
                    origin.clone(),
                    external,
                )
            };
            let hidden = read(ExternalCards::Hide).await;
            assert_eq!(sessions(&hidden), [WAITING]);
            // The questions stay out and are named as unavailable.
            assert_eq!(hidden.unavailable.len(), 1, "{hidden:?}");
            for external in [
                ExternalCards::Only,
                ExternalCards::Include,
                ExternalCards::Ordinary,
            ] {
                assert_eq!(read(external).await, hidden, "{external:?}");
            }
        }
    }
}
