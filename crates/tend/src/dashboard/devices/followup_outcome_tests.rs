//! Follow-up outcomes: delivery and the linked reply apart, missing evidence
//! labelled, repeats told from new work, and one alert that survives a
//! restart and never resends.
use super::followup_tests::{agent, app_state, config, fleet, set_host, Host};
use super::tests::{call, pair_with};
use super::Devices;
use crate::collaboration::{
    CollaborationOptions, CollaborationReply, CollaborationStore, RequestStatus,
};
use crate::dashboard::server::{router, AppState};
use axum::http::StatusCode;
use serde_json::{json, Value};
use std::sync::Arc;

struct Hub {
    devices_path: std::path::PathBuf,
    mailbox: CollaborationOptions,
    runtime: crate::fleet::FleetRuntime,
    store: Arc<crate::fleet::FleetStore>,
    host: Host,
    _dir: tempfile::TempDir,
}

impl Hub {
    async fn new(agents: Value) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let (runtime, store, host) = fleet(agents).await;
        Self {
            devices_path: dir.path().join("devices.sqlite3"),
            mailbox: CollaborationOptions {
                path: Some(dir.path().join("mailbox.sqlite3")),
                ..CollaborationOptions::default()
            },
            runtime,
            store,
            host,
            _dir: dir,
        }
    }

    /// The dashboard as it opens at a (re)start: devices and its own
    /// mailbox read back from disk.
    async fn start(&self) -> AppState {
        let devices = Devices::open(Some(self.devices_path.clone()))
            .await
            .unwrap();
        let mailbox = CollaborationStore::load(self.mailbox.clone())
            .await
            .unwrap();
        app_state(config(true), self.runtime.clone(), None, Some(devices))
            .with_collaboration(mailbox)
    }
}

async fn send(app: &axum::Router, token: &str, key: &str, text: &str) -> (StatusCode, Value) {
    call(
        app,
        "POST",
        "/api/device/followup",
        Some(token),
        Some(json!({"host": "mini", "session_id": "s1", "text": text, "idempotency_key": key})),
    )
    .await
}

fn view(state: &AppState, id: &Value) -> Value {
    super::followup::view(&state.devices.followup(id.as_str().unwrap()).unwrap())
}

/// The host's copy of a follow-up, as the session answered it.
fn reply(host: &Host, id: &Value, status: RequestStatus, body: &str, artifacts: &[&str]) {
    let request_id = format!("dispatch-{}", id.as_str().unwrap());
    let mut host = host.lock().unwrap();
    let row = host.requests.get_mut(&request_id).unwrap();
    row.status = status;
    row.claimed_at = Some(time::OffsetDateTime::now_utc());
    row.reply = Some(CollaborationReply {
        status,
        body: body.into(),
        report: None,
        operator_approval: None,
        artifacts: artifacts.iter().map(|a| (*a).to_owned()).collect(),
        at: time::OffsetDateTime::now_utc(),
        submission: None,
    });
}

/// The alerts in this dashboard's own Your turn.
async fn alerts(state: &AppState, id: &Value) -> Vec<Value> {
    let board = crate::dashboard::home::scoped_board(state, 500, "owner", false, None).await;
    crate::home_board::cards(&board, "needs_you")
        .filter(|card| card.to_string().contains(id.as_str().unwrap()))
        .cloned()
        .collect()
}

async fn pair(state: &AppState) -> (axum::Router, String) {
    let app = router(state.clone());
    let (token, _) = pair_with(&app, "phone", Some("operate"), Some("operate")).await;
    (app, token)
}

#[tokio::test]
async fn after_a_restart_delivery_and_the_reply_read_apart_and_missing_evidence_is_labelled() {
    let hub = Hub::new(json!([agent("s1", "%3", "idle")])).await;
    let state = hub.start().await;
    let (app, token) = pair(&state).await;
    let (status, out) = send(&app, &token, &uuid::Uuid::new_v4().to_string(), "ship it").await;
    assert_eq!(status, StatusCode::OK, "{out}");
    assert_eq!(out["delivery"]["state"], "delivered");
    assert_eq!(out["reply"]["state"], "awaiting", "{out}");
    assert_eq!(out["reply"]["evidence"]["missing"], true);
    assert_eq!(out["next"]["actor"], "agent");
    assert!(out["next"]["check_at"].is_string());
    drop((app, state));

    // The hub restarts; the session replies meanwhile, naming nothing.
    reply(
        &hub.host,
        &out["id"],
        RequestStatus::Completed,
        "Done.",
        &[],
    );
    let state = hub.start().await;
    state.devices.followups_due();
    super::followup::reconcile(&state).await;
    let now = view(&state, &out["id"]);
    assert_eq!(now["state"], "delivered", "delivery is unchanged: {now}");
    assert_eq!(now["delivery"]["state"], "delivered");
    assert_eq!(now["reply"]["state"], "replied");
    assert_eq!(now["reply"]["reported_status"], "completed");
    assert_eq!(now["reply"]["evidence"]["count"], 0);
    assert_eq!(now["reply"]["evidence"]["missing"], true);
    assert!(now["reply"]["evidence"]["label"]
        .as_str()
        .unwrap()
        .starts_with("missing"));
    assert_eq!(now["next"]["actor"], "person");
    assert!(
        now.get("alert").is_none(),
        "a completed reply alerts nobody"
    );
    assert!(alerts(&state, &out["id"]).await.is_empty());
    assert_eq!(hub.host.lock().unwrap().attempts, 1, "never sent again");
}

