use super::*;
use crate::collaboration::turn_offer::TurnBoundaryEvent;
use crate::collaboration::{CollaborationOptions, NewRequest, RequestKind, WorkMode};
use crate::event::{AgentEvent, AgentId};
use crate::state::Store;
use time::Duration;

type Change = fn(&mut CollaborationRequest);

fn participant(pane: &str, session: &str) -> Participant {
    serde_json::from_value(serde_json::json!({
        "launch_purpose": "worker", "agent_kind": "codex", "agent_session_id": session,
        "pane": pane, "socket": "default", "cwd": crate::test_paths::abs("/repo"),
        "room": {"host": "tmux", "socket": "default", "window_id": "@1"}, "state": "idle"
    }))
    .unwrap()
}

fn agent_id(pane: &str, session: &str) -> AgentId {
    AgentId {
        kind: AgentKind::Codex,
        session_id: session.into(),
        surface: None,
        pane: Some(pane.into()),
        tmux_socket: Some("default".into()),
        cwd: None,
    }
}

async fn turn(registry: &Store, at: OffsetDateTime) {
    let id = agent_id("%2", "peer");
    registry
        .apply(&AgentEvent::PromptSubmitted {
            id: id.clone(),
            prompt: "go".into(),
            at,
        })
        .await;
    registry
        .apply(&AgentEvent::TurnStopped {
            id,
            response: Some("done".into()),
            recap: None,
            ai_title: None,
            last_input: None,
            background: None,
            idle_confirmed: true,
            at,
        })
        .await;
}

/// The recipient, idle since a turn it reported an hour ago.
async fn idle_registry() -> crate::SharedStore {
    let registry = Store::shared();
    turn(&registry, OffsetDateTime::now_utc() - Duration::hours(1)).await;
    let agent = registry.snapshot().await.remove(0);
    assert_eq!(agent.state, crate::AgentState::Idle);
    assert!(agent.last_activity_at < OffsetDateTime::now_utc() - Duration::minutes(30));
    registry
}

fn notice() -> NewRequest {
    NewRequest {
        kind: RequestKind::Notice,
        body: "fyi".into(),
        expects_reply: false,
        ..NewRequest::default()
    }
}

fn execute(path: &str) -> NewRequest {
    NewRequest {
        kind: RequestKind::Task,
        body: "build".into(),
        expects_reply: true,
        work_mode: WorkMode::Execute,
        paths: vec![crate::test_paths::abs(path)],
        ..NewRequest::default()
    }
}

fn mailbox() -> std::sync::Arc<CollaborationStore> {
    CollaborationStore::in_memory(CollaborationOptions::default())
}

fn duplicate_of(id: &str) -> SenderCancel {
    SenderCancel {
        duplicate_of: Some(id.into()),
        ..SenderCancel::default()
    }
}

/// The prompt as given, with every hook event since long ago.
fn seen(prompt_empty: bool) -> RecipientEvidence {
    RecipientEvidence {
        prompt_empty,
        turns_seen_since: Some(OffsetDateTime::now_utc() - Duration::hours(2)),
    }
}

struct Typed {
    store: std::sync::Arc<CollaborationStore>,
    registry: crate::SharedStore,
    sender: Participant,
    recipient: Participant,
    /// Typed five minutes ago and never taken up.
    id: String,
    /// The later request it repeats.
    kept: String,
}

impl Typed {
    async fn cancel(&self, prompt_empty: bool) -> Result<CollaborationRequest, CollaborationError> {
        self.cancel_seeing(seen(prompt_empty)).await
    }

    async fn cancel_seeing(
        &self,
        seen: RecipientEvidence,
    ) -> Result<CollaborationRequest, CollaborationError> {
        self.store
            .cancel_by_sender(
                &self.sender,
                &self.id,
                &duplicate_of(&self.kept),
                seen,
                &self.registry,
            )
            .await
    }

    async fn edit(&self, change: impl FnOnce(&mut CollaborationRequest)) {
        let mut row = self.store.row_for_test(&self.id).await.unwrap();
        change(&mut row);
        self.store.put_rows_for_test(&[row]).await;
    }
}

/// An execute request Tend really typed through the direct wake, and the
/// sender's other one.
async fn typed() -> Typed {
    let store = mailbox();
    let (sender, recipient) = (participant("%1", "sender"), participant("%2", "peer"));
    let typed = store
        .create(sender.clone(), recipient.clone(), execute("/repo/a"))
        .await
        .unwrap()
        .id;
    let kept = store
        .create(sender.clone(), recipient.clone(), execute("/repo/b"))
        .await
        .unwrap()
        .id;
    store
        .prepare_direct_wake(&recipient, &typed)
        .await
        .unwrap()
        .expect("prepared");
    store.mark_wake_prompt_written(&typed).await.unwrap();
    store
        .mark_wake_notified(&typed, OffsetDateTime::now_utc())
        .await
        .unwrap();
    let case = Typed {
        store,
        registry: idle_registry().await,
        sender,
        recipient,
        id: typed,
        kept,
    };
    case.edit(|row| {
        assert_eq!(row.status, RequestStatus::Claimed);
        row.claimed_at = row.claimed_at.map(|at| at - Duration::minutes(5));
        row.notified_at = row.notified_at.map(|at| at - Duration::minutes(5));
    })
    .await;
    case
}

