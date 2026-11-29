//! Fault injection for `decision_submission_v1`: a response lost after
//! the decision was applied, a request cut off before (or during) it, a
//! competing answer, and a stale generation. The asker never gets a second
//! reply, and every refusal leaves the item as it was.
use crate::collaboration::{
    CollaborationOptions, CollaborationStore, HumanAction, NewRequest, Participant, RequestStatus,
};
use crate::dashboard::{
    devices::Devices,
    server::{router, AppState},
    DashboardConfig,
};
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

fn agent() -> Participant {
    serde_json::from_value(json!({
        "agent_kind": "codex", "agent_session_id": "agent", "pane": "%1",
        "room": {"host": "tmux", "socket": "default", "window_id": "@1"},
        "state": "idle", "launch_purpose": "worker"
    }))
    .unwrap()
}

struct Fixture {
    state: AppState,
    mailbox: Arc<CollaborationStore>,
    question: String,
    review: String,
}

async fn fixture(devices: Arc<Devices>) -> Fixture {
    let mailbox = CollaborationStore::in_memory(CollaborationOptions::default());
    let asker = agent();
    let question = mailbox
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
        .id;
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
    let mut config = DashboardConfig::loopback_default();
    config.token = Some(TOKEN.into());
    let state = AppState::new(
        crate::Store::shared(),
        Arc::new(config),
        Arc::new(crate::tmux::scanner::PaneCache::new(Duration::from_secs(1))),
        crate::session::PtySessionBackend::shared(),
    )
    .with_reviews(reviews)
    .with_collaboration(Arc::clone(&mailbox))
    .with_devices(devices);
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

const K1: &str = "6f1c2b3a-0000-4000-8000-000000000001";
const K2: &str = "6f1c2b3a-0000-4000-8000-000000000002";
const K3: &str = "6f1c2b3a-0000-4000-8000-000000000003";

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

    /// The replies the asker got: the one terminal reply, plus any late one.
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
async fn a_response_lost_after_apply_is_read_back_as_recorded_once() {
    let f = fixture(Devices::memory()).await;
    let (status, body) = f.answer(K1, "eu-west", 0).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["receipt"]["state"], "recorded");
    assert_eq!(body["receipt"]["submission"], K1);
    // The client never saw that: it sends the same submission again.
    for _ in 0..2 {
        let (status, again) = f.answer(K1, "eu-west", 0).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(again, body, "the settled receipt, unchanged");
    }
    assert_eq!(f.replies().await, 1, "the asker got one reply");
}

#[tokio::test]
async fn a_request_cut_off_mid_apply_is_applied_again_without_a_second_reply() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("devices.sqlite3");
    let devices = Devices::open(Some(path.clone())).await.unwrap();
    let f = fixture(Arc::clone(&devices)).await;
    // The reservation was written and the answer reached the store; then
    // tendd went away before settling it.
    let payload = json!({
        "answer": "eu-west", "declined": false, "approval": null, "generation": 0,
    });
    let item = super::item(None, "question", &f.question);
    let print = super::fingerprint(&item, &payload);
    assert!(matches!(
        devices
            .begin_submission("web:token", K1, &print, &item)
            .unwrap(),
        crate::dashboard::devices::Begin::Apply
    ));
    f.mailbox
        .reply(
            &crate::collaboration::Participant::console(agent().room),
            &f.question,
            RequestStatus::Completed,
            "eu-west".into(),
            Vec::new(),
        )
        .await
        .unwrap();
    // tendd restarts: every handle on the store goes, then it is opened.
    let state = f.state.with_devices(Devices::memory());
    drop(devices);
    let reopened = Devices::open(Some(path)).await.unwrap();
    let f = Fixture {
        state: state.with_devices(reopened),
        ..f
    };
    let (status, body) = f.answer(K1, "eu-west", 0).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["receipt"]["state"], "recorded");
    assert_eq!(f.replies().await, 1, "the store took it as a replay");
}

#[tokio::test]
async fn a_request_lost_before_apply_records_on_its_retry() {
    let f = fixture(Devices::memory()).await;
    // Nothing reached tendd the first time; the retry is the first it sees.
    let (status, body) = f.answer(K1, "us-east", 0).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(f.replies().await, 1);
}

#[tokio::test]
async fn a_competing_answer_gets_an_accurate_receipt_and_changes_nothing() {
    let f = fixture(Devices::memory()).await;
    // Someone else (a paired phone, here another key and actor) first.
    f.mailbox
        .reply(
            &crate::collaboration::Participant::console(agent().room),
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
    // Settled: the same submission again is the same receipt.
    let (again_status, again) = f.answer(K1, "eu-west", 0).await;
    assert_eq!((again_status, again), (status, body));
}

#[tokio::test]
async fn an_edited_retry_after_a_lost_answer_says_the_earlier_one_was_recorded() {
    let f = fixture(Devices::memory()).await;
    assert_eq!(f.answer(K1, "eu-west", 0).await.0, StatusCode::OK);
    // The person edited the draft and sent it: a new key.
    let (status, body) = f.answer(K2, "eu-west, final", 0).await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(body["receipt"]["state"], "recorded_earlier");
    assert_eq!(body["receipt"]["answer"], "eu-west");
    assert_eq!(f.replies().await, 1);
}

#[tokio::test]
async fn a_stale_generation_is_refused_without_side_effects() {
    let f = fixture(Devices::memory()).await;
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
    // Read again, answered at the current generation.
    let (status, body) = f.answer(K2, "us-east", 1).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(f.replies().await, 1);
}

#[tokio::test]
async fn a_key_reused_for_another_decision_is_refused() {
    let f = fixture(Devices::memory()).await;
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
}

#[tokio::test]
async fn an_answer_without_the_new_fields_works_as_before() {
    let f = fixture(Devices::memory()).await;
    let (status, body) = post(&f.state, &f.answer_uri(), &json!({ "answer": "eu-west" })).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["receipt"]["state"], "recorded");
    let (status, _) = post(&f.state, &f.answer_uri(), &json!({ "answer": "eu-west" })).await;
    assert_eq!(
        status,
        StatusCode::OK,
        "an identical retry is still a replay"
    );
    assert_eq!(f.replies().await, 1);
}

#[tokio::test]
async fn review_decisions_replay_conflict_and_check_the_generation() {
    let f = fixture(Devices::memory()).await;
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
    assert_eq!(decide(K2, "accepted", 1).await, (status, body), "a replay");

    let other = Devices::memory();
    let elsewhere = Fixture {
        state: f.state.clone().with_devices(other),
        mailbox: Arc::clone(&f.mailbox),
        question: f.question.clone(),
        review: f.review.clone(),
    };
    let (status, body) = post(
        &elsewhere.state,
        &elsewhere.review_uri(),
        &json!({ "disposition": "returned", "submission": K3, "generation": 1 }),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["receipt"]["state"], "answered_elsewhere");
    assert_eq!(body["receipt"]["outcome"], "accepted");
    assert_eq!(body["receipt"]["by"], "web:token");
}