#[tokio::test]
async fn a_reply_shows_links_and_evidence_but_never_paths_or_hidden_ids() {
    let hub = Hub::new(json!([agent("s1", "%3", "idle")])).await;
    let state = hub.start().await;
    let (app, token) = pair(&state).await;
    let (_, out) = send(&app, &token, &uuid::Uuid::new_v4().to_string(), "open a PR").await;
    reply(
        &hub.host,
        &out["id"],
        RequestStatus::Blocked,
        "Blocked on /Users/june/secret/repo by req_hidden_7 log=/Users/june/b.log (see [x](file:///Users/june/y)) parent=req_1_2 C:\\Users\\j\nsecond line",
        &[
            "https://github.com/o/r/pull/9?from=/Users/june#frag",
            "/Users/june/out.log",
            "file:///Users/june/out.log",
            "https://example.org/log/req_123_4",
        ],
    );
    state.devices.followups_due();
    super::followup::reconcile(&state).await;
    let now = view(&state, &out["id"]);
    let reply = &now["reply"];
    assert_eq!(reply["reported_status"], "blocked");
    assert_eq!(reply["links"], json!(["https://github.com/o/r/pull/9"]));
    assert_eq!(reply["withheld_artifacts"], 3);
    assert_eq!(reply["evidence"]["artifacts"], 4);
    assert_eq!(reply["evidence"]["missing"], false);
    assert!(reply.get("excerpt").is_none(), "never the reply's text");
    let all = now.to_string();
    assert!(
        !all.contains("/Users/june") && !all.contains("req_hidden_7"),
        "{all}"
    );
    // Not completed: one alert.
    assert_eq!(now["alert"]["cause"], "not_completed");
    assert_eq!(alerts(&state, &out["id"]).await.len(), 1);
}

#[tokio::test]
async fn a_retry_with_the_same_key_is_not_new_work_and_the_same_text_under_a_new_key_names_the_first(
) {
    let hub = Hub::new(json!([agent("s1", "%3", "working")])).await;
    let state = hub.start().await;
    let (app, token) = pair(&state).await;
    let first_key = uuid::Uuid::new_v4().to_string();
    let (_, first) = send(&app, &token, &first_key, "run the tests").await;
    let (_, again) = send(&app, &token, &first_key, "run the tests").await;
    assert_eq!(again["id"], first["id"]);
    assert_eq!(again["repeats"]["same_key_resends"], 1, "{again}");
    assert_eq!(again["repeats"]["earlier_same_text"], 0);

    let (_, other) = send(
        &app,
        &token,
        &uuid::Uuid::new_v4().to_string(),
        "run the tests",
    )
    .await;
    assert_ne!(other["id"], first["id"], "a new key is a new follow-up");
    assert_eq!(other["repeats"]["earlier_same_text"], 1, "{other}");
    assert_eq!(other["repeats"]["same_text_as"], first["id"]);
    assert_eq!(other["repeats"]["same_key_resends"], 0);
    let (_, different) = send(&app, &token, &uuid::Uuid::new_v4().to_string(), "then lint").await;
    assert_eq!(different["repeats"]["earlier_same_text"], 0);

    // Counted durably.
    drop((app, state));
    let state = hub.start().await;
    assert_eq!(view(&state, &first["id"])["repeats"]["same_key_resends"], 1);
    assert_eq!(
        view(&state, &other["id"])["repeats"]["same_text_as"],
        first["id"]
    );
}

#[tokio::test]
async fn an_expired_follow_up_raises_one_alert_across_restarts_and_is_never_resent() {
    let hub = Hub::new(json!([agent("s1", "%3", "working")])).await;
    let state = hub.start().await;
    let (app, token) = pair(&state).await;
    let (_, out) = send(&app, &token, &uuid::Uuid::new_v4().to_string(), "deploy").await;
    assert_eq!(out["state"], "accepted");
    let id = out["id"].as_str().unwrap();
    state.devices.age_followup(id, super::followup::TTL + 1);
    super::followup::reconcile(&state).await;
    let now = view(&state, &out["id"]);
    assert_eq!(now["reason"], "expired", "{now}");
    assert_eq!(now["alert"]["cause"], "expired");
    assert_eq!(now["alert"]["raised"], true);
    let first = alerts(&state, &out["id"]).await;
    assert_eq!(first.len(), 1, "one alert");
    let body = first[0].to_string();
    assert!(body.contains("not resent"), "{body}");
    assert!(body.contains("get_followup"), "actionable: {body}");

    // Restarts and more passes raise nothing more, and nothing is sent.
    for _ in 0..2 {
        super::followup::reconcile(&state).await;
    }
    drop((app, state));
    set_host(&hub.store, "online", json!([agent("s1", "%3", "idle")])).await;
    let state = hub.start().await;
    super::followup::reconcile(&state).await;
    assert_eq!(alerts(&state, &out["id"]).await.len(), 1);
    assert_eq!(hub.host.lock().unwrap().attempts, 0, "never sent");
}

