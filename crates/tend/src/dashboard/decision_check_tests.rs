//! `decision_submission_check_v1`: a client reopened after a kill
//! mid-submit reads what became of its kept key, and the check never
//! writes. Covers a lost response, a lost request, a changed item, someone
//! else's (or this sender's other) decision, an item gone, a review item,
//! another sender asking about the key (changed access), and a Fleet host.
use crate::collaboration::{
    CollaborationOptions, CollaborationStore, HumanAction, NewRequest, Participant, RequestStatus,
};
use crate::dashboard::{
    server::{router, AppState},
    DashboardConfig,
};
use crate::decision::Submission;
use crate::fleet::{FleetCommandResult, FleetOperation, FleetRuntime};
use crate::review::{ActorKind, NewReview, ReviewActor, ReviewStore, ReviewTarget};
use axum::{
    body::{to_bytes, Body},
    http::{header, Request, StatusCode},
};
use serde_json::{json, Value};
use std::sync::Arc;
use std::time::Duration;
use tower::ServiceExt;

const TOKEN: &str = "operator-token";
const K1: &str = "7a1c2b3a-0000-4000-8000-000000000001";
const K2: &str = "7a1c2b3a-0000-4000-8000-000000000002";

fn agent() -> Participant {
    serde_json::from_value(json!({
        "agent_kind": "codex", "agent_session_id": "agent", "pane": "%1",
        "room": {"host": "tmux", "socket": "default", "window_id": "@1"},
        "state": "idle", "launch_purpose": "worker"
    }))
    .unwrap()
}

fn console() -> Participant {
    Participant::console(agent().room)
}

async fn ask(mailbox: &CollaborationStore) -> String {
    let asker = agent();
    mailbox
        .create(
            asker.clone(),
            Participant::console(asker.room.clone()),
            NewRequest {
                body: "Which region?".into(),
                human_action: Some(HumanAction::Choice),
                ..NewRequest::default()
            },
        )
        .await
        .unwrap()
        .id
}

fn dashboard() -> AppState {
    let mut config = DashboardConfig::loopback_default();
    config.token = Some(TOKEN.into());
    AppState::new(
        crate::Store::shared(),
        Arc::new(config),
        Arc::new(crate::tmux::scanner::PaneCache::new(Duration::from_secs(1))),
        crate::session::PtySessionBackend::shared(),
    )
}

struct Fixture {
    state: AppState,
    mailbox: Arc<CollaborationStore>,
    question: String,
    review: String,
}

async fn fixture() -> Fixture {
    let mailbox = CollaborationStore::in_memory(CollaborationOptions::default());
    let question = ask(&mailbox).await;
    let reviews = ReviewStore::in_memory();
    let review = reviews
        .create(NewReview {
            target: ReviewTarget::Session {
                provider: None,
                session_id: "s".into(),
            },
            summary: "check the migration".into(),
            anchor: None,
            idempotency_key: None,
            requested_by: ReviewActor {
                kind: ActorKind::Agent,
                label: None,
            },
            decision: None,
        })
        .await
        .unwrap()
        .id;
    let state = dashboard()
        .with_reviews(reviews)
        .with_collaboration(Arc::clone(&mailbox));
    Fixture {
        state,
        mailbox,
        question,
        review,
    }
}

