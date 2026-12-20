//! Fault injection for `decision_submission_v1`: a response lost after
//! the decision was applied, a request cut off before it, a handler dropped
//! mid-write, concurrent tries of one key, a competing answer (identical
//! words included), a stale generation, and the same over Fleet with a
//! host that checks keys and one too old to. The asker never gets a second
//! reply, and every refusal leaves the item as it was.
use crate::collaboration::{
    CollaborationOptions, CollaborationStore, HumanAction, NewRequest, Participant, RequestStatus,
};
use crate::dashboard::{
    server::{router, AppState},
    DashboardConfig,
};
use crate::decision::Submission;
use crate::fleet::{FleetCommandResult, FleetOperation, FleetRuntime, HostAccessMode};
use crate::review::{ActorKind, NewReview, ReviewActor, ReviewStore, ReviewTarget};
use axum::{
    body::{to_bytes, Body},
    http::{header, Request, StatusCode},
};
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tower::ServiceExt;

const TOKEN: &str = "operator-token";
const K1: &str = "6f1c2b3a-0000-4000-8000-000000000001";
const K2: &str = "6f1c2b3a-0000-4000-8000-000000000002";
const K3: &str = "6f1c2b3a-0000-4000-8000-000000000003";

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

/// Someone else's keyed decision (a paired phone).
fn phone(key: &str) -> Submission {
    Submission {
        key: key.into(),
        actor: "device:dev_phone".into(),
        by: Some("app:phone#dev_phon".into()),
    }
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

async fn post(state: &AppState, uri: &str, body: &Value) -> (StatusCode, Value) {
    let response = router(state.clone())
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(uri)
                .header(header::CONTENT_TYPE, "application/json")
                .header(header::AUTHORIZATION, format!("Bearer {TOKEN}"))
                .body(Body::from(body.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = response.status();
    let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

/// The replies the asker got: the one terminal reply, plus any late one.
async fn replies(mailbox: &CollaborationStore, id: &str) -> usize {
    let request = mailbox.peek_for(&agent(), id).await.unwrap();
    usize::from(request.reply.is_some()) + request.late_replies.len()
}

impl Fixture {
    fn answer_uri(&self) -> String {
        format!("/api/decisions/requests/{}", self.question)
    }

    fn review_uri(&self) -> String {
        format!("/api/decisions/reviews/{}", self.review)
    }

    async fn answer(&self, key: &str, text: &str, generation: u64) -> (StatusCode, Value) {
        post(
            &self.state,
            &self.answer_uri(),
            &json!({ "answer": text, "submission": key, "generation": generation }),
        )
        .await
    }

    async fn replies(&self) -> usize {
        replies(&self.mailbox, &self.question).await
    }
}

#[tokio::test]
async fn a_response_lost_after_apply_is_read_back_as_recorded_once() {
    let f = fixture().await;
    let (status, body) = f.answer(K1, "eu-west", 0).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["receipt"]["state"], "recorded");
    assert_eq!(body["receipt"]["submission"], K1);
    // The client never saw that: it sends the same submission again.
    for _ in 0..2 {
        let (status, again) = f.answer(K1, "eu-west", 0).await;
        assert_eq!(status, StatusCode::OK, "{again}");
        assert_eq!(again["receipt"]["state"], "recorded");
    }
    assert_eq!(f.replies().await, 1, "the asker got one reply");
    let request = f.mailbox.peek_for(&agent(), &f.question).await.unwrap();
    let recorded = request.reply.unwrap().submission.unwrap();
    assert_eq!(recorded.key, K1);
    assert_eq!(recorded.actor, "web:token");
}

#[tokio::test]
async fn a_request_lost_before_apply_records_on_its_retry() {
    let f = fixture().await;
    // Nothing reached tendd the first time; the retry is the first it sees.
    let (status, body) = f.answer(K1, "us-east", 0).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(f.replies().await, 1);
}

#[tokio::test]
async fn concurrent_tries_of_one_key_record_it_once() {
    let f = fixture().await;
    let (a, b, c) = tokio::join!(
        f.answer(K1, "eu-west", 0),
        f.answer(K1, "eu-west", 0),
        f.answer(K1, "eu-west", 0)
    );
    for (status, body) in [a, b, c] {
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["receipt"]["state"], "recorded");
    }
    assert_eq!(f.replies().await, 1);
}

#[tokio::test]
async fn a_handler_dropped_mid_write_leaves_nothing_stuck() {
    let f = fixture().await;
    // The client goes away at once: the handler future is dropped.
    let uri = f.answer_uri();
    let body = json!({ "answer": "eu-west", "submission": K1, "generation": 0 });
    let _ = tokio::time::timeout(Duration::ZERO, post(&f.state, &uri, &body)).await;
    tokio::task::yield_now().await;
    // Its retry, whether or not the first write landed, is this decision.
    let (status, body) = f.answer(K1, "eu-west", 0).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["receipt"]["state"], "recorded");
    assert_eq!(f.replies().await, 1);
}

#[tokio::test]
async fn identical_words_under_someone_elses_key_are_not_mine() {
    let f = fixture().await;
    f.mailbox
        .reply_as_operator(
            &console(),
            &f.question,
            RequestStatus::Completed,
            "eu-west".into(),
            None,
            None,
            Some(phone(K3)),
        )
        .await
        .unwrap();
    let (status, body) = f.answer(K1, "eu-west", 0).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["receipt"]["state"], "answered_elsewhere");
    assert_eq!(body["receipt"]["answer"], "eu-west");
    assert_eq!(body["receipt"]["by"], "app:phone#dev_phon");
    assert_eq!(f.replies().await, 1);
}