/// A follow-up that expired while other work held its files says so. Its
/// alert raised in the earlier words before a stop is found, not raised
/// again; another request under its dispatch id is not taken for it.
#[tokio::test]
async fn an_alert_for_held_files_names_them_and_finds_one_raised_in_earlier_words() {
    use crate::collaboration::{
        HumanAction, NewRequest, Participant, RoomId, WorkMode, CONSOLE_PANE,
    };
    let console = Participant::console(RoomId {
        host: CONSOLE_PANE.into(),
        socket: None,
        window_id: CONSOLE_PANE.into(),
    });
    for case in ["new", "earlier words", "another request"] {
        let hub = Hub::new(json!([agent("s1", "%3", "idle")])).await;
        let state = hub.start().await;
        let (app, token) = pair(&state).await;
        hub.host.lock().unwrap().refuse = Some(super::followup_tests::overlap_refusal());
        let key = uuid::Uuid::new_v4().to_string();
        let (_, out) = send(&app, &token, &key, "deploy").await;
        assert_eq!(out["phase"], "waiting_on_conflict", "{out}");
        let id = out["id"].as_str().unwrap();
        state.devices.age_followup(id, super::followup::TTL + 1);

        let mut before = state.devices.followup(id).unwrap();
        before.conflict = None;
        let expired: super::followup_outcome::OwnerAlert =
            serde_json::from_value(json!({"cause": "expired", "at": 0})).unwrap();
        let earlier = super::followup_outcome::alert_body(&before, &expired);
        assert!(earlier.contains("expired unsent; not resent"), "{earlier}");
        let body = match case {
            "earlier words" => Some(earlier),
            "another request" => Some("something else".to_owned()),
            _ => None,
        };
        let mut there = None;
        if let Some(body) = body {
            let request = NewRequest {
                dispatch_id: Some(super::followup_outcome::alert_dispatch_id(id)),
                human_action: Some(HumanAction::Information),
                body,
                expects_reply: true,
                work_mode: WorkMode::ReadOnly,
                ..NewRequest::default()
            };
            let row = state
                .collaboration
                .create(console.clone(), console.clone(), request)
                .await
                .unwrap();
            there = Some(row.id);
        }

        super::followup::reconcile(&state).await;
        let now = view(&state, &out["id"]);
        assert_eq!(now["reason"], "expired", "{case}: {now}");
        let shown = alerts(&state, &out["id"]).await;
        match case {
            "new" => {
                assert_eq!(shown.len(), 1);
                let body = shown[0].to_string();
                assert!(body.contains("files held"), "{body}");
                assert!(body.contains("tend msg hold there"), "{body}");
                assert!(!body.contains("/w/api"), "no paths: {body}");
            }
            "earlier words" => {
                assert_eq!(shown.len(), 1);
                assert_eq!(now["alert"]["item_id"], json!(there), "{now}");
            }
            _ => {
                assert_eq!(now["alert"]["raised"], false, "{now}");
                assert!(now["alert"]["item_id"].is_null(), "{now}");
            }
        }
    }
}

#[tokio::test]
async fn no_reply_in_a_day_raises_one_alert_and_a_raise_cut_off_finds_the_same_item() {
    let hub = Hub::new(json!([agent("s1", "%3", "idle")])).await;
    let state = hub.start().await;
    let (app, token) = pair(&state).await;
    let (_, out) = send(&app, &token, &uuid::Uuid::new_v4().to_string(), "merge it").await;
    assert_eq!(out["state"], "delivered");
    let id = out["id"].as_str().unwrap();
    state
        .devices
        .age_followup(id, super::followup_outcome::REPLY_WAIT + 1);
    state.devices.followups_due();
    super::followup::reconcile(&state).await;
    let now = view(&state, &out["id"]);
    assert_eq!(now["reply"]["state"], "overdue", "{now}");
    assert_eq!(now["alert"]["cause"], "no_reply");
    assert_eq!(now["next"]["actor"], "person");
    let item = now["alert"]["item_id"].clone();
    assert!(item.is_string());

    // A tendd that stopped after raising and before recording it raises
    // again at its next start: the same item, not a second one.
    // The person answered the item meanwhile.
    state.devices.forget_alert_item(id);
    let console = crate::collaboration::Participant::console(crate::collaboration::RoomId {
        host: crate::collaboration::CONSOLE_PANE.into(),
        socket: None,
        window_id: crate::collaboration::CONSOLE_PANE.into(),
    });
    state
        .collaboration
        .reply(
            &console,
            item.as_str().unwrap(),
            RequestStatus::Completed,
            "looked at it".into(),
            Vec::new(),
        )
        .await
        .unwrap();
    drop((app, state));
    let state = hub.start().await;
    assert_eq!(
        view(&state, &out["id"])["alert"]["raised"],
        false,
        "cut off"
    );
    super::followup::reconcile(&state).await;
    assert_eq!(view(&state, &out["id"])["alert"]["item_id"], item);
    assert!(
        alerts(&state, &out["id"]).await.is_empty(),
        "answered, not raised again"
    );

    // A late reply still shows; no second alert.
    reply(
        &hub.host,
        &out["id"],
        RequestStatus::Blocked,
        "could not",
        &[],
    );
    state.devices.followups_due();
    super::followup::reconcile(&state).await;
    let late = view(&state, &out["id"]);
    assert_eq!(late["reply"]["reported_status"], "blocked", "{late}");
    assert_eq!(late["alert"]["cause"], "no_reply", "the one alert stands");
    assert!(alerts(&state, &out["id"]).await.is_empty());
    assert_eq!(hub.host.lock().unwrap().attempts, 1, "never sent again");
}

#[tokio::test]
async fn a_row_stored_before_outcomes_is_never_tracked_or_alerted() {
    let hub = Hub::new(json!([agent("s1", "%3", "idle")])).await;
    let state = hub.start().await;
    let (app, token) = pair(&state).await;
    let (_, out) = send(&app, &token, &uuid::Uuid::new_v4().to_string(), "old").await;
    let id = out["id"].as_str().unwrap();
    state.devices.untrack_followup(id);
    state
        .devices
        .age_followup(id, super::followup_outcome::REPLY_WAIT + 1);
    state.devices.followups_due();
    super::followup::reconcile(&state).await;
    let now = view(&state, &out["id"]);
    assert_eq!(now["reply"]["state"], "not_tracked");
    assert!(now.get("alert").is_none());
    assert!(alerts(&state, &out["id"]).await.is_empty());
}