async fn post_as(
    state: &AppState,
    token: Option<&str>,
    uri: &str,
    body: &Value,
) -> (StatusCode, Value) {
    let mut request = Request::builder()
        .method("POST")
        .uri(uri)
        .header(header::CONTENT_TYPE, "application/json");
    if let Some(token) = token {
        request = request.header(header::AUTHORIZATION, format!("Bearer {token}"));
    }
    let response = router(state.clone())
        .oneshot(request.body(Body::from(body.to_string())).unwrap())
        .await
        .unwrap();
    let status = response.status();
    let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

async fn post(state: &AppState, uri: &str, body: &Value) -> (StatusCode, Value) {
    post_as(state, Some(TOKEN), uri, body).await
}

async fn check(state: &AppState, body: Value) -> (StatusCode, Value) {
    post(state, "/api/decisions/submissions", &body).await
}

impl Fixture {
    async fn answer(&self, key: &str, text: &str) -> (StatusCode, Value) {
        post(
            &self.state,
            &format!("/api/decisions/requests/{}", self.question),
            &json!({ "answer": text, "submission": key, "generation": 0 }),
        )
        .await
    }

    async fn check_question(&self, key: &str, generation: u64) -> (StatusCode, Value) {
        check(
            &self.state,
            json!({ "kind": "request", "id": self.question, "submission": key, "generation": generation }),
        )
        .await
    }

    async fn replies(&self) -> usize {
        let request = self
            .mailbox
            .peek_for(&agent(), &self.question)
            .await
            .unwrap();
        usize::from(request.reply.is_some()) + request.late_replies.len()
    }
}

#[tokio::test]
async fn killed_after_the_answer_landed_reads_recorded_and_writes_nothing() {
    let f = fixture().await;
    // The app was killed before it read this response.
    let (status, _) = f.answer(K1, "eu-west").await;
    assert_eq!(status, StatusCode::OK);
    let (status, body) = f.check_question(K1, 0).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["receipt"]["state"], "recorded");
    assert_eq!(body["receipt"]["submission"], K1);
    let (_, again) = f.check_question(K1, 0).await;
    assert_eq!(again, body);
    assert_eq!(f.replies().await, 1);
}

#[tokio::test]
async fn killed_before_the_answer_was_sent_reads_pending_and_sends_nothing() {
    let f = fixture().await;
    let (status, body) = f.check_question(K1, 0).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        body["receipt"],
        json!({ "state": "pending", "generation": 0 })
    );
    assert_eq!(f.replies().await, 0, "a check is never a resend");
    // The person sends it again under the same key: recorded once.
    assert_eq!(f.answer(K1, "eu-west").await.0, StatusCode::OK);
    assert_eq!(
        f.check_question(K1, 0).await.1["receipt"]["state"],
        "recorded"
    );
}

#[tokio::test]
async fn an_item_changed_since_the_draft_reads_changed() {
    let f = fixture().await;
    f.mailbox
        .update_request(&agent(), &f.question, "Also: cost matters.".into())
        .await
        .unwrap();
    let (_, body) = f.check_question(K1, 0).await;
    assert_eq!(
        body["receipt"],
        json!({ "state": "changed", "generation": 1 })
    );
    // Read at the new generation, it is pending again.
    let (_, body) = f.check_question(K1, 1).await;
    assert_eq!(body["receipt"]["state"], "pending");
    assert_eq!(f.replies().await, 0);
}

#[tokio::test]
async fn someone_elses_answer_reads_answered_elsewhere() {
    let f = fixture().await;
    f.mailbox
        .reply_as_operator(
            &console(),
            &f.question,
            RequestStatus::Completed,
            "us-east".into(),
            None,
            None,
            Some(Submission {
                key: K2.into(),
                actor: "device:dev_phone".into(),
                by: Some("app:phone".into()),
            }),
        )
        .await
        .unwrap();
    let (_, body) = f.check_question(K1, 0).await;
    assert_eq!(body["receipt"]["state"], "answered_elsewhere", "{body}");
    assert_eq!(body["receipt"]["answer"], "us-east");
}

#[tokio::test]
async fn this_senders_other_key_reads_recorded_earlier() {
    let f = fixture().await;
    assert_eq!(f.answer(K2, "eu-west, edited").await.0, StatusCode::OK);
    let (_, body) = f.check_question(K1, 0).await;
    assert_eq!(body["receipt"]["state"], "recorded_earlier", "{body}");
}