#[tokio::test]
async fn an_answer_without_a_key_is_answered_elsewhere() {
    let f = fixture().await;
    // The Mac app, say: no key at all.
    f.mailbox
        .reply(
            &console(),
            &f.question,
            RequestStatus::Completed,
            "ap-south".into(),
            Vec::new(),
        )
        .await
        .unwrap();
    let (status, body) = f.answer(K1, "eu-west", 0).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["receipt"]["state"], "answered_elsewhere");
    assert_eq!(body["receipt"]["answer"], "ap-south");
    assert_eq!(body["receipt"]["outcome"], "completed");
    assert_eq!(f.replies().await, 1);
}

#[tokio::test]
async fn an_edited_retry_after_a_lost_answer_says_the_earlier_one_was_recorded() {
    let f = fixture().await;
    assert_eq!(f.answer(K1, "eu-west", 0).await.0, StatusCode::OK);
    // The person edited the draft and sent it: a new key, the same sender.
    let (status, body) = f.answer(K2, "eu-west, final", 0).await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(body["receipt"]["state"], "recorded_earlier");
    assert_eq!(body["receipt"]["answer"], "eu-west");
    assert_eq!(f.replies().await, 1);
}

#[tokio::test]
async fn a_stale_generation_is_refused_without_side_effects() {
    let f = fixture().await;
    f.mailbox
        .update_request(
            &agent(),
            &f.question,
            "Also: cost matters more than latency.".into(),
        )
        .await
        .unwrap();
    let (status, body) = f.answer(K1, "eu-west", 0).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["receipt"]["state"], "changed");
    assert_eq!(body["receipt"]["generation"], 1);
    assert_eq!(f.replies().await, 0, "nothing was recorded");
    let request = f.mailbox.peek_for(&agent(), &f.question).await.unwrap();
    assert!(!request.status.is_terminal(), "the question is still open");
    // The queue lists what was added, with the generation that reads it.
    let entry = crate::decision_queue::HumanRequestEntry::from_request(&request);
    assert_eq!(entry.generation, Some(1));
    assert_eq!(entry.updates.len(), 1);
    assert_eq!(
        entry.updates[0].body,
        "Also: cost matters more than latency."
    );
    let (status, body) = f.answer(K2, "us-east", 1).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(f.replies().await, 1);
}