#[tokio::test]
async fn a_duplicate_that_was_typed_but_never_started_is_cancelled_once() {
    let case = typed().await;
    // A plain cancel refuses it, as before.
    assert!(matches!(
        case.store.cancel_for(&case.sender, &case.id).await,
        Err(CollaborationError::AlreadyClaimed(_))
    ));
    assert!(case.store.typed_recipient(&case.id).await.is_some());
    let done = case.cancel(true).await.unwrap();
    assert_eq!(done.status, RequestStatus::Cancelled);
    assert!(done.retirement.unwrap().evidence.contains(&case.kept));
    // The retry of a lost answer reads the same row, whatever the pane shows.
    let again = case.cancel(false).await.unwrap();
    assert_eq!(again.status, RequestStatus::Cancelled);
    // Another cancellation is not that one.
    assert!(matches!(
        case.store
            .cancel_by_sender(
                &case.sender,
                &case.id,
                &SenderCancel::default(),
                seen(true),
                &case.registry
            )
            .await,
        Err(CollaborationError::AlreadyTerminal(_))
    ));
    // Its folder is free again.
    case.store
        .create(case.sender, case.recipient, execute("/repo/a"))
        .await
        .unwrap();
}

#[tokio::test]
async fn a_typed_request_that_may_have_started_is_kept() {
    // The prompt is not shown empty.
    let case = typed().await;
    assert!(case.cancel(false).await.is_err());
    // This daemon started after the claim, or a hook event is missing.
    for turns_seen_since in [Some(OffsetDateTime::now_utc()), None] {
        let seen = RecipientEvidence {
            prompt_empty: true,
            turns_seen_since,
        };
        assert!(case.cancel_seeing(seen).await.is_err());
    }
    // Not declared a duplicate.
    assert!(case
        .store
        .cancel_by_sender(
            &case.sender,
            &case.id,
            &SenderCancel::default(),
            seen(true),
            &case.registry
        )
        .await
        .is_err());
    // The recipient took any turn since.
    let case = typed().await;
    turn(
        &case.registry,
        OffsetDateTime::now_utc() - Duration::minutes(1),
    )
    .await;
    assert!(case.cancel(true).await.is_err());
    // The recipient's session is not in the registry.
    let mut case = typed().await;
    case.registry = Store::shared();
    assert!(case.cancel(true).await.is_err());
    // It never reported a turn by hook, so its stillness proves nothing.
    let mut case = typed().await;
    case.registry = Store::shared();
    case.registry
        .apply(&AgentEvent::Started {
            id: agent_id("%2", "peer"),
            at: OffsetDateTime::now_utc() - Duration::hours(1),
        })
        .await;
    assert!(case.cancel(true).await.is_err());

    let changes: [(&str, Change); 7] = [
        ("claimed long ago but typed moments ago", |row| {
            row.notified_at = Some(OffsetDateTime::now_utc());
        }),
        ("a turn ended while the reply was owed", |row| {
            row.turn_offer.get_or_insert_default().unanswered_stop_at = row.notified_at;
        }),
        ("typed moments ago", |row| {
            row.claimed_at = Some(OffsetDateTime::now_utc());
            row.notified_at = row.claimed_at;
        }),
        ("its turn was observed", |row| {
            row.wake_prompt_observed_at = row.claimed_at;
        }),
        ("claimed by the agent itself", |row| {
            row.claimed_at = row.notified_at.map(|at| at + Duration::seconds(1));
        }),
        ("still being typed", |row| {
            row.wake_delivery = Some(crate::collaboration::WakeDeliveryState::PromptWritten);
        }),
        ("no delivery recorded", |row| row.notified_at = None),
    ];
    for (why, change) in changes {
        let case = typed().await;
        case.edit(change).await;
        assert!(case.cancel(true).await.is_err(), "{why}");
        let row = case.store.row_for_test(&case.id).await.unwrap();
        assert_eq!(row.status, RequestStatus::Claimed, "{why}");
    }
    // Progress was posted.
    let case = typed().await;
    case.store
        .update_request(&case.recipient, &case.id, "on it".into())
        .await
        .unwrap();
    assert!(case.cancel(true).await.is_err());
}