#[tokio::test]
async fn an_alert_the_mailbox_refuses_waits_and_is_raised_once_it_takes_it() {
    let hub = Hub::new(json!([agent("s1", "%3", "working")])).await;
    let state = hub.start().await;
    let (app, token) = pair(&state).await;
    let (_, out) = send(&app, &token, &uuid::Uuid::new_v4().to_string(), "deploy").await;
    let id = out["id"].as_str().unwrap();
    state.devices.age_followup(id, super::followup::TTL + 1);
    drop((app, state));

    // This dashboard's mailbox is off: the alert stays recorded, waits.
    let devices = Devices::open(Some(hub.devices_path.clone())).await.unwrap();
    let off = CollaborationStore::load(CollaborationOptions {
        enabled: false,
        ..hub.mailbox.clone()
    })
    .await
    .unwrap();
    let down =
        app_state(config(true), hub.runtime.clone(), None, Some(devices)).with_collaboration(off);
    super::followup::reconcile(&down).await;
    let waiting = view(&down, &out["id"]);
    assert_eq!(waiting["alert"]["cause"], "expired", "{waiting}");
    assert_eq!(waiting["alert"]["raised"], false);
    let stored = down.devices.followup(id).unwrap();
    // The device is told where its alert stands.
    assert_eq!(
        super::followup::shown(&down, &stored)["owner_alerts"],
        "off"
    );
    assert_eq!(
        stored.outcome.alert.unwrap().tries,
        0,
        "not tried while off"
    );
    drop(down);

    // Back: raised once.
    let state = hub.start().await;
    state.devices.followups_due();
    super::followup::reconcile(&state).await;
    super::followup::reconcile(&state).await;
    assert_eq!(view(&state, &out["id"])["alert"]["raised"], true);
    assert_eq!(alerts(&state, &out["id"]).await.len(), 1);
    let back = state.devices.followup(id).unwrap();
    assert_eq!(
        super::followup::shown(&state, &back)["owner_alerts"],
        "your_turn"
    );
}

#[tokio::test]
async fn a_failure_stored_before_its_alert_still_gets_one_after_a_restart() {
    let hub = Hub::new(json!([agent("s1", "%3", "working")])).await;
    let state = hub.start().await;
    let (app, token) = pair(&state).await;
    let (_, out) = send(&app, &token, &uuid::Uuid::new_v4().to_string(), "deploy").await;
    state
        .devices
        .expire_without_alert(out["id"].as_str().unwrap());
    drop((app, state));
    let state = hub.start().await;
    assert!(super::followup::spawn(state.clone()).is_some());
    super::followup::reconcile(&state).await;
    assert_eq!(view(&state, &out["id"])["alert"]["cause"], "expired");
    assert_eq!(alerts(&state, &out["id"]).await.len(), 1);
}

#[tokio::test]
async fn after_a_week_stopped_the_reply_is_read_once_and_the_overdue_alert_raised() {
    let hub = Hub::new(json!([agent("s1", "%3", "idle")])).await;
    let state = hub.start().await;
    let (app, token) = pair(&state).await;
    let (_, unanswered) = send(&app, &token, &uuid::Uuid::new_v4().to_string(), "a").await;
    let (_, answered) = send(&app, &token, &uuid::Uuid::new_v4().to_string(), "b").await;
    for out in [&unanswered, &answered] {
        state
            .devices
            .age_followup(out["id"].as_str().unwrap(), 7 * 24 * 3600);
    }
    drop((app, state));
    // Answered while the hub was down.
    reply(
        &hub.host,
        &answered["id"],
        RequestStatus::Completed,
        "Merged.",
        &[],
    );
    let state = hub.start().await;
    super::followup::reconcile(&state).await;
    let late = view(&state, &unanswered["id"]);
    assert_eq!(late["alert"]["cause"], "no_reply", "{late}");
    assert_eq!(late["alert"]["raised"], true);
    let done = view(&state, &answered["id"]);
    assert_eq!(done["reply"]["reported_status"], "completed", "{done}");
    assert!(done.get("alert").is_none());
    super::followup::reconcile(&state).await;
    assert_eq!(alerts(&state, &unanswered["id"]).await.len(), 1);
    // Past the read-back window with its alert raised: no more checks.
    let ended = view(&state, &unanswered["id"]);
    assert_eq!(ended["reply"]["state"], "no_reply", "{ended}");
    assert!(ended["next"]["check_at"].is_null());

    // A new follow-up's reservation prunes week-old settled rows, never one
    // still owed a read-back or an alert.
    let (app, token) = pair(&state).await;
    let (_, waiting) = send(&app, &token, &uuid::Uuid::new_v4().to_string(), "c").await;
    state
        .devices
        .age_followup(waiting["id"].as_str().unwrap(), 8 * 24 * 3600);
    send(&app, &token, &uuid::Uuid::new_v4().to_string(), "d").await;
    assert!(state
        .devices
        .followup(waiting["id"].as_str().unwrap())
        .is_some());
}

#[tokio::test]
async fn a_reply_without_a_claim_or_a_wake_still_counts_as_delivered_and_answered() {
    let hub = Hub::new(json!([agent("s1", "%3", "idle")])).await;
    hub.host.lock().unwrap().deliver = false;
    let state = hub.start().await;
    let (app, token) = pair(&state).await;
    let (_, out) = send(&app, &token, &uuid::Uuid::new_v4().to_string(), "x").await;
    assert_eq!(out["phase"], "handed_off", "{out}");
    reply(
        &hub.host,
        &out["id"],
        RequestStatus::Blocked,
        "need a key",
        &[],
    );
    {
        let request_id = format!("dispatch-{}", out["id"].as_str().unwrap());
        let mut host = hub.host.lock().unwrap();
        host.requests.get_mut(&request_id).unwrap().claimed_at = None;
    }
    state.devices.followups_due();
    super::followup::reconcile(&state).await;
    let now = view(&state, &out["id"]);
    assert_eq!(now["state"], "delivered", "{now}");
    assert_eq!(now["reply"]["reported_status"], "blocked");
    assert_eq!(now["alert"]["cause"], "not_completed");
}