#[tokio::test]
async fn a_key_reused_for_another_decision_is_refused() {
    let f = fixture().await;
    assert_eq!(f.answer(K1, "eu-west", 0).await.0, StatusCode::OK);
    let (status, _) = f.answer(K1, "us-east", 0).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    let (status, _) = post(
        &f.state,
        &f.answer_uri(),
        &json!({ "answer": "x", "submission": "not-a-uuid" }),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(f.replies().await, 1);
}

#[tokio::test]
async fn an_answer_without_the_new_fields_works_as_before() {
    let f = fixture().await;
    let (status, body) = post(&f.state, &f.answer_uri(), &json!({ "answer": "eu-west" })).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (status, _) = post(&f.state, &f.answer_uri(), &json!({ "answer": "eu-west" })).await;
    assert_eq!(
        status,
        StatusCode::OK,
        "an identical retry is still a replay"
    );
    assert_eq!(f.replies().await, 1);
}

#[test]
fn a_signed_in_operator_is_keyed_by_issuer_and_subject() {
    let account = json!({ "issuer": "https://id.example", "subject": "u-1", "email": "a@b" });
    assert_eq!(
        super::actor(None, "web:a@b", &account),
        "oidc:https://id.example#u-1"
    );
    assert_eq!(
        super::actor(None, "web:token", &json!({ "credential": "token" })),
        "web:token"
    );
}

#[tokio::test]
async fn review_decisions_replay_conflict_and_check_the_generation() {
    let f = fixture().await;
    let decide = |key: &'static str, disposition: &'static str, generation: u64| {
        let uri = f.review_uri();
        let state = f.state.clone();
        async move {
            post(
                &state,
                &uri,
                &json!({ "disposition": disposition, "submission": key, "generation": generation }),
            )
            .await
        }
    };
    let (status, body) = decide(K1, "accepted", 2).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["receipt"]["state"], "changed");
    assert_eq!(body["receipt"]["generation"], 1);
    assert!(f
        .state
        .reviews
        .get(f.review.clone())
        .await
        .unwrap()
        .is_open());

    let (status, body) = decide(K2, "accepted", 1).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["receipt"]["state"], "recorded");
    let (status, again) = decide(K2, "accepted", 1).await;
    assert_eq!(status, StatusCode::OK, "a replay: {again}");

    // The same disposition under another sender's key is not theirs.
    let theirs = f
        .state
        .reviews
        .dispose_submitted(
            f.review.clone(),
            crate::review::DispositionKind::Accepted,
            ReviewActor {
                kind: ActorKind::User,
                label: Some("app:phone".into()),
            },
            None,
            Some(1),
            phone(K3),
            true,
        )
        .await;
    assert!(matches!(
        theirs,
        Err(crate::review::ReviewError::Conflict(_))
    ));
    // This sender, another key: its own earlier decision.
    let (status, body) = decide(K3, "returned", 1).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["receipt"]["state"], "recorded_earlier");
    assert_eq!(body["receipt"]["outcome"], "accepted");
}

fn fleet_host(alias: &str) -> crate::fleet::FleetHostSnapshot {
    serde_json::from_value(json!({
        "alias": alias, "local": false, "ssh_target": alias, "labels": {}, "annotations": {},
        "mode": "observe", "state": "online", "capabilities": [],
    }))
    .unwrap()
}

type Sent = Arc<Mutex<Vec<&'static str>>>;