#[tokio::test]
async fn a_duplicate_must_name_the_senders_other_open_request_to_that_recipient() {
    let case = typed().await;
    let cancel = |id: String, other: String| {
        let (store, sender, registry) = (&case.store, &case.sender, &case.registry);
        async move {
            store
                .cancel_by_sender(sender, &id, &duplicate_of(&other), seen(true), registry)
                .await
        }
    };
    let foreign = case
        .store
        .create(
            participant("%3", "third"),
            case.recipient.clone(),
            execute("/repo/c"),
        )
        .await
        .unwrap()
        .id;
    let elsewhere = case
        .store
        .create(
            case.sender.clone(),
            participant("%4", "fourth"),
            execute("/repo/d"),
        )
        .await
        .unwrap()
        .id;
    for other in [case.id.clone(), "req_none".into(), foreign, elsewhere] {
        assert!(
            cancel(case.id.clone(), other.clone()).await.is_err(),
            "{other}"
        );
    }
    // Two requests cannot each be cancelled as the other's duplicate.
    cancel(case.id.clone(), case.kept.clone()).await.unwrap();
    assert!(cancel(case.kept.clone(), case.id.clone()).await.is_err());
    assert_eq!(
        case.store.row_for_test(&case.kept).await.unwrap().status,
        RequestStatus::Queued
    );
}

/// The recipient pulled the request while Tend was about to type it: that is
/// its own claim, however still its session looks.
#[tokio::test]
async fn a_request_pulled_before_it_was_typed_was_read() {
    let store = mailbox();
    let (sender, recipient) = (participant("%1", "sender"), participant("%2", "peer"));
    let id = store
        .create(sender, recipient.clone(), execute("/repo/a"))
        .await
        .unwrap()
        .id;
    store.prepare_direct_wake(&recipient, &id).await.unwrap();
    store.claim_for(&recipient).await.unwrap();
    assert!(store.typed_recipient(&id).await.is_none());
}

struct Relayed {
    store: std::sync::Arc<CollaborationStore>,
    registry: crate::SharedStore,
    recipient: Participant,
    id: String,
    sender: SenderCancel,
}

impl Relayed {
    /// A notice an agent on another node sent here.
    async fn new() -> Self {
        let store = mailbox();
        let recipient = participant("%2", "peer");
        let node = NodeId::generate();
        let request = store
            .create(
                Participant::operator_console(),
                recipient.clone(),
                NewRequest {
                    source_node_id: Some(node.clone()),
                    initiator: Some(Box::new(participant("%9", "remote-agent"))),
                    ..notice()
                },
            )
            .await
            .unwrap();
        Self {
            store,
            registry: idle_registry().await,
            recipient,
            id: request.id,
            sender: SenderCancel {
                source_node_id: Some(node),
                initiator_session: Some("remote-agent".into()),
                duplicate_of: None,
            },
        }
    }

    async fn cancel(
        &self,
        sender: &SenderCancel,
    ) -> Result<CollaborationRequest, CollaborationError> {
        self.store
            .cancel_by_sender(
                &Participant::operator_console(),
                &self.id,
                sender,
                RecipientEvidence::default(),
                &self.registry,
            )
            .await
    }
}

#[tokio::test]
async fn an_unread_notice_is_cancelled_only_by_the_node_and_agent_that_sent_it() {
    let case = Relayed::new().await;
    let others = [
        SenderCancel {
            source_node_id: Some(NodeId::generate()),
            ..case.sender.clone()
        },
        SenderCancel {
            initiator_session: Some("someone-else".into()),
            ..case.sender.clone()
        },
        SenderCancel {
            initiator_session: None,
            ..case.sender.clone()
        },
    ];
    for other in others {
        assert!(matches!(
            case.cancel(&other).await,
            Err(CollaborationError::NotParticipant(_))
        ));
    }
    let done = case.cancel(&case.sender).await.unwrap();
    assert_eq!(done.status, RequestStatus::Cancelled);
    // The waker, with a list from before, types nothing for it either.
    assert!(matches!(
        case.store.reserve_typed_wake(&case.id).await.unwrap(),
        crate::collaboration::turn_offer::TypedWake::Refused
    ));
    // The recipient never receives it, and the retry reads the same row.
    assert!(case
        .store
        .claim_for(&case.recipient)
        .await
        .unwrap()
        .is_empty());
    case.cancel(&case.sender).await.unwrap();
}