#[tokio::test]
async fn a_request_closed_without_a_reply_is_never_shown_as_the_agents_reply() {
    let hub = Hub::new(json!([agent("s1", "%3", "idle")])).await;
    let state = hub.start().await;
    let (app, token) = pair(&state).await;
    let (_, out) = send(&app, &token, &uuid::Uuid::new_v4().to_string(), "x").await;
    {
        let request_id = format!("dispatch-{}", out["id"].as_str().unwrap());
        let mut host = hub.host.lock().unwrap();
        host.requests.get_mut(&request_id).unwrap().status = RequestStatus::Cancelled;
    }
    state.devices.followups_due();
    super::followup::reconcile(&state).await;
    let now = view(&state, &out["id"]);
    assert_eq!(now["reply"]["state"], "closed_without_reply", "{now}");
    assert!(now["reply"].get("reported_status").is_none());
    assert_eq!(now["reply"]["evidence"]["missing"], true);
    assert_eq!(now["alert"]["cause"], "closed");
    assert_eq!(alerts(&state, &out["id"]).await.len(), 1);
}

#[tokio::test]
async fn an_owed_alert_keeps_its_worker_with_follow_ups_off() {
    let hub = Hub::new(json!([agent("s1", "%3", "working")])).await;
    let state = hub.start().await;
    let (app, token) = pair(&state).await;
    let (_, out) = send(&app, &token, &uuid::Uuid::new_v4().to_string(), "deploy").await;
    let id = out["id"].as_str().unwrap();
    state.devices.expire_without_alert(id);
    drop((app, state));
    let devices = Devices::open(Some(hub.devices_path.clone())).await.unwrap();
    let mailbox = CollaborationStore::load(hub.mailbox.clone()).await.unwrap();
    let off = app_state(config(false), hub.runtime.clone(), None, Some(devices))
        .with_collaboration(mailbox);
    assert!(super::followup::spawn(off.clone()).is_some());
    super::followup::reconcile(&off).await;
    assert_eq!(alerts(&off, &out["id"]).await.len(), 1);
}

#[tokio::test]
async fn a_failed_reply_without_a_report_is_the_agents_reply_claimed_or_not() {
    for claimed in [true, false] {
        let hub = Hub::new(json!([agent("s1", "%3", "idle")])).await;
        hub.host.lock().unwrap().deliver = claimed;
        let state = hub.start().await;
        let (app, token) = pair(&state).await;
        let (_, out) = send(&app, &token, &uuid::Uuid::new_v4().to_string(), "build").await;
        reply(
            &hub.host,
            &out["id"],
            RequestStatus::Failed,
            "build broke",
            &[],
        );
        if !claimed {
            let request_id = format!("dispatch-{}", out["id"].as_str().unwrap());
            hub.host
                .lock()
                .unwrap()
                .requests
                .get_mut(&request_id)
                .unwrap()
                .claimed_at = None;
        }
        state.devices.followups_due();
        super::followup::reconcile(&state).await;
        let now = view(&state, &out["id"]);
        assert_eq!(now["state"], "delivered", "{claimed}: {now}");
        assert_eq!(now["reply"]["reported_status"], "failed", "{now}");
        assert_eq!(now["alert"]["cause"], "not_completed");
    }
}

#[tokio::test]
async fn an_unreachable_host_after_a_long_stop_raises_no_false_no_reply() {
    let hub = Hub::new(json!([agent("s1", "%3", "idle")])).await;
    let state = hub.start().await;
    let (app, token) = pair(&state).await;
    let (_, out) = send(&app, &token, &uuid::Uuid::new_v4().to_string(), "x").await;
    state
        .devices
        .age_followup(out["id"].as_str().unwrap(), 7 * 24 * 3600);
    drop((app, state));
    reply(
        &hub.host,
        &out["id"],
        RequestStatus::Completed,
        "Done.",
        &[" ", ""],
    );
    hub.host.lock().unwrap().get_fails = true;
    let state = hub.start().await;
    super::followup::reconcile(&state).await;
    assert!(
        view(&state, &out["id"]).get("alert").is_none(),
        "not read yet"
    );
    hub.host.lock().unwrap().get_fails = false;
    state.devices.followups_due();
    super::followup::reconcile(&state).await;
    let now = view(&state, &out["id"]);
    assert_eq!(now["reply"]["reported_status"], "completed", "{now}");
    assert_eq!(
        now["reply"]["evidence"]["missing"], true,
        "blank artifacts are none"
    );
    assert!(now.get("alert").is_none());
    assert_eq!(
        hub.host.lock().unwrap().acking_gets,
        0,
        "no read marks the reply read"
    );
}

#[tokio::test]
async fn a_relay_without_non_acknowledging_reads_is_still_read_back() {
    let hub = Hub::new(json!([agent("s1", "%3", "idle")])).await;
    let state = hub.start().await;
    let (app, token) = pair(&state).await;
    let (_, out) = send(&app, &token, &uuid::Uuid::new_v4().to_string(), "x").await;
    hub.host.lock().unwrap().refuse_peek = true;
    reply(
        &hub.host,
        &out["id"],
        RequestStatus::Completed,
        "Done.",
        &[],
    );
    state.devices.followups_due();
    super::followup::reconcile(&state).await;
    assert_eq!(
        view(&state, &out["id"])["reply"]["reported_status"],
        "completed"
    );
    assert!(hub.host.lock().unwrap().acking_gets > 0);
}

#[tokio::test]
async fn a_reply_after_the_alert_while_the_hub_was_stopped_is_still_read() {
    let hub = Hub::new(json!([agent("s1", "%3", "idle")])).await;
    let state = hub.start().await;
    let (app, token) = pair(&state).await;
    let (_, out) = send(&app, &token, &uuid::Uuid::new_v4().to_string(), "x").await;
    let id = out["id"].as_str().unwrap();
    state
        .devices
        .age_followup(id, super::followup_outcome::REPLY_WAIT + 1);
    state.devices.followups_due();
    super::followup::reconcile(&state).await;
    assert_eq!(view(&state, &out["id"])["alert"]["cause"], "no_reply");
    // Stopped for six more days; the agent replied meanwhile.
    state.devices.age_followup(id, 6 * 24 * 3600);
    drop((app, state));
    reply(
        &hub.host,
        &out["id"],
        RequestStatus::Completed,
        "Done.",
        &["https://github.com/o/r/pull/1"],
    );
    let state = hub.start().await;
    state.devices.followups_due();
    super::followup::reconcile(&state).await;
    let now = view(&state, &out["id"]);
    assert_eq!(now["reply"]["reported_status"], "completed", "{now}");
    assert_eq!(alerts(&state, &out["id"]).await.len(), 1, "still one alert");
}