#[tokio::test]
async fn another_sender_asking_about_the_key_is_not_told_recorded() {
    // Access changed: the key was recorded under a paired phone, and the
    // operator's token asks about it. Keys are per sender, so it is
    // someone else's decision here.
    let f = fixture().await;
    f.mailbox
        .reply_as_operator(
            &console(),
            &f.question,
            RequestStatus::Completed,
            "eu-west".into(),
            None,
            None,
            Some(Submission {
                key: K1.into(),
                actor: "device:dev_phone".into(),
                by: Some("app:phone".into()),
            }),
        )
        .await
        .unwrap();
    let (_, body) = f.check_question(K1, 0).await;
    assert_eq!(body["receipt"]["state"], "answered_elsewhere", "{body}");
}

#[tokio::test]
async fn without_credentials_nothing_is_said() {
    let f = fixture().await;
    let body = json!({ "kind": "request", "id": f.question, "submission": K1 });
    let (status, _) = post_as(&f.state, None, "/api/decisions/submissions", &body).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let (status, _) = post_as(&f.state, Some("wrong"), "/api/decisions/submissions", &body).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn a_missing_item_reads_gone_and_a_bad_key_is_refused() {
    let f = fixture().await;
    let (_, body) = check(
        &f.state,
        json!({ "kind": "request", "id": "req_nope", "submission": K1 }),
    )
    .await;
    assert_eq!(body["receipt"]["state"], "gone");
    let (status, _) = check(
        &f.state,
        json!({ "kind": "request", "id": f.question, "submission": "not-a-uuid" }),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn a_review_decision_reads_pending_then_recorded() {
    let f = fixture().await;
    let ask = json!({ "kind": "review", "id": f.review, "submission": K1, "generation": 1 });
    let (_, body) = check(&f.state, ask.clone()).await;
    assert_eq!(body["receipt"]["state"], "pending", "{body}");
    let (status, _) = post(
        &f.state,
        &format!("/api/decisions/reviews/{}", f.review),
        &json!({ "disposition": "accepted", "submission": K1, "generation": 1 }),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let (_, body) = check(&f.state, ask).await;
    assert_eq!(body["receipt"]["state"], "recorded", "{body}");
}

fn fleet_host(alias: &str) -> crate::fleet::FleetHostSnapshot {
    serde_json::from_value(json!({
        "alias": alias, "local": false, "ssh_target": alias, "labels": {}, "annotations": {},
        "mode": "control", "state": "online",
        "capabilities": [crate::fleet::FLEET_DECISION_SUBMISSION_CAPABILITY],
    }))
    .unwrap()
}

#[tokio::test]
async fn a_receipt_check_cannot_settle_on_the_replacement_for_a_fleet_alias() {
    let f = fixture().await;
    let store = Arc::new(crate::fleet::FleetStore::new());
    let original = crate::fleet::NodeId::generate();
    let mut host = fleet_host("mini");
    host.node_id = Some(original.clone());
    host.capabilities
        .push(crate::decision::SUBMISSION_CHECK_CAPABILITY.into());
    store.upsert_host(host.clone()).await;
    let (runtime, mut commands) = FleetRuntime::new(store.clone());
    let state = f.state.with_fleet(Some(runtime));
    let ask = json!({ "kind": "review", "id": f.review, "host": "mini",
        "host_node": original, "submission": K1, "generation": 1 });
    let original_reply = async {
        let command = commands.recv().await.unwrap();
        assert_eq!(command.expected_node.as_ref(), host.node_id.as_ref());
        assert!(matches!(
            command.operation,
            FleetOperation::ReviewSubmissionCheck { .. }
        ));
        command
            .reply
            .send(Ok(FleetCommandResult::review_submission_check(
                json!({ "state": "pending", "generation": 1 }),
            )))
            .unwrap();
    };
    let ((status, body), ()) = tokio::join!(check(&state, ask.clone()), original_reply);
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["receipt"]["state"], "pending", "{body}");

    host.node_id = Some(crate::fleet::NodeId::generate());
    store.upsert_host(host).await;
    let (status, body) = check(&state, ask).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["receipt"]["state"], "unknown", "{body}");
    assert!(
        tokio::time::timeout(std::time::Duration::from_millis(20), commands.recv())
            .await
            .is_err()
    );
}

#[tokio::test]
async fn over_fleet_the_hosts_own_record_is_read() {
    let remote = CollaborationStore::in_memory(CollaborationOptions::default());
    let question = ask(&remote).await;
    let store = Arc::new(crate::fleet::FleetStore::new());
    let mut here = fleet_host("here");
    here.local = true;
    store.upsert_host(here).await;
    store.upsert_host(fleet_host("mini")).await;
    let (runtime, mut commands) = FleetRuntime::new(store);
    let host_store = Arc::clone(&remote);
    tokio::spawn(async move {
        while let Some(command) = commands.recv().await {
            let console = console();
            let result = match command.operation {
                FleetOperation::CollaborationGet { request_id, .. } => host_store
                    .peek_for(&console, &request_id)
                    .await
                    .map(FleetCommandResult::collaboration_request)
                    .map_err(|e| e.to_string()),
                FleetOperation::DecisionAnswer {
                    request_id,
                    status,
                    body,
                    generation,
                    submission,
                    ..
                } => host_store
                    .reply_as_operator(
                        &console,
                        &request_id,
                        status,
                        body,
                        None,
                        generation,
                        Some(submission),
                    )
                    .await
                    .map(FleetCommandResult::collaboration_request)
                    .map_err(|e| e.to_string()),
                other => Err(format!("unexpected {other:?}")),
            };
            let _ = command.reply.send(result);
        }
    });
    let state = dashboard().with_fleet(Some(runtime));
    let ask = json!({ "kind": "request", "id": question, "host": "mini", "submission": K1, "generation": 0 });
    let (_, body) = check(&state, ask.clone()).await;
    assert_eq!(body["receipt"]["state"], "pending", "{body}");
    let (status, _) = post(
        &state,
        &format!("/api/decisions/requests/{question}"),
        &json!({ "answer": "eu-west", "host": "mini", "submission": K1, "generation": 0 }),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let (_, body) = check(&state, ask).await;
    assert_eq!(body["receipt"]["state"], "recorded", "{body}");
    let unknown = json!({ "kind": "request", "id": question, "host": "nowhere", "submission": K1 });
    assert_eq!(check(&state, unknown).await.0, StatusCode::NOT_FOUND);
}

fn run_review_check_relay(
    mut commands: crate::fleet::FleetCommandReceiver,
    reviews: ReviewStore,
    mailbox: Arc<CollaborationStore>,
) -> tokio::task::JoinHandle<()> {
    use crate::decision_queue::{read_history, read_pending};
    tokio::spawn(async move {
        while let Some(command) = commands.recv().await {
            let result = match (command.host.as_str(), command.operation) {
                ("legacy", FleetOperation::DecisionQueue { limit, .. }) => {
                    FleetCommandResult::decision_queue(
                        read_pending(&reviews, &mailbox, &[], limit, true).await,
                    )
                }
                (
                    "legacy",
                    FleetOperation::DecisionHistory {
                        limit,
                        include_closures: false,
                        ..
                    },
                ) => FleetCommandResult::decision_history(
                    read_history(&reviews, &mailbox, limit, true, false).await,
                ),
                ("upgraded", FleetOperation::ReviewSubmissionCheck { check, .. }) => {
                    FleetCommandResult::review_submission_check(check.read(&reviews).await.unwrap())
                }
                other => panic!("unexpected Fleet operation {other:?}"),
            };
            command.reply.send(Ok(result)).unwrap();
        }
    })
}

#[tokio::test]
async fn fleet_review_check_uses_legacy_lists_or_the_exact_receipt() {
    use crate::decision::SUBMISSION_CHECK_CAPABILITY;
    use crate::fleet::{FLEET_DECISION_HISTORY_CAPABILITY, FLEET_DECISION_QUEUE_CAPABILITY};

    let remote = fixture().await;
    let store = Arc::new(crate::fleet::FleetStore::new());
    let mut legacy = fleet_host("legacy");
    legacy.capabilities.extend([
        FLEET_DECISION_QUEUE_CAPABILITY.into(),
        FLEET_DECISION_HISTORY_CAPABILITY.into(),
    ]);
    let mut upgraded = legacy.clone();
    upgraded.alias = "upgraded".into();
    let upgraded_node = crate::fleet::NodeId::generate();
    upgraded.node_id = Some(upgraded_node.clone());
    upgraded
        .capabilities
        .push(SUBMISSION_CHECK_CAPABILITY.into());
    store.upsert_host(legacy).await;
    store.upsert_host(upgraded).await;
    let (runtime, commands) = FleetRuntime::new(store);
    let reviews = remote.state.reviews.clone();
    let mailbox = Arc::clone(&remote.mailbox);
    let relay = run_review_check_relay(commands, reviews, mailbox);
    let state = dashboard().with_fleet(Some(runtime));
    let receipt = async |host: &str, id: &str, generation: u64, key: &str, actor: &str| {
        let check = super::SubmissionCheck {
            kind: super::CheckKind::Review,
            id: id.into(),
            host: Some(host.into()),
            host_node: (host == "upgraded").then(|| upgraded_node.clone()),
            submission: key.into(),
            generation: Some(generation),
        };
        let mine = Submission {
            key: key.into(),
            actor: actor.into(),
            by: None,
        };
        let (status, body) = super::check_submission(&state, &check, &mine, false).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        body["receipt"].clone()
    };

    let id = &remote.review;
    let actor = "web:token";
    assert_eq!(
        receipt("legacy", id, 1, K1, actor).await,
        json!({"state": "pending", "generation": 1})
    );
    let (status, _) = post(
        &remote.state,
        &format!("/api/decisions/reviews/{id}"),
        &json!({"disposition": "accepted", "generation": 1, "submission": K1}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    for host in ["legacy", "upgraded"] {
        assert_eq!(
            receipt(host, id, 1, K1, actor).await,
            json!({"state": "recorded", "submission": K1})
        );
        assert_eq!(
            receipt(host, id, 2, K1, actor).await,
            json!({"state": "changed", "generation": 1})
        );
        for (key, sender, expected) in [
            (K2, actor, "recorded_earlier"),
            (K1, "device:other", "answered_elsewhere"),
        ] {
            assert_eq!(receipt(host, id, 1, key, sender).await["state"], expected);
        }
    }
    for (host, expected) in [("legacy", "unknown"), ("upgraded", "gone")] {
        assert_eq!(
            receipt(host, "missing", 1, K1, actor).await["state"],
            expected
        );
    }
    drop(state);
    relay.await.unwrap();
}

/// A paired device's receipt check never learns about an external
/// participant's card: one reads as gone, here and on a Fleet host, and its
/// answer is never returned. The operator's check, and a device's check of an
/// ordinary question, are unchanged.
#[tokio::test]
#[allow(clippy::too_many_lines)] // one matrix: here, a filtering host, an older host
async fn a_device_receipt_check_reads_an_external_card_as_gone() {
    let f = fixture().await;
    let mut outside = agent();
    outside.agent_session_id = "external:p1:e1".into();
    let external = f
        .mailbox
        .create(
            outside.clone(),
            Participant::console(outside.room.clone()),
            NewRequest {
                body: "Which repo?".into(),
                human_action: Some(HumanAction::Choice),
                ..NewRequest::default()
            },
        )
        .await
        .unwrap()
        .id;
    for id in [&external, &f.question] {
        f.mailbox
            .reply_as_operator(
                &console(),
                id,
                RequestStatus::Completed,
                "SECRET ANSWER".into(),
                None,
                None,
                Some(Submission {
                    key: K2.into(),
                    actor: "web:token".into(),
                    by: None,
                }),
            )
            .await
            .unwrap();
    }
    // An assignment the operator sent TO an external participant, with its
    // reply unread: a device's check must neither show it nor mark it read.
    let assignment = f
        .mailbox
        .external_dispatch(
            console(),
            Participant::external("dots", "eng-1"),
            NewRequest {
                kind: crate::collaboration::RequestKind::Task,
                body: "outside work".into(),
                expects_reply: true,
                task_contract: Some(crate::collaboration::TaskContract {
                    version: 1,
                    task_id: "T-1".into(),
                    objective: "do it".into(),
                    acceptance_criteria: vec!["done".into()],
                    basis_revision: None,
                    inputs: Vec::new(),
                }),
                ..NewRequest::default()
            },
            None,
        )
        .await
        .unwrap()
        .id;
    let mut rows = std::collections::HashMap::new();
    for id in [&external, &assignment] {
        rows.insert(
            id.clone(),
            f.mailbox.peek_for(&console(), id).await.unwrap(),
        );
    }
    let store = Arc::new(crate::fleet::FleetStore::new());
    let mut capable = fleet_host("mini");
    capable
        .capabilities
        .push(crate::fleet::FLEET_DEVICE_DECISIONS_CAPABILITY.into());
    // Its snapshot says it takes a device's reads; the relay connected now
    // does not, so the Fleet manager refuses a device's read at dispatch.
    let mut refusing = capable.clone();
    refusing.alias = "stale".into();
    refusing.ssh_target = "stale".into();
    // Hosts answering a device's read of the row in other shapes than the
    // source daemon's not-found: with its id redacted, or refused as not
    // addressed. Each must read exactly as an unknown id.
    for alias in ["redacted", "foreign"] {
        let mut host = capable.clone();
        host.alias = alias.into();
        host.ssh_target = alias.into();
        store.upsert_host(host).await;
    }
    store.upsert_host(capable).await;
    store.upsert_host(refusing).await;
    store.upsert_host(fleet_host("old")).await;
    let (runtime, mut commands) = FleetRuntime::new(store);
    let asked = Arc::new(std::sync::Mutex::new(Vec::<(String, bool, bool)>::new()));
    let log = Arc::clone(&asked);
    tokio::spawn(async move {
        while let Some(command) = commands.recv().await {
            let FleetOperation::CollaborationGet {
                request_id,
                peek,
                device,
                ..
            } = command.operation
            else {
                let _ = command.reply.send(Err("unexpected".into()));
                continue;
            };
            log.lock()
                .unwrap()
                .push((command.host.clone(), peek, device));
            if command.host == "stale" && (peek || device) {
                let _ = command.reply.send(Err(format!(
                    "{}: host 'stale' does not take a paired device's decisions",
                    crate::fleet::DEVICE_DECISION_REFUSED
                )));
                continue;
            }
            if device && rows.contains_key(&request_id) {
                if command.host == "redacted" {
                    let mut row = rows[&request_id].clone();
                    row.id = "[external]".into();
                    let _ = command
                        .reply
                        .send(Ok(FleetCommandResult::collaboration_request(row)));
                    continue;
                }
                if command.host == "foreign" {
                    let _ = command.reply.send(Err(format!(
                        "reading collaboration request: request {request_id} does not belong to the calling participant"
                    )));
                    continue;
                }
            }
            // The relay passes the host's own words on as an error.
            let result = rows
                .get(&request_id)
                .cloned()
                .map(FleetCommandResult::collaboration_request)
                .ok_or_else(|| {
                    format!("reading collaboration request: request not found: {request_id}")
                });
            let _ = command.reply.send(result);
        }
    });
    let state = f.state.with_fleet(Some(runtime));
    let mine = Submission {
        key: K1.into(),
        actor: "device:dev_phone".into(),
        by: None,
    };
    let check = |id: &str, host: Option<&str>| super::SubmissionCheck {
        kind: super::CheckKind::Request,
        id: id.into(),
        host: host.map(str::to_owned),
        host_node: None,
        submission: K1.into(),
        generation: None,
    };
    let unknown = "req_0123456789abcdef_9";
    for host in [
        None,
        Some("mini"),
        Some("old"),
        Some("stale"),
        Some("redacted"),
        Some("foreign"),
    ] {
        let (unknown_status, unknown_body) =
            super::check_submission(&state, &check(unknown, host), &mine, true).await;
        assert_eq!(unknown_status, StatusCode::OK, "{host:?} {unknown_body}");
        for id in [&external, &assignment] {
            let (status, body) =
                super::check_submission(&state, &check(id, host), &mine, true).await;
            assert_eq!(status, unknown_status, "{host:?} {body}");
            assert_eq!(body, unknown_body, "{host:?}");
        }
        let expected = if matches!(host, Some("old" | "stale")) {
            "unknown"
        } else {
            "gone"
        };
        assert_eq!(
            unknown_body["receipt"]["state"], expected,
            "{host:?} {unknown_body}"
        );
    }
    let device_reads: Vec<(String, bool, bool)> = asked.lock().unwrap().clone();
    // The owner reads as before (an acknowledging read, not a device's),
    // so a stale snapshot never refuses the owner.
    for host in [None, Some("mini"), Some("stale")] {
        let (_, owner) =
            super::check_submission(&state, &check(&external, host), &mine, false).await;
        assert!(owner.to_string().contains("SECRET"), "{host:?} {owner}");
    }
    let owner_reads: Vec<_> = asked.lock().unwrap()[device_reads.len()..].to_vec();
    assert!(
        !owner_reads.is_empty() && owner_reads.iter().all(|(_, peek, device)| !peek && !device),
        "{owner_reads:?}"
    );
    // A device's checks went only to hosts whose snapshot takes them, and
    // always as a device's non-acknowledging read.
    assert!(
        device_reads
            .iter()
            .all(|(host, _, _)| ["mini", "stale", "redacted", "foreign"].contains(&host.as_str())),
        "{device_reads:?}"
    );
    assert!(
        device_reads
            .iter()
            .all(|(_, peek, device)| *peek && *device),
        "{device_reads:?}"
    );
    let row = f.mailbox.peek_for(&console(), &assignment).await.unwrap();
    assert!(row.reply_read_at.is_none());
    let (_, ordinary) =
        super::check_submission(&state, &check(&f.question, None), &mine, true).await;
    assert!(ordinary.to_string().contains("SECRET"), "{ordinary}");
}

/// A paired device's review receipt check over Fleet goes only to a host
/// whose decision reads leave external cards out at the source, as every
/// other device read: an older host, or one that checks receipts but does not
/// filter, reads as unknown and is not asked. On a filtering host without
/// the exact check, the fallback lists are read without external cards. The
/// owner's check reads an older host's whole lists, as before.
#[tokio::test]
#[allow(clippy::too_many_lines)] // one matrix: three hosts, device and owner
async fn a_device_review_check_reads_only_filtering_hosts_and_filtered_lists() {
    use crate::collaboration::ExternalCards;
    use crate::decision::SUBMISSION_CHECK_CAPABILITY;
    use crate::decision_queue::{read_history_for, read_pending_for};
    use crate::fleet::{
        FLEET_DECISION_EXTERNAL_FILTER_CAPABILITY, FLEET_DECISION_HISTORY_CAPABILITY,
        FLEET_DECISION_QUEUE_CAPABILITY,
    };

    let remote = fixture().await;
    let store = Arc::new(crate::fleet::FleetStore::new());
    let mut old = fleet_host("old");
    old.capabilities.extend([
        FLEET_DECISION_QUEUE_CAPABILITY.into(),
        FLEET_DECISION_HISTORY_CAPABILITY.into(),
    ]);
    let mut filtering = old.clone();
    filtering.alias = "filtering".into();
    filtering.capabilities.extend([
        FLEET_DECISION_EXTERNAL_FILTER_CAPABILITY.into(),
        crate::fleet::FLEET_DEVICE_REDACTION_CAPABILITY.into(),
    ]);
    let mut exact = old.clone();
    exact.alias = "exact".into();
    exact.capabilities.push(SUBMISSION_CHECK_CAPABILITY.into());
    let mut current = filtering.clone();
    current.alias = "current".into();
    current
        .capabilities
        .push(SUBMISSION_CHECK_CAPABILITY.into());
    for host in [old, filtering, exact, current] {
        store.upsert_host(host).await;
    }
    let (runtime, mut commands) = FleetRuntime::new(store);
    let asked = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let log = Arc::clone(&asked);
    let reviews = remote.state.reviews.clone();
    let mailbox = Arc::clone(&remote.mailbox);
    let relay = tokio::spawn(async move {
        while let Some(command) = commands.recv().await {
            let host = command.host.clone();
            let result = match command.operation {
                FleetOperation::DecisionQueue { limit, external } => {
                    log.lock()
                        .unwrap()
                        .push(format!("{host}:queue:{external:?}"));
                    FleetCommandResult::decision_queue(
                        read_pending_for(&reviews, &mailbox, &[], limit, true, external).await,
                    )
                }
                FleetOperation::DecisionHistory {
                    limit,
                    hide_external,
                    ..
                } => {
                    log.lock()
                        .unwrap()
                        .push(format!("{host}:history:{hide_external}"));
                    FleetCommandResult::decision_history(
                        read_history_for(&reviews, &mailbox, limit, true, false, hide_external)
                            .await,
                    )
                }
                // The device flag rides the exact check, so the Fleet
                // manager can hold it to the relay connected now.
                FleetOperation::ReviewSubmissionCheck { check, device } => {
                    log.lock().unwrap().push(format!("{host}:exact:{device}"));
                    FleetCommandResult::review_submission_check(check.read(&reviews).await.unwrap())
                }
                other => panic!("unexpected Fleet operation {other:?}"),
            };
            command.reply.send(Ok(result)).unwrap();
        }
    });
    let state = dashboard().with_fleet(Some(runtime));
    let receipt = async |host: &str, device: bool| {
        let check = super::SubmissionCheck {
            kind: super::CheckKind::Review,
            id: remote.review.clone(),
            host: Some(host.into()),
            host_node: None,
            submission: K1.into(),
            generation: Some(1),
        };
        let mine = Submission {
            key: K1.into(),
            actor: if device { "device:phone" } else { "web:token" }.into(),
            by: None,
        };
        let (status, body) = super::check_submission(&state, &check, &mine, device).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        body["receipt"].clone()
    };
    for host in ["old", "exact"] {
        assert_eq!(
            receipt(host, true).await,
            json!({"state": "unknown"}),
            "{host}"
        );
    }
    assert!(asked.lock().unwrap().is_empty(), "{asked:?}");
    assert_eq!(
        receipt("current", true).await,
        json!({"state": "pending", "generation": 1})
    );
    assert_eq!(asked.lock().unwrap().clone(), ["current:exact:true"]);
    asked.lock().unwrap().clear();
    receipt("current", false).await;
    assert_eq!(asked.lock().unwrap().clone(), ["current:exact:false"]);
    asked.lock().unwrap().clear();
    assert_eq!(
        receipt("filtering", true).await,
        json!({"state": "pending", "generation": 1})
    );
    assert_eq!(
        asked.lock().unwrap().clone(),
        [format!("filtering:queue:{:?}", ExternalCards::Hide)]
    );
    // Past the queue (decided), the fallback reads the history, filtered.
    asked.lock().unwrap().clear();
    let (status, _) = post(
        &remote.state,
        &format!("/api/decisions/reviews/{}", remote.review),
        &json!({"disposition": "accepted", "generation": 1, "submission": K2}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    receipt("filtering", true).await;
    assert_eq!(
        asked.lock().unwrap().clone(),
        [
            format!("filtering:queue:{:?}", ExternalCards::Hide),
            "filtering:history:true".to_owned()
        ]
    );
    // The owner reads an older host's whole lists.
    asked.lock().unwrap().clear();
    receipt("old", false).await;
    assert_eq!(
        asked.lock().unwrap().clone(),
        [
            format!("old:queue:{:?}", ExternalCards::Include),
            "old:history:false".to_owned()
        ]
    );
    drop(state);
    relay.await.unwrap();
}
