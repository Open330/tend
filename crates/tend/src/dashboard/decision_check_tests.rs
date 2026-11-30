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