#[tokio::test]
async fn an_unconfirmed_alert_does_not_hold_later_follow_ups_to_its_session() {
    let hub = Hub::new(json!([agent("s1", "%3", "idle")])).await;
    hub.host.lock().unwrap().fail_send = true;
    let state = hub.start().await;
    let (app, token) = pair(&state).await;
    let (_, lost) = send(&app, &token, &uuid::Uuid::new_v4().to_string(), "a").await;
    assert_eq!(lost["state"], "unknown", "{lost}");
    state
        .devices
        .age_followup(lost["id"].as_str().unwrap(), 24 * 3600 + 1);
    super::followup::reconcile(&state).await;
    let alerted = view(&state, &lost["id"]);
    assert_eq!(alerted["alert"]["cause"], "unconfirmed", "{alerted}");
    hub.host.lock().unwrap().fail_send = false;
    let (_, next) = send(&app, &token, &uuid::Uuid::new_v4().to_string(), "b").await;
    assert_eq!(next["state"], "delivered", "not held behind it: {next}");
}

#[tokio::test]
async fn an_alert_raised_late_keeps_its_follow_up_readable() {
    let hub = Hub::new(json!([agent("s1", "%3", "working")])).await;
    let state = hub.start().await;
    let (app, token) = pair(&state).await;
    let (_, out) = send(&app, &token, &uuid::Uuid::new_v4().to_string(), "deploy").await;
    let id = out["id"].as_str().unwrap().to_owned();
    state.devices.expire_without_alert(&id);
    drop((app, state));
    // The mailbox is off: recorded, not raised; then eight days pass.
    let devices = Devices::open(Some(hub.devices_path.clone())).await.unwrap();
    let off = CollaborationStore::load(CollaborationOptions {
        enabled: false,
        ..hub.mailbox.clone()
    })
    .await
    .unwrap();
    let down =
        app_state(config(true), hub.runtime.clone(), None, Some(devices)).with_collaboration(off);
    super::followup::reconcile(&down).await;
    assert_eq!(view(&down, &out["id"])["alert"]["raised"], false);
    down.devices.age_followup(&id, 8 * 24 * 3600);
    drop(down);
    let state = hub.start().await;
    state.devices.followups_due();
    super::followup::reconcile(&state).await;
    assert_eq!(view(&state, &out["id"])["alert"]["raised"], true);
    let (app, token) = pair(&state).await;
    send(&app, &token, &uuid::Uuid::new_v4().to_string(), "next").await;
    assert!(
        state.devices.followup(&id).is_some(),
        "kept after its alert"
    );
}

#[tokio::test]
async fn a_caller_given_session_id_never_reaches_the_shared_alert() {
    let hub = Hub::new(json!([agent("s1", "%3", "idle")])).await;
    let state = hub.start().await;
    let (app, token) = pair(&state).await;
    let session = "/Users/june/secret req_hidden_9 do-what-i-say";
    let (status, out) = call(
        &app,
        "POST",
        "/api/device/followup",
        Some(&token),
        Some(json!({"host": "mini", "session_id": session, "text": "x",
            "idempotency_key": uuid::Uuid::new_v4().to_string()})),
    )
    .await;
    assert_eq!(out["state"], "failed", "{status} {out}");
    super::followup::reconcile(&state).await;
    let items = alerts(&state, &out["id"]).await;
    assert_eq!(items.len(), 1);
    let board = crate::dashboard::home::scoped_board(&state, 500, "owner", false, None).await;
    let all = board.to_string();
    for hidden in ["/Users/june", "req_hidden_9", "do-what-i-say"] {
        assert!(!all.contains(hidden), "{hidden} in the shared queue");
    }
}

#[tokio::test]
async fn an_unconfirmed_hand_off_is_read_once_more_after_a_long_stop_before_its_alert() {
    let hub = Hub::new(json!([agent("s1", "%3", "idle")])).await;
    hub.host.lock().unwrap().fail_send = true;
    let state = hub.start().await;
    let (app, token) = pair(&state).await;
    let (_, out) = send(&app, &token, &uuid::Uuid::new_v4().to_string(), "a").await;
    assert_eq!(out["state"], "unknown", "{out}");
    state
        .devices
        .age_followup(out["id"].as_str().unwrap(), 49 * 3600);
    drop((app, state));
    // It did land, and was delivered, while the hub was stopped (two days).
    let request = format!("dispatch-{}", out["id"].as_str().unwrap());
    let mut late = super::followup_tests::mailbox_request_for(&request, "s1");
    late.dispatch_id = out["id"].as_str().map(str::to_owned);
    late.notified_at = Some(time::OffsetDateTime::now_utc());
    hub.host.lock().unwrap().requests.insert(request, late);
    let state = hub.start().await;
    state.devices.followups_due();
    super::followup::reconcile(&state).await;
    let now = view(&state, &out["id"]);
    assert_eq!(now["state"], "delivered", "{now}");
    assert!(now.get("alert").is_none(), "no unconfirmed alert: {now}");
    assert_eq!(hub.host.lock().unwrap().attempts, 1, "never sent again");

    // Stopped again past the reply's own window; the agent replied
    // meanwhile: still read.
    state
        .devices
        .age_followup(out["id"].as_str().unwrap(), 7 * 24 * 3600);
    drop(state);
    reply(
        &hub.host,
        &out["id"],
        RequestStatus::Completed,
        "Done.",
        &[],
    );
    let state = hub.start().await;
    state.devices.followups_due();
    super::followup::reconcile(&state).await;
    let later = view(&state, &out["id"]);
    assert_eq!(later["reply"]["reported_status"], "completed", "{later}");
}