/// A Fleet host whose relay is stood in for by its own store: answers go
/// through the host's `reply_as_operator` exactly as the relay sends them.
async fn fleet_fixture(checks: bool) -> (AppState, Arc<CollaborationStore>, String, Sent) {
    let remote = CollaborationStore::in_memory(CollaborationOptions::default());
    let question = ask(&remote).await;
    let store = Arc::new(crate::fleet::FleetStore::new());
    let mut here = fleet_host("here");
    here.local = true;
    let mut mini = fleet_host("mini");
    mini.mode = HostAccessMode::Control;
    if checks {
        mini.capabilities = vec![crate::fleet::FLEET_DECISION_SUBMISSION_CAPABILITY.into()];
    }
    store.upsert_host(here).await;
    store.upsert_host(mini).await;
    let (runtime, mut commands) = FleetRuntime::new(store);
    let sent: Sent = Arc::default();
    let (seen, host_store) = (Arc::clone(&sent), Arc::clone(&remote));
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
                } => {
                    seen.lock().unwrap().push("decision_answer");
                    host_store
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
                        .map_err(|e| e.to_string())
                }
                FleetOperation::CollaborationReply {
                    request_id,
                    status,
                    body,
                    ..
                } => {
                    seen.lock().unwrap().push("collaboration_reply");
                    host_store
                        .reply(&console, &request_id, status, body, Vec::new())
                        .await
                        .map(FleetCommandResult::collaboration_request)
                        .map_err(|e| e.to_string())
                }
                other => Err(format!("unexpected {other:?}")),
            };
            let _ = command.reply.send(result);
        }
    });
    (
        dashboard().with_fleet(Some(runtime)),
        remote,
        question,
        sent,
    )
}

#[tokio::test]
async fn over_fleet_a_checking_host_records_the_key_and_refuses_a_stale_answer() {
    let (dashboard, remote, question, sent) = fleet_fixture(true).await;
    let uri = format!("/api/decisions/requests/{question}");
    remote
        .update_request(&agent(), &question, "Also: EU only.".into())
        .await
        .unwrap();
    let stale = json!({ "answer": "us-east", "host": "mini", "submission": K1, "generation": 0 });
    let (status, body) = post(&dashboard, &uri, &stale).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["receipt"]["state"], "changed");
    assert_eq!(body["receipt"]["generation"], 1);
    assert_eq!(replies(&remote, &question).await, 0);
    let fresh = json!({ "answer": "eu-west", "host": "mini", "submission": K2, "generation": 1 });
    for _ in 0..2 {
        let (status, body) = post(&dashboard, &uri, &fresh).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["receipt"]["state"], "recorded");
    }
    assert_eq!(replies(&remote, &question).await, 1);
    // Identical words under another key are this sender's earlier decision.
    let other = json!({ "answer": "eu-west", "host": "mini", "submission": K3, "generation": 1 });
    let (status, body) = post(&dashboard, &uri, &other).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["receipt"]["state"], "recorded_earlier");
    assert!(sent
        .lock()
        .unwrap()
        .iter()
        .all(|op| *op == "decision_answer"));
}

#[tokio::test]
async fn over_fleet_an_older_host_refuses_a_keyed_answer_and_takes_an_unkeyed_one() {
    let (state, remote, question, sent) = fleet_fixture(false).await;
    let uri = format!("/api/decisions/requests/{question}");
    let keyed = json!({ "answer": "eu-west", "host": "mini", "submission": K1, "generation": 0 });
    let (status, refused) = post(&state, &uri, &keyed).await;
    assert_eq!(status, StatusCode::CONFLICT, "{refused}");
    assert!(refused["error"]
        .as_str()
        .unwrap()
        .contains("upgrade tend on mini"));
    assert!(
        refused.get("receipt").is_none(),
        "not a receipt: nothing was decided"
    );
    assert_eq!(replies(&remote, &question).await, 0);
    assert!(sent.lock().unwrap().is_empty(), "nothing was sent");
    let plain = json!({ "answer": "eu-west", "host": "mini" });
    let (status, answer) = post(&state, &uri, &plain).await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    assert_eq!(replies(&remote, &question).await, 1);
    assert_eq!(*sent.lock().unwrap(), vec!["collaboration_reply"]);
}