#[tokio::test]
async fn a_notice_that_was_shown_is_not_cancelled() {
    // Read from the inbox.
    let case = Relayed::new().await;
    case.store.claim_for(&case.recipient).await.unwrap();
    assert!(case.cancel(&case.sender).await.is_err());
    // Offered at a turn boundary, which shows the body.
    let case = Relayed::new().await;
    case.store.set_hook_transport(true);
    let offers = case
        .store
        .offer_turn_boundary(&case.recipient, TurnBoundaryEvent::PromptSubmit, None, None)
        .await
        .unwrap();
    assert!(!offers.is_empty());
    assert!(case.cancel(&case.sender).await.is_err());
    // Offered, a request that expects a reply shows its body too.
    let store = mailbox();
    store.set_hook_transport(true);
    let (sender, recipient) = (participant("%1", "sender"), participant("%2", "peer"));
    let id = store
        .create(sender.clone(), recipient.clone(), execute("/repo/a"))
        .await
        .unwrap()
        .id;
    let offers = store
        .offer_turn_boundary(&recipient, TurnBoundaryEvent::PromptSubmit, None, None)
        .await
        .unwrap();
    assert!(!offers.is_empty());
    assert!(matches!(
        store
            .cancel_by_sender(
                &sender,
                &id,
                &SenderCancel::default(),
                seen(true),
                &Store::shared()
            )
            .await,
        Err(CollaborationError::NotCancellable { .. })
    ));
    // Pointed at by a wake.
    let case = Relayed::new().await;
    case.store
        .mark_wake_notified(&case.id, OffsetDateTime::now_utc())
        .await
        .unwrap();
    assert!(case.cancel(&case.sender).await.is_err());
}

/// A cancel and a read at the same moment: exactly one of them wins, and
/// what was cancelled was never handed over.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_cancel_racing_a_read_leaves_exactly_one_winner() {
    for round in 0..100 {
        let case = std::sync::Arc::new(Relayed::new().await);
        let start = std::sync::Arc::new(tokio::sync::Barrier::new(2));
        let reader = {
            let (case, start) = (case.clone(), start.clone());
            tokio::spawn(async move {
                start.wait().await;
                case.store.claim_for(&case.recipient).await.unwrap()
            })
        };
        let sending = {
            let (case, start) = (case.clone(), start.clone());
            tokio::spawn(async move {
                start.wait().await;
                case.cancel(&case.sender).await
            })
        };
        let (read, cancelled) = (reader.await.unwrap(), sending.await.unwrap());
        assert_ne!(read.is_empty(), cancelled.is_err(), "round {round}");
        let status = case.store.row_for_test(&case.id).await.unwrap().status;
        assert_eq!(
            status == RequestStatus::Cancelled,
            read.is_empty(),
            "round {round}"
        );
    }
}

/// The same for an execute request against the wake that would type it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_cancel_racing_the_typed_wake_leaves_exactly_one_winner() {
    for round in 0..100 {
        let store = mailbox();
        let registry = idle_registry().await;
        let (sender, recipient) = (participant("%1", "sender"), participant("%2", "peer"));
        let mut ids = Vec::new();
        for path in ["/repo/a", "/repo/b"] {
            ids.push(
                store
                    .create(sender.clone(), recipient.clone(), execute(path))
                    .await
                    .unwrap()
                    .id,
            );
        }
        let start = std::sync::Arc::new(tokio::sync::Barrier::new(2));
        let waker = {
            let (store, start, id) = (store.clone(), start.clone(), ids[0].clone());
            tokio::spawn(async move {
                start.wait().await;
                matches!(
                    store.prepare_direct_wake(&recipient, &id).await,
                    Ok(Some(_))
                )
            })
        };
        let sending = {
            let (store, id, other) = (store.clone(), ids[0].clone(), duplicate_of(&ids[1]));
            tokio::spawn(async move {
                start.wait().await;
                store
                    .cancel_by_sender(&sender, &id, &other, seen(true), &registry)
                    .await
                    .is_ok()
            })
        };
        let (typed, cancelled) = (waker.await.unwrap(), sending.await.unwrap());
        assert_ne!(typed, cancelled, "round {round}");
    }
}

/// A hook event of the recipient still in the spool was never applied, so
/// its session's stillness proves nothing. Another session's does not matter.
#[tokio::test]
async fn an_event_waiting_in_the_hook_spool_is_a_missing_turn() {
    use crate::hook_spool::{append, SpoolEntry};
    let dir = tempfile::tempdir().unwrap();
    let spool = dir.path().join("hook-spool.ndjson");
    let started = OffsetDateTime::now_utc();
    let read = || {
        let spool = Some(spool.clone());
        async move {
            RecipientEvidence::read(&participant("%2", "peer"), &[], started, spool)
                .await
                .turns_seen_since
        }
    };
    assert_eq!(read().await, Some(started));
    for (session, expected) in [("other", Some(started)), ("peer", None)] {
        let event = AgentEvent::Started {
            id: agent_id("%2", session),
            at: started,
        };
        let error = crate::ipc::RuntimeError::Daemon("down".into());
        append(&spool, &SpoolEntry::new(&event, None, &error)).unwrap();
        assert_eq!(read().await, expected, "{session}");
    }
}