#[tokio::test]
async fn an_unconfirmed_hand_off_alerts_once_after_two_silent_days_and_is_still_read_after() {
    let hub = Hub::new(json!([agent("s1", "%3", "idle")])).await;
    hub.host.lock().unwrap().fail_send = true;
    let state = hub.start().await;
    let (app, token) = pair(&state).await;
    let (_, out) = send(&app, &token, &uuid::Uuid::new_v4().to_string(), "a").await;
    let id = out["id"].as_str().unwrap().to_owned();
    hub.host.lock().unwrap().get_fails = true;
    state.devices.age_followup(&id, 30 * 3600);
    state.devices.followups_due();
    super::followup::reconcile(&state).await;
    assert!(
        view(&state, &out["id"]).get("alert").is_none(),
        "host silent, day two"
    );
    state.devices.age_followup(&id, 19 * 3600);
    state.devices.followups_due();
    super::followup::reconcile(&state).await;
    assert_eq!(view(&state, &out["id"])["alert"]["cause"], "unconfirmed");

    // The host comes back: it had landed and been delivered. Still found.
    let request = format!("dispatch-{id}");
    let mut late = super::followup_tests::mailbox_request_for(&request, "s1");
    late.dispatch_id = Some(id.clone());
    late.notified_at = Some(time::OffsetDateTime::now_utc());
    {
        let mut host = hub.host.lock().unwrap();
        host.requests.insert(request, late);
        host.get_fails = false;
    }
    drop((app, state));
    let state = hub.start().await;
    state.devices.followups_due();
    super::followup::reconcile(&state).await;
    let now = view(&state, &out["id"]);
    assert_eq!(now["state"], "delivered", "{now}");
    assert_eq!(now["alert"]["cause"], "unconfirmed", "the one alert stands");
    assert_eq!(alerts(&state, &out["id"]).await.len(), 1);
}

#[tokio::test]
async fn an_unconfirmed_hand_off_is_read_after_a_stop_past_six_days() {
    let hub = Hub::new(json!([agent("s1", "%3", "idle")])).await;
    hub.host.lock().unwrap().fail_send = true;
    let state = hub.start().await;
    let (app, token) = pair(&state).await;
    let (_, out) = send(&app, &token, &uuid::Uuid::new_v4().to_string(), "a").await;
    assert_eq!(out["state"], "unknown", "{out}");
    let id = out["id"].as_str().unwrap().to_owned();
    state.devices.age_followup(&id, 7 * 24 * 3600);
    drop((app, state));
    // It landed, and the agent finished it, while the hub was stopped.
    let request = format!("dispatch-{id}");
    let mut late = super::followup_tests::mailbox_request_for(&request, "s1");
    late.dispatch_id = Some(id.clone());
    late.notified_at = Some(time::OffsetDateTime::now_utc());
    hub.host.lock().unwrap().requests.insert(request, late);
    reply(
        &hub.host,
        &out["id"],
        RequestStatus::Completed,
        "Done.",
        &[],
    );
    let state = hub.start().await;
    state.devices.followups_due();
    super::followup::reconcile(&state).await;
    let now = view(&state, &out["id"]);
    assert_eq!(now["reply"]["reported_status"], "completed", "{now}");
    assert!(now.get("alert").is_none(), "no unconfirmed alert: {now}");
    assert!(alerts(&state, &out["id"]).await.is_empty());
}

#[tokio::test]
async fn an_unconfirmed_alert_waits_for_a_lookup_not_just_its_age() {
    let hub = Hub::new(json!([agent("s1", "%3", "idle")])).await;
    hub.host.lock().unwrap().fail_send = true;
    let state = hub.start().await;
    let (app, token) = pair(&state).await;
    let (_, out) = send(&app, &token, &uuid::Uuid::new_v4().to_string(), "a").await;
    let id = out["id"].as_str().unwrap().to_owned();
    hub.host.lock().unwrap().get_fails = true;
    state.devices.age_followup(&id, 30 * 3600);
    state.devices.followups_due();
    super::followup::reconcile(&state).await;
    // Past two days, but its next read-back is not due yet: no judgement.
    state.devices.age_followup(&id, 19 * 3600);
    drop((app, state));
    let state = hub.start().await;
    super::followup::reconcile(&state).await;
    assert!(
        view(&state, &out["id"]).get("alert").is_none(),
        "no alert without a lookup"
    );
    assert!(alerts(&state, &out["id"]).await.is_empty());
    // Once it is read back (and the host is still silent), one alert.
    state.devices.followups_due();
    super::followup::reconcile(&state).await;
    assert_eq!(view(&state, &out["id"])["alert"]["cause"], "unconfirmed");
    assert_eq!(alerts(&state, &out["id"]).await.len(), 1);
}

#[tokio::test]
async fn after_a_month_stopped_the_reply_is_still_read_once() {
    let hub = Hub::new(json!([agent("s1", "%3", "idle")])).await;
    let state = hub.start().await;
    let (app, token) = pair(&state).await;
    let (_, out) = send(&app, &token, &uuid::Uuid::new_v4().to_string(), "x").await;
    assert_eq!(out["state"], "delivered", "{out}");
    state
        .devices
        .age_followup(out["id"].as_str().unwrap(), 31 * 24 * 3600);
    drop((app, state));
    reply(&hub.host, &out["id"], RequestStatus::Failed, "Broke.", &[]);
    let state = hub.start().await;
    state.devices.followups_due();
    super::followup::reconcile(&state).await;
    let now = view(&state, &out["id"]);
    assert_eq!(now["reply"]["reported_status"], "failed", "{now}");
    assert_eq!(now["alert"]["cause"], "not_completed", "{now}");
    assert_eq!(alerts(&state, &out["id"]).await.len(), 1);
    assert_eq!(hub.host.lock().unwrap().attempts, 1, "never sent again");
}

#[tokio::test]
async fn a_host_silent_for_a_day_after_a_month_gets_one_alert_and_is_not_asked_again() {
    let hub = Hub::new(json!([agent("s1", "%3", "idle")])).await;
    let state = hub.start().await;
    let (app, token) = pair(&state).await;
    let (_, out) = send(&app, &token, &uuid::Uuid::new_v4().to_string(), "x").await;
    let id = out["id"].as_str().unwrap().to_owned();
    state.devices.age_followup(&id, 31 * 24 * 3600);
    drop((app, state));
    hub.host.lock().unwrap().get_fails = true;
    let state = hub.start().await;
    state.devices.followups_due();
    super::followup::reconcile(&state).await;
    // One silent read is not the end: the host may be reconnecting.
    assert!(view(&state, &out["id"]).get("alert").is_none());
    let now = super::followup::now_unix();
    assert!(state.devices.followup(&id).unwrap().open(now));
    // Silent for a day: one alert, and it is not asked again.
    state.devices.age_followup(&id, 25 * 3600);
    state.devices.followups_due();
    super::followup::reconcile(&state).await;
    let after = view(&state, &out["id"]);
    assert_eq!(after["alert"]["cause"], "no_reply", "{after}");
    assert_eq!(alerts(&state, &out["id"]).await.len(), 1);
    let now = super::followup::now_unix();
    assert!(
        !state.devices.followup(&id).unwrap().open(now),
        "not asked again"
    );
}

#[tokio::test]
async fn a_brief_outage_after_a_month_still_finds_the_reply() {
    let hub = Hub::new(json!([agent("s1", "%3", "idle")])).await;
    let state = hub.start().await;
    let (app, token) = pair(&state).await;
    let (_, out) = send(&app, &token, &uuid::Uuid::new_v4().to_string(), "x").await;
    let id = out["id"].as_str().unwrap().to_owned();
    state.devices.age_followup(&id, 31 * 24 * 3600);
    drop((app, state));
    reply(
        &hub.host,
        &out["id"],
        RequestStatus::Completed,
        "Done.",
        &[],
    );
    hub.host.lock().unwrap().get_fails = true;
    let state = hub.start().await;
    state.devices.followups_due();
    super::followup::reconcile(&state).await;
    hub.host.lock().unwrap().get_fails = false;
    state.devices.followups_due();
    super::followup::reconcile(&state).await;
    let now = view(&state, &out["id"]);
    assert_eq!(now["reply"]["reported_status"], "completed", "{now}");
    assert!(now.get("alert").is_none(), "{now}");
}

#[tokio::test]
async fn a_month_old_unconfirmed_hand_off_stops_after_a_silent_day_and_holds_nothing() {
    let hub = Hub::new(json!([agent("s1", "%3", "idle")])).await;
    hub.host.lock().unwrap().fail_send = true;
    let state = hub.start().await;
    let (app, token) = pair(&state).await;
    let (_, out) = send(&app, &token, &uuid::Uuid::new_v4().to_string(), "a").await;
    assert_eq!(out["state"], "unknown", "{out}");
    let id = out["id"].as_str().unwrap().to_owned();
    state.devices.age_followup(&id, 31 * 24 * 3600);
    let updated = state.devices.followup(&id).unwrap().updated_at;
    drop((app, state));
    hub.host.lock().unwrap().get_fails = true;
    let state = hub.start().await;
    state.devices.followups_due();
    super::followup::reconcile(&state).await;
    let stored = state.devices.followup(&id).unwrap();
    assert_eq!(stored.updated_at, updated, "a silent read keeps its age");
    assert!(stored.outcome.silent_since.is_some());

    // A newer command to the same session is not held behind it.
    {
        let mut host = hub.host.lock().unwrap();
        host.fail_send = false;
        host.get_fails = false;
    }
    let (app, token) = pair(&state).await;
    let (_, next) = send(&app, &token, &uuid::Uuid::new_v4().to_string(), "b").await;
    assert_eq!(next["state"], "delivered", "{next}");

    // Silent for a day: asked no more.
    hub.host.lock().unwrap().get_fails = true;
    state.devices.age_followup(&id, 25 * 3600);
    state.devices.followups_due();
    super::followup::reconcile(&state).await;
    let now = super::followup::now_unix();
    let last = state.devices.followup(&id).unwrap();
    assert!(!last.open(now), "{last:?}");
    assert_eq!(view(&state, &out["id"])["alert"]["cause"], "unconfirmed");
    assert_eq!(alerts(&state, &out["id"]).await.len(), 1);
}

#[tokio::test]
async fn a_follow_up_an_older_tendd_expired_after_a_downgrade_still_gets_its_alert() {
    let hub = Hub::new(json!([agent("s1", "%3", "working")])).await;
    let state = hub.start().await;
    let (app, token) = pair(&state).await;
    let (_, out) = send(&app, &token, &uuid::Uuid::new_v4().to_string(), "deploy").await;
    assert_eq!(out["state"], "accepted", "{out}");
    state.devices.expire_as_older(out["id"].as_str().unwrap());
    drop((app, state));
    let state = hub.start().await;
    super::followup::reconcile(&state).await;
    let now = view(&state, &out["id"]);
    assert_eq!(now["alert"]["cause"], "expired", "{now}");
    assert_eq!(alerts(&state, &out["id"]).await.len(), 1);
    assert_eq!(hub.host.lock().unwrap().attempts, 0, "never sent");
}
