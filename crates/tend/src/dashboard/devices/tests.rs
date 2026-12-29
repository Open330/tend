use super::*;
use crate::dashboard::server::{router, AppState};
use crate::dashboard::DashboardConfig;
use crate::review::{ActorKind, NewReview, ReviewActor, ReviewStore, ReviewTarget};
use crate::state::Store;
use crate::tmux::scanner::PaneCache;
use axum::body::{to_bytes, Body};
use axum::http::{header, Request, StatusCode};
use axum::Router;
use serde_json::{json, Value};
use tower::ServiceExt;

pub(super) const TOKEN: &str = "s3cret";

fn state(token: Option<&str>) -> AppState {
    let mut cfg = DashboardConfig::loopback_default();
    cfg.token = token.map(str::to_owned);
    AppState::new(
        Store::shared(),
        Arc::new(cfg),
        Arc::new(PaneCache::new(Duration::from_secs(60))),
        crate::session::PtySessionBackend::shared(),
    )
}

pub(super) async fn call(
    app: &Router,
    method: &str,
    uri: &str,
    bearer: Option<&str>,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let mut request = Request::builder()
        .method(method)
        .uri(uri)
        .header(header::CONTENT_TYPE, "application/json");
    if let Some(bearer) = bearer {
        request = request.header(header::AUTHORIZATION, format!("Bearer {bearer}"));
    }
    let body = body.map_or_else(Body::empty, |b| Body::from(b.to_string()));
    let response = app
        .clone()
        .oneshot(request.body(body).unwrap())
        .await
        .unwrap();
    let status = response.status();
    let bytes = to_bytes(response.into_body(), 1 << 20).await.unwrap();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

#[tokio::test]
async fn pairing_qr_is_operator_only_and_encodes_a_bare_https_address() {
    let app = router(state(Some(TOKEN)));
    let path = "/api/devices/pairing-qr";
    let origin = "https://dashboard.example:8443";
    let body = json!({"origin": origin});
    let (status, _) = call(&app, "POST", path, None, Some(body.clone())).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let (status, qr) = call(&app, "POST", path, Some(TOKEN), Some(body)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(qr["address"], origin);
    let width = usize::try_from(qr["width"].as_u64().unwrap()).unwrap();
    assert_eq!(qr["modules"].as_array().unwrap().len(), width * width);

    for invalid in [
        "http://dashboard.example",
        "https://localhost",
        "https://127.0.0.2",
        "https://[::1]",
        "https://dashboard.example/path",
        "https://dashboard.example/?token=abc",
    ] {
        let (status, _) = call(
            &app,
            "POST",
            path,
            Some(TOKEN),
            Some(json!({"origin": invalid})),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{invalid}");
    }
}

/// Request, approve with the operator token, and collect the device token.
async fn pair(app: &Router, name: &str) -> (String, String) {
    pair_with(app, name, None, None).await
}

/// `pair`, asking for and granting the given scopes (absent: the field is
/// not sent, as a phase 1 app and dashboard page do).
pub(super) async fn pair_with(
    app: &Router,
    name: &str,
    ask: Option<&str>,
    grant: Option<&str>,
) -> (String, String) {
    let mut body = json!({"name": name, "platform": "ios"});
    if let Some(ask) = ask {
        body["scope"] = json!(ask);
    }
    let (status, asked) = call(app, "POST", "/auth/devices/request", None, Some(body)).await;
    assert_eq!(status, StatusCode::CREATED, "{asked}");
    let device_code = asked["device_code"].as_str().unwrap().to_owned();
    let mut approval = json!({"user_code": asked["user_code"]});
    if let Some(grant) = grant {
        approval["scope"] = json!(grant);
    }
    let (status, _) = call(
        app,
        "POST",
        "/api/devices/approve",
        Some(TOKEN),
        Some(approval),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let (status, issued) = call(
        app,
        "POST",
        "/auth/devices/token",
        None,
        Some(json!({"device_code": device_code})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{issued}");
    (
        issued["token"].as_str().unwrap().to_owned(),
        issued["device"]["id"].as_str().unwrap().to_owned(),
    )
}

async fn review_store() -> (ReviewStore, String) {
    let reviews = ReviewStore::in_memory();
    let item = reviews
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
        .unwrap();
    (reviews, item.id)
}

#[tokio::test]
async fn a_device_asks_an_operator_approves_and_the_token_is_issued_once() {
    let app = router(state(Some(TOKEN)));
    let (status, asked) = call(
        &app,
        "POST",
        "/auth/devices/request",
        None,
        Some(json!({"name": "Jiun's iPhone", "platform": "ios"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let user_code = asked["user_code"].as_str().unwrap();
    assert_eq!(user_code.len(), 9, "XXXX-XXXX");
    assert_eq!(asked["interval"], 2);
    let device_code = json!({"device_code": asked["device_code"]});
    // Not approved yet.
    let (status, body) = call(
        &app,
        "POST",
        "/auth/devices/token",
        None,
        Some(device_code.clone()),
    )
    .await;
    assert_eq!(
        (status, body["status"].clone()),
        (StatusCode::ACCEPTED, json!("pending"))
    );
    // Only an operator approves; a typed code may differ in case and dash.
    let typed = user_code.replace('-', " ").to_lowercase();
    let (status, _) = call(
        &app,
        "POST",
        "/api/devices/approve",
        None,
        Some(json!({"user_code": typed})),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let (status, approved) = call(
        &app,
        "POST",
        "/api/devices/approve",
        Some(TOKEN),
        Some(json!({"user_code": typed})),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(approved["approved"]["name"], "Jiun's iPhone");
    // Approving twice finds nothing to approve.
    let (status, _) = call(
        &app,
        "POST",
        "/api/devices/approve",
        Some(TOKEN),
        Some(json!({"user_code": typed})),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, issued) = call(
        &app,
        "POST",
        "/auth/devices/token",
        None,
        Some(device_code.clone()),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let token = issued["token"].as_str().unwrap();
    assert!(token.starts_with("tdv_"));
    // Issued once.
    let (status, _) = call(&app, "POST", "/auth/devices/token", None, Some(device_code)).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let (status, me) = call(&app, "GET", "/api/device", Some(token), None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(me["device"]["name"], "Jiun's iPhone");
    assert_eq!(me["approved_by"]["credential"], "token");
    let (_, listed) = call(&app, "GET", "/api/devices", Some(TOKEN), None).await;
    assert_eq!(listed["devices"].as_array().unwrap().len(), 1);
    assert!(listed.to_string().find("token_hash").is_none());
}

#[tokio::test]
async fn racing_polls_get_one_token() {
    let devices = Devices::memory();
    let (code, user, ..) = devices.request("phone", "ios", Scope::Decide).unwrap();
    devices
        .approve(
            &user,
            ApprovedBy {
                credential: "token".into(),
                issuer: None,
                subject: None,
                email: None,
            },
            Scope::Decide,
        )
        .unwrap();
    let handles: Vec<_> = (0..8)
        .map(|_| {
            let devices = devices.clone();
            let code = code.clone();
            std::thread::spawn(move || matches!(devices.poll(&code), Poll::Issued(..)))
        })
        .collect();
    let issued = handles
        .into_iter()
        .map(|h| h.join().unwrap())
        .filter(|issued| *issued)
        .count();
    assert_eq!(issued, 1);
    assert_eq!(devices.list().len(), 1);
}

#[tokio::test]
async fn a_device_token_decides_and_nothing_else() {
    let (reviews, id) = review_store().await;
    let dir = tempfile::tempdir().unwrap();
    let audit = dir.path().join("decisions.jsonl");
    let app = router(
        state(Some(TOKEN))
            .with_reviews(reviews.clone())
            .with_decision_audit(Some(audit.clone())),
    );
    let (token, device) = pair(&app, "phone").await;
    let (status, queue) = call(&app, "GET", "/api/decisions", Some(&token), None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        queue["hosts"][0]["queue"]["items"][0]["summary"],
        "check the migration"
    );
    let (status, _) = call(&app, "GET", "/api/decisions/history", Some(&token), None).await;
    assert_eq!(status, StatusCode::OK);
    let (status, decided) = call(
        &app,
        "POST",
        &format!("/api/decisions/reviews/{id}"),
        Some(&token),
        Some(json!({"disposition": "accepted", "note": "fine"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{decided}");
    let label = Device::label("phone", &device);
    assert!(label.starts_with("app:phone#"), "{label}");
    assert_eq!(
        decided["review"]["disposition"]["by"]["label"],
        label.as_str()
    );
    let lines = std::fs::read_to_string(&audit).unwrap();
    let review_line = lines
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .find(|line| line["action"] == "review")
        .unwrap();
    assert_eq!(review_line["by"], label.as_str());
    assert_eq!(review_line["account"]["credential"], "device");
    assert_eq!(review_line["account"]["device"], device.as_str());
    assert!(!lines.contains(&token), "the audit never holds a token");
    assert!(lines.contains("\"device_paired\"") && lines.contains("\"device_approved\""));

    // Every other operator surface refuses it, reads included.
    refuses_every_operator_route(&app, &token, &device).await;
    // The operate routes say why (403), and never "removed" (401).
    let (status, _) = call(&app, "GET", "/api/device/fleet", Some(&token), None).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    // And the operator token is not a device: /api/device is for devices.
    let (status, _) = call(&app, "GET", "/api/device", Some(TOKEN), None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

/// A `decide` device keeps and closes unanswerable questions like any
/// other decision; Close all answers 403 while it is turned off.
#[tokio::test]
#[allow(clippy::too_many_lines)] // one device, both settings
async fn a_decide_device_keeps_and_closes_unanswerable_questions() {
    use crate::collaboration::subject_check::{GoneCause, CLOSE_UNANSWERABLE_OFF, DISMISSED_BODY};
    use crate::collaboration::{
        CollaborationOptions, CollaborationStore, HumanAction, NewRequest, Participant,
        RequestKind, RequestStatus,
    };
    let collaboration = CollaborationStore::in_memory(CollaborationOptions::default());
    let asker: Participant = serde_json::from_value(json!({
        "launch_purpose": "worker", "agent_kind": "claude_code", "agent_session_id": "gone",
        "pane": "%42", "socket": "default",
        "room": {"host": "tmux", "socket": "default", "window_id": "@1"}, "state": "idle"
    }))
    .unwrap();
    let mut ids = Vec::new();
    for body in ["deploy?", "merge?"] {
        let request = collaboration
            .create(
                asker.clone(),
                Participant::console(asker.room.clone()),
                NewRequest {
                    kind: RequestKind::Question,
                    human_action: Some(HumanAction::Choice),
                    body: body.into(),
                    ..NewRequest::default()
                },
            )
            .await
            .unwrap();
        ids.push(request.id);
    }
    let kept_episode = collaboration
        .fold_for_test(&ids[0], GoneCause::PaneGone)
        .await;
    let closed_episode = collaboration.fold_for_test(&ids[1], GoneCause::Ended).await;
    let state = state(Some(TOKEN)).with_collaboration(collaboration.clone());
    // The registry shows `gone` bound to %42 on server A, and %42 gone
    // from a fresh scan: what Close all reads again in its transaction.
    {
        use crate::subject_evidence::{
            HostScan, PaneScan, ServerAnswer, ServerIncarnation, SubjectBinding,
        };
        let a = ServerIncarnation {
            pid: 1,
            start_time: 1,
        };
        let observations = state.store.subject_observations();
        observations.stamp_bindings(
            vec![(
                "gone".into(),
                SubjectBinding {
                    pane: "%42".into(),
                    endpoint: "default".into(),
                    incarnation: Some(a),
                },
            )],
            &std::collections::HashSet::new(),
        );
        observations.set_scan(PaneScan {
            at: time::OffsetDateTime::now_utc(),
            processes_read: false,
            outside: Vec::new(),
            outside_resumed: Vec::new(),
            hosts: vec![HostScan {
                kind: crate::backend::HostKind::Tmux,
                complete: true,
                servers: vec![ServerAnswer {
                    endpoint: "default".into(),
                    running: true,
                    incarnation: Some(a),
                }],
                panes: vec![],
            }],
        });
    }
    let app = router(state);
    let (token, device) = pair(&app, "phone").await;

    let (status, queue) = call(&app, "GET", "/api/decisions", Some(&token), None).await;
    assert_eq!(status, StatusCode::OK);
    let local = &queue["hosts"][0];
    assert_eq!(local["queue"]["unanswerable_count"], 2, "{local}");
    assert_eq!(local["subject_check"], true);
    assert_eq!(local["close_unanswerable"], false);
    let items = local["queue"]["items"].as_array().unwrap();
    assert_eq!(items[0]["unanswerable"]["cause"], "pane_gone");
    assert_eq!(items[0]["unanswerable"]["episode"], kept_episode.as_str());
    assert_eq!(items[0]["unanswerable"]["pane"], "%42");

    let close = json!({"items": [{"request_id": ids[1], "episode": closed_episode}]});
    let (status, refused) = call(
        &app,
        "POST",
        "/api/decisions/close-unanswerable",
        Some(&token),
        Some(close.clone()),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{refused}");
    assert_eq!(refused["error"], CLOSE_UNANSWERABLE_OFF);

    let (status, kept) = call(
        &app,
        "POST",
        "/api/decisions/keep",
        Some(&token),
        Some(json!({"request_id": ids[0], "episode": kept_episode})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{kept}");
    assert_eq!(kept["episode"], kept_episode.as_str());
    let (_, queue) = call(&app, "GET", "/api/decisions", Some(&token), None).await;
    assert_eq!(queue["hosts"][0]["queue"]["unanswerable_count"], 1);

    collaboration.set_close_unanswerable(true);
    let (_, queue) = call(&app, "GET", "/api/decisions", Some(&token), None).await;
    assert_eq!(queue["hosts"][0]["close_unanswerable"], true);
    let (status, closed) = call(
        &app,
        "POST",
        "/api/decisions/close-unanswerable",
        Some(&token),
        Some(close),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{closed}");
    assert_eq!(closed["closed"], json!([ids[1]]));
    let console = Participant::console(asker.room.clone());
    let row = collaboration.get_for(&console, &ids[1]).await.unwrap();
    assert_eq!(row.status, RequestStatus::Declined);
    assert_eq!(row.reply.unwrap().body, DISMISSED_BODY);
    let closure = row.closure.unwrap();
    assert_eq!(closure.surface, "ios");
    assert_eq!(closure.by, "person");
    assert_eq!(
        closure.actor.as_deref(),
        Some(Device::label("phone", &device).as_str())
    );
    // Deciding is all it may do: Work control and the rest refuse it.
    refuses_every_operator_route(&app, &token, &device).await;
}

/// Every operator route answers a device token, whatever its scope, as if
/// it had no credential.
async fn refuses_every_operator_route(app: &Router, token: &str, device: &str) {
    for (method, uri) in [
        ("GET", "/api/agents".to_owned()),
        ("GET", "/api/access".to_owned()),
        ("GET", "/api/fleet".to_owned()),
        ("GET", "/api/panes".to_owned()),
        ("GET", "/api/works".to_owned()),
        ("GET", "/api/collaboration".to_owned()),
        ("GET", "/api/events".to_owned()),
        ("GET", "/api/panes/%251/output".to_owned()),
        ("GET", "/api/panes/%251/output/stream".to_owned()),
        ("POST", "/api/panes/%251/prompt".to_owned()),
        ("POST", "/api/panes/%251/abort".to_owned()),
        ("POST", "/api/fleet/mini/command".to_owned()),
        ("POST", "/api/fleet/local/command".to_owned()),
        ("POST", "/api/work-control/prompt".to_owned()),
        ("POST", "/api/work-control/up".to_owned()),
        ("POST", "/api/work-control/abort".to_owned()),
        ("PUT", "/api/work-metadata".to_owned()),
        ("POST", "/api/terminal-sessions/x/input".to_owned()),
        ("POST", "/api/terminal-sessions/x/terminate".to_owned()),
        ("GET", "/api/operators".to_owned()),
        ("GET", "/api/shares".to_owned()),
        ("GET", "/api/devices".to_owned()),
        ("POST", "/api/devices/lookup".to_owned()),
        ("POST", "/api/devices/approve".to_owned()),
        ("POST", "/api/devices/remove-all".to_owned()),
        ("POST", format!("/api/devices/{device}/remove")),
        ("POST", format!("/api/devices/{device}/limit")),
    ] {
        let (status, _) = call(app, method, &uri, Some(token), Some(json!({}))).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "{method} {uri}");
    }
}

#[tokio::test]
async fn an_operate_device_gets_its_routes_and_no_operator_route() {
    let app = router(state(Some(TOKEN)));
    let (token, device) = pair_with(&app, "phone", Some("operate"), Some("operate")).await;
    let (status, me) = call(&app, "GET", "/api/device", Some(&token), None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(me["scope"], json!(["decisions", "operate"]));
    // Past the gate: this test state has no Fleet manager, so 503, not 403.
    let (status, _) = call(&app, "GET", "/api/device/fleet", Some(&token), None).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    let (status, _) = call(&app, "GET", "/api/decisions", Some(&token), None).await;
    assert_eq!(status, StatusCode::OK);
    refuses_every_operator_route(&app, &token, &device).await;
    // A route is matched exactly: nothing under /api/device/ is a prefix match.
    let (status, _) = call(&app, "GET", "/api/device/fleet/x", Some(&token), None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn the_operator_grants_at_most_what_was_asked_and_at_most_what_was_ticked() {
    let app = router(state(Some(TOKEN)));
    for (ask, grant, scope) in [
        (Some("operate"), None, json!(["decisions"])),
        (Some("operate"), Some("decide"), json!(["decisions"])),
        (Some("decide"), Some("operate"), json!(["decisions"])),
        (None, Some("operate"), json!(["decisions"])),
        (Some("admin"), Some("admin"), json!(["decisions"])),
        (
            Some("operate"),
            Some("operate"),
            json!(["decisions", "operate"]),
        ),
    ] {
        let (token, _) = pair_with(&app, "phone", ask, grant).await;
        let (_, me) = call(&app, "GET", "/api/device", Some(&token), None).await;
        assert_eq!(me["scope"], scope, "asked {ask:?}, granted {grant:?}");
    }
}

#[tokio::test]
async fn looking_a_code_up_grants_nothing() {
    let app = router(state(Some(TOKEN)));
    let (_, asked) = call(
        &app,
        "POST",
        "/auth/devices/request",
        None,
        Some(json!({"name": "phone", "platform": "ios", "scope": "operate"})),
    )
    .await;
    let code = asked["user_code"].as_str().unwrap().to_owned();
    // Only an operator may look.
    let (status, _) = call(
        &app,
        "POST",
        "/api/devices/lookup",
        None,
        Some(json!({"user_code": code})),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let (status, seen) = call(
        &app,
        "POST",
        "/api/devices/lookup",
        Some(TOKEN),
        Some(json!({"user_code": code.to_lowercase().replace('-', "")})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{seen}");
    assert_eq!(seen["request"]["name"], "phone");
    assert_eq!(seen["request"]["scope"], "operate");
    let (status, _) = call(
        &app,
        "POST",
        "/auth/devices/token",
        None,
        Some(json!({"device_code": asked["device_code"]})),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED, "still pending after a lookup");
    let (status, _) = call(
        &app,
        "POST",
        "/api/devices/lookup",
        Some(TOKEN),
        Some(json!({"user_code": code, "scope": "operate"})),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::BAD_REQUEST,
        "a lookup takes nothing else"
    );
}

#[tokio::test]
async fn limit_to_deciding_narrows_at_once_and_survives_a_restart() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("devices.sqlite3");
    let audit = dir.path().join("decisions.jsonl");
    let devices = Devices::open(Some(path.clone())).await.unwrap();
    let app = router(
        state(Some(TOKEN))
            .with_devices(devices)
            .with_decision_audit(Some(audit.clone())),
    );
    let (token, device) = pair_with(&app, "phone", Some("operate"), Some("operate")).await;
    let (status, _) = call(&app, "GET", "/api/device/fleet", Some(&token), None).await;
    assert_ne!(status, StatusCode::FORBIDDEN);
    // A device cannot limit (or widen) itself.
    let (status, _) = call(
        &app,
        "POST",
        &format!("/api/devices/{device}/limit"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let (status, _) = call(
        &app,
        "POST",
        &format!("/api/devices/{device}/limit"),
        Some(TOKEN),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let (status, _) = call(&app, "GET", "/api/device/fleet", Some(&token), None).await;
    assert_eq!(
        status,
        StatusCode::FORBIDDEN,
        "narrowed on the next request"
    );
    let (status, _) = call(&app, "GET", "/api/decisions", Some(&token), None).await;
    assert_eq!(status, StatusCode::OK, "still paired, still decides");
    let (status, _) = call(&app, "POST", "/api/devices/nope/limit", Some(TOKEN), None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert!(std::fs::read_to_string(&audit)
        .unwrap()
        .contains("\"device_limited\""));
    drop(app);
    let reopened = Devices::open(Some(path)).await.unwrap();
    let listed = reopened.list();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].scope, Scope::Decide);
}

#[tokio::test]
async fn a_phase_1_store_opens_with_every_device_deciding() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("devices.sqlite3");
    {
        let connection = rusqlite::Connection::open(&path).unwrap();
        connection
            .execute_batch(
                "PRAGMA application_id=0x4D584456; PRAGMA user_version=1; \
                 CREATE TABLE devices (id TEXT PRIMARY KEY, token_hash BLOB NOT NULL UNIQUE, \
                 name TEXT NOT NULL, platform TEXT NOT NULL, approved_by TEXT NOT NULL, \
                 created_at INTEGER NOT NULL, last_seen_at INTEGER NOT NULL);",
            )
            .unwrap();
        let now = now_unix();
        connection
            .execute(
                "INSERT INTO devices VALUES ('dev_old', ?1, 'old phone', 'ios', ?2, ?3, ?3)",
                rusqlite::params![
                    sha256("tdv_old").as_slice(),
                    serde_json::to_string(&token_by()).unwrap(),
                    now
                ],
            )
            .unwrap();
    }
    let devices = Devices::open(Some(path.clone())).await.unwrap();
    let auth = devices.authenticate(Some("Bearer tdv_old")).unwrap();
    assert_eq!(auth.scope, Scope::Decide);
    drop(devices);
    let connection = rusqlite::Connection::open(&path).unwrap();
    let version: i64 = connection
        .query_row("PRAGMA user_version", [], |row| row.get(0))
        .unwrap();
    assert_eq!(version, 2);
    // A value this code does not know is never more than deciding.
    connection
        .execute("UPDATE devices SET scope = 'root'", [])
        .unwrap();
    drop(connection);
    let devices = Devices::open(Some(path)).await.unwrap();
    assert_eq!(
        devices.authenticate(Some("Bearer tdv_old")).unwrap().scope,
        Scope::Decide
    );
}

#[test]
fn the_device_fleet_leaves_out_what_the_app_does_not_show() {
    let full = json!({
        "generated_at": "2026-11-16T00:00:00Z",
        "hosts": [{
            "alias": "mini", "local": false, "mode": "control", "state": "online",
            "ssh_target": "jiun@mini", "labels": {"a": "b"}, "annotations": {},
            "capabilities": ["capture"], "tend_version": "0.10.20",
            "remote": {
                "agents": [{
                    "kind": "claude_code", "agent_session_id": "s1", "pane": "%1",
                    "tmux_socket": "/tmp/x", "pid": 42, "cwd": "/w/tend", "state": "working",
                    "last_response": "x".repeat(40_000), "workload": {"cpu": 1},
                    "last_response_at": "2026-11-16T00:00:01Z",
                    "awaiting_reply": {"question": "q".repeat(50_000), "since": "t", "extra": {"a": 1}},
                    "last_input": {"tokens": 150_000, "at": "t", "cache_ttl_secs": 3600, "extra": 1},
                    "background": {"shells": 1, "agents": 0, "command": "secret"},
                    "model": {"nested": "not a scalar"},
                }],
                "panes": [{"pane_id": "%2", "current_path": "/secret"}],
                "backends": [{"kind": "tmux"}],
            },
        }],
    });
    let cut = super::operate::cut(&full);
    let host = &cut["hosts"][0];
    assert_eq!(host["alias"], "mini");
    assert_eq!(host["tend_version"], "0.10.20");
    for gone in ["ssh_target", "labels", "annotations", "capabilities"] {
        assert!(host.get(gone).is_none(), "{gone}");
    }
    assert!(host["remote"].get("panes").is_none());
    assert!(host["remote"].get("backends").is_none());
    let agent = &host["remote"]["agents"][0];
    assert_eq!(agent["agent_session_id"], "s1");
    assert_eq!(agent["cwd"], "/w/tend");
    for gone in ["tmux_socket", "pid", "workload"] {
        assert!(agent.get(gone).is_none(), "{gone}");
    }
    assert!(agent["last_response"].as_str().unwrap().len() <= 16 * 1024 + 4);
    // The app tells a repeated answer from the one it showed by this stamp.
    assert_eq!(agent["last_response_at"], "2026-11-16T00:00:01Z");
    // Nested text is bounded too, and only listed nested fields pass.
    assert!(agent["awaiting_reply"]["question"].as_str().unwrap().len() <= 16 * 1024 + 4);
    assert_eq!(agent["awaiting_reply"]["since"], "t");
    assert!(agent["awaiting_reply"].get("extra").is_none());
    assert_eq!(
        agent["last_input"],
        json!({"tokens": 150_000, "at": "t", "cache_ttl_secs": 3600})
    );
    assert_eq!(agent["background"], json!({"shells": 1, "agents": 0}));
    assert!(
        agent.get("model").is_none(),
        "a structure nobody listed is dropped"
    );
    assert!(cut.to_string().len() < 64 * 1024);
}

/// A generated external id glued to the letters before it, crossing the
/// 16 KiB cap, in a local agent's field and a host's: the cap would keep
/// only its head, which neither the whole-id rule nor the cut-off rule
/// reads (it starts mid-word); the device fleet reads every field whole
/// first, so no part of the id reaches `/api/device/fleet` or its digest.
#[test]
fn the_device_fleet_reads_an_id_whole_before_the_cap() {
    let identity = crate::collaboration::redact::SAMPLE_IDENTITY;
    let id = &identity["external:".len()..identity.rfind(':').unwrap()];
    // Twenty bytes of the id before the cut: `external_` and 11 hex digits.
    let glued = format!("{}{id} done", "a".repeat(16 * 1024 - 20));
    let head = &glued[..16 * 1024];
    assert!(head.ends_with(&id[..20]));
    assert_eq!(crate::collaboration::redact::redact_text(head), None);
    let full = json!({
        "generated_at": "2026-11-16T00:00:00Z",
        "hosts": [{
            "alias": "mini", "local": true, "state": "online", "error": glued.clone(),
            "remote": {"agents": [{
                "agent_session_id": "s1", "state": "idle", "last_response": glued.clone(),
                "recap": glued.clone(), "awaiting_reply": {"question": glued.clone(), "since": "t"},
            }]},
        }],
    });
    for answer in [
        super::operate::cut(&full),
        super::operate::device_fleet(full.clone()),
    ] {
        let text = answer.to_string();
        assert!(
            !text.contains(&id[9..17]),
            "{}",
            &text[..200.min(text.len())]
        );
        let agent = &answer["hosts"][0]["remote"]["agents"][0];
        assert_eq!(agent["agent_session_id"], "s1");
        for gone in ["last_response", "recap", "awaiting_reply"] {
            assert!(agent.get(gone).is_none(), "{gone}");
        }
        assert!(answer["hosts"][0].get("error").is_none());
    }
}

/// A wake prompt longer than the 16 KiB cap, whose marker sits past it: the
/// device fleet classifies every field whole before capping it, so neither
/// the prompt nor its capped head (which alone would no longer read as a
/// wake) reaches a device, and a waiting question cut from a wake response
/// goes with it.
#[test]
fn the_device_fleet_classifies_a_wake_before_capping_it() {
    let wake = format!(
        "[tend] Update on your delegated work\n{}\n@muse{}1 new update(s) on your assignment.",
        "x".repeat(20_000),
        crate::collaboration::EXTERNAL_NOTICE_MARK
    );
    assert!(crate::collaboration::external_wake_prompt(&wake));
    assert!(!crate::collaboration::external_wake_prompt(
        &wake[..16 * 1024]
    ));
    let full = json!({
        "generated_at": "2026-11-16T00:00:00Z",
        "hosts": [{
            "alias": "mini", "state": "online",
            "remote": {
                "agents": [
                    {"agent_session_id": "prompt", "state": "idle", "last_prompt": wake.clone(),
                     "ai_title": wake.clone()},
                    {"agent_session_id": "response", "state": "idle", "last_response": wake.clone(),
                     "awaiting_reply": {"question": "Should I go on?", "since": "t"}},
                ],
            },
        }],
    });
    let cut = super::operate::cut(&full);
    let text = cut.to_string();
    assert!(
        !text.contains("delegated work") && !text.contains("muse"),
        "{text}"
    );
    let agents = &cut["hosts"][0]["remote"]["agents"];
    assert_eq!(agents[0]["agent_session_id"], "prompt");
    assert!(agents[0].get("last_prompt").is_none() && agents[0].get("ai_title").is_none());
    assert_eq!(agents[1]["agent_session_id"], "response");
    assert!(agents[1].get("last_response").is_none());
    assert!(agents[1].get("awaiting_reply").is_none(), "{text}");
}

/// An agent an external participant woke (its last prompt is a wake) on
/// this host and another, and one waiting on a question that names an
/// external row: a new wake moves the first's state and activity moments
/// and the question's time, and the device's Fleet answer stays the same
/// (no such moment, no empty question), as Home shows no moment of such an
/// agent. An ordinary agent's moments still show.
#[test]
fn the_device_fleet_shows_no_moment_of_an_external_wake() {
    let wake = format!(
        "[tend:dispatch-secret-1] @muse{}an update on your assignment.\n\nMerged?",
        crate::collaboration::EXTERNAL_NOTICE_MARK
    );
    let snapshot = |moment: &str| {
        let agents = json!([
            {"agent_session_id": "woken", "state": "waiting_input", "last_prompt": wake.clone(),
             "started_at": "2026-11-16T00:00:00Z", "state_entered_at": moment,
             "last_activity_at": moment,
             "awaiting_reply": {"question": "Which branch?", "since": moment}},
            {"agent_session_id": "ordinary", "state": "idle", "last_prompt": "fix toast",
             "started_at": "2026-11-16T00:00:00Z", "state_entered_at": "2026-11-16T00:05:00Z",
             "last_activity_at": "2026-11-16T00:06:00Z"},
            {"agent_session_id": "asks", "state": "waiting_input", "last_prompt": "fix toast",
             "started_at": "2026-11-16T00:00:00Z",
             "awaiting_reply": {"question": "Merge xreq_0123456789abcdef_9_x now?", "since": moment}},
            {"agent_session_id": "endpoint", "state": "waiting_input", "last_prompt": "fix toast",
             "started_at": "2026-11-16T00:00:00Z",
             "last_notification": format!("Reply to {}?", crate::collaboration::redact::SAMPLE_IDENTITY),
             "awaiting_reply": {"question": format!("Tell {} the branch?", crate::collaboration::redact::SAMPLE_IDENTITY.to_ascii_uppercase()), "since": moment}},
        ]);
        json!({
            "generated_at": "2026-11-16T01:00:00Z",
            "hosts": [
                {"alias": "this", "local": true, "state": "online", "remote": {"agents": agents.clone()}},
                {"alias": "mini", "state": "online", "remote": {"agents": agents}},
            ],
        })
    };
    let before = super::operate::device_fleet(snapshot("2026-11-16T00:10:00Z"));
    let after = super::operate::device_fleet(snapshot("2026-11-16T00:50:00Z"));
    assert_eq!(before, after);
    let ordinary = &before["hosts"][0]["remote"]["agents"][1];
    assert_eq!(
        ordinary["state_entered_at"], "2026-11-16T00:05:00Z",
        "{before}"
    );
    assert_eq!(
        ordinary["last_activity_at"], "2026-11-16T00:06:00Z",
        "{before}"
    );
    // A waiting question naming an external row goes, and when it was
    // asked with it.
    let woken = &before["hosts"][0]["remote"]["agents"][0];
    assert_eq!(
        woken["awaiting_reply"],
        json!({"question": "Which branch?"}),
        "{before}"
    );
    let asks = &before["hosts"][0]["remote"]["agents"][2];
    assert_eq!(asks["agent_session_id"], "asks", "{before}");
    assert!(asks.get("awaiting_reply").is_none(), "{before}");
    // An external endpoint's identity, in any case, goes the same way, on
    // this host and on the Fleet host alike.
    for host in 0..2 {
        let endpoint = &before["hosts"][host]["remote"]["agents"][3];
        assert_eq!(endpoint["agent_session_id"], "endpoint", "{before}");
        assert!(endpoint.get("awaiting_reply").is_none(), "{before}");
        assert!(endpoint.get("last_notification").is_none(), "{before}");
    }
    assert!(!before.to_string().contains("engagement_9b8a"), "{before}");
    assert!(
        !before
            .to_string()
            .to_ascii_lowercase()
            .contains("external_3f2a"),
        "{before}"
    );
}

#[tokio::test]
async fn removal_and_sign_out_end_a_device_at_once() {
    let app = router(state(Some(TOKEN)));
    let (one, one_id) = pair(&app, "one").await;
    let (two, _) = pair(&app, "two").await;
    let (three, _) = pair(&app, "three").await;
    let (status, _) = call(
        &app,
        "POST",
        &format!("/api/devices/{one_id}/remove"),
        Some(TOKEN),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let (status, _) = call(&app, "GET", "/api/decisions", Some(&one), None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    // Sign out from the device itself.
    let (status, _) = call(&app, "POST", "/api/device/forget", Some(&two), None).await;
    assert_eq!(status, StatusCode::OK);
    let (status, _) = call(&app, "GET", "/api/device", Some(&two), None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let (status, body) = call(&app, "POST", "/api/devices/remove-all", Some(TOKEN), None).await;
    assert_eq!(
        (status, body["removed"].clone()),
        (StatusCode::OK, json!(1))
    );
    let (status, _) = call(&app, "GET", "/api/device", Some(&three), None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

#[test]
fn devices_expire_when_idle_or_old() {
    let devices = Devices::memory();
    let by = ApprovedBy {
        credential: "token".into(),
        issuer: None,
        subject: None,
        email: None,
    };
    let issue = |name: &str| {
        let (code, user, ..) = devices.request(name, "ios", Scope::Decide).unwrap();
        devices.approve(&user, by.clone(), Scope::Decide).unwrap();
        match devices.poll(&code) {
            Poll::Issued(device, token) => (device.id, token),
            other => panic!("{other:?}"),
        }
    };
    let (idle, idle_token) = issue("idle");
    let (old, old_token) = issue("old");
    let (fresh, fresh_token) = issue("fresh");
    devices.age_device(&idle, IDLE_EXPIRY, IDLE_EXPIRY);
    // Used every day, but paired past the maximum lifetime.
    devices.age_device(&old, MAX_LIFETIME, 0);
    devices.age_device(&fresh, IDLE_EXPIRY - 60, IDLE_EXPIRY - 60);
    let bearer = |token: &str| format!("Bearer {token}");
    assert!(devices.authenticate(Some(&bearer(&idle_token))).is_none());
    assert!(devices.authenticate(Some(&bearer(&old_token))).is_none());
    assert!(devices.authenticate(Some(&bearer(&fresh_token))).is_some());
    assert_eq!(devices.list().len(), 1);
    // Not a device token at all.
    assert!(devices.authenticate(Some("Bearer s3cret")).is_none());
    assert!(
        devices.authenticate(Some(&fresh_token)).is_none(),
        "needs the Bearer scheme"
    );
}

#[tokio::test]
async fn pending_requests_are_bounded_and_need_a_dashboard_token() {
    let app = router(state(Some(TOKEN)));
    for _ in 0..MAX_REQUESTS {
        let (status, _) = call(
            &app,
            "POST",
            "/auth/devices/request",
            None,
            Some(json!({"name": "x"})),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED);
    }
    let (status, _) = call(
        &app,
        "POST",
        "/auth/devices/request",
        None,
        Some(json!({"name": "x"})),
    )
    .await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
    // A wrong device code never slows down anyone else.
    for _ in 0..20 {
        let (status, _) = call(
            &app,
            "POST",
            "/auth/devices/token",
            None,
            Some(json!({"device_code": "nope"})),
        )
        .await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
    }
    let app = router(state(None));
    let (status, _) = call(
        &app,
        "POST",
        "/auth/devices/request",
        None,
        Some(json!({"name": "x"})),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _) = call(&app, "GET", "/api/decisions", Some("tdv_x"), None).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
}

#[test]
fn names_and_codes_are_cleaned() {
    assert_eq!(clean_name("  \u{1b}[31mphone#2\n "), "[31mphone2");
    assert_eq!(clean_name(""), "device");
    assert_eq!(clean_name(&"x".repeat(200)).chars().count(), MAX_NAME_CHARS);
    assert_eq!(clean_platform("ios"), "ios");
    assert_eq!(clean_platform("<script>"), "other");
    assert_eq!(normalize_user_code(" bcdf-ghjk "), "BCDFGHJK");
    for _ in 0..200 {
        let code = random_user_code();
        assert_eq!(code.len(), USER_CODE_LEN);
        assert!(code.bytes().all(|b| USER_CODE_ALPHABET.contains(&b)));
    }
}

#[tokio::test]
async fn the_store_is_created_at_the_first_pairing_and_survives_a_restart() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("devices/devices.sqlite3");
    let devices = Devices::open(Some(path.clone())).await.unwrap();
    assert!(!path.exists(), "nothing is written before a device pairs");
    let (code, user, ..) = devices.request("phone", "ios", Scope::Decide).unwrap();
    devices
        .approve(
            &user,
            ApprovedBy {
                credential: "session".into(),
                issuer: Some("https://id".into()),
                subject: Some("u1".into()),
                email: Some("a@b".into()),
            },
            Scope::Decide,
        )
        .unwrap();
    let Poll::Issued(device, token) = devices.poll(&code) else {
        panic!("not issued")
    };
    assert!(path.exists());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }
    let stored = std::fs::read(&path).unwrap();
    assert!(
        !stored.windows(token.len()).any(|w| w == token.as_bytes()),
        "only the hash is stored"
    );
    // A second daemon cannot open it while the first holds it.
    assert!(storage::Storage::open(&path).is_err());
    drop(devices);
    let reopened = Devices::open(Some(path)).await.unwrap();
    let auth = reopened
        .authenticate(Some(&format!("Bearer {token}")))
        .unwrap();
    assert_eq!(auth.id, device.id);
    assert_eq!(auth.approved_by.email.as_deref(), Some("a@b"));
}

fn token_by() -> ApprovedBy {
    ApprovedBy {
        credential: "token".into(),
        issuer: None,
        subject: None,
        email: None,
    }
}

/// An approved request's device code.
fn approved(devices: &Devices, name: &str) -> String {
    let (code, user, ..) = devices.request(name, "ios", Scope::Decide).unwrap();
    devices.approve(&user, token_by(), Scope::Decide).unwrap();
    code
}

async fn store_with(paired: usize) -> (tempfile::TempDir, PathBuf, Arc<Devices>) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("devices.sqlite3");
    let devices = Devices::open(Some(path.clone())).await.unwrap();
    for i in 0..paired {
        let code = approved(&devices, &format!("d{i}"));
        assert!(matches!(devices.poll(&code), Poll::Issued(..)));
    }
    (dir, path, devices)
}

fn stored_rows(path: &std::path::Path) -> i64 {
    rusqlite::Connection::open(path)
        .unwrap()
        .query_row("SELECT COUNT(*) FROM devices", [], |row| row.get(0))
        .unwrap()
}

#[tokio::test]
async fn remove_all_never_misses_a_token_being_issued() {
    let (_dir, path, devices) = store_with(1).await;
    let code = approved(&devices, "late");
    // Hold the store so the poll stops between taking its request and
    // writing the device; remove all arrives meanwhile.
    let slot = devices.storage_slot();
    let poller = {
        let devices = devices.clone();
        std::thread::spawn(move || devices.poll(&code))
    };
    std::thread::sleep(Duration::from_millis(100));
    let remover = {
        let devices = devices.clone();
        std::thread::spawn(move || devices.remove_all().unwrap())
    };
    std::thread::sleep(Duration::from_millis(100));
    drop(slot);
    let issued = poller.join().unwrap();
    let count = remover.join().unwrap();
    // Remove all ran after the issuance finished, and took it with it.
    let Poll::Issued(_, token) = issued else {
        panic!("{issued:?}")
    };
    assert_eq!(count, 2);
    assert!(devices
        .authenticate(Some(&format!("Bearer {token}")))
        .is_none());
    assert!(devices.list().is_empty());
    assert_eq!(stored_rows(&path), 0);
}

#[tokio::test]
async fn remove_all_cancels_approvals_not_yet_collected() {
    let devices = Devices::memory();
    let code = approved(&devices, "phone");
    devices.remove_all().unwrap();
    assert!(matches!(devices.poll(&code), Poll::Invalid));
}

#[tokio::test]
async fn parallel_issuance_never_exceeds_the_device_limit() {
    let (_dir, path, devices) = store_with(MAX_DEVICES - 1).await;
    let codes = [approved(&devices, "a"), approved(&devices, "b")];
    let slot = devices.storage_slot();
    let polls: Vec<_> = codes
        .into_iter()
        .map(|code| {
            let devices = devices.clone();
            std::thread::spawn(move || devices.poll(&code))
        })
        .collect();
    std::thread::sleep(Duration::from_millis(100));
    drop(slot);
    let results: Vec<Poll> = polls.into_iter().map(|p| p.join().unwrap()).collect();
    assert_eq!(
        results
            .iter()
            .filter(|r| matches!(r, Poll::Issued(..)))
            .count(),
        1
    );
    assert_eq!(
        results.iter().filter(|r| matches!(r, Poll::Full)).count(),
        1
    );
    assert_eq!(devices.list().len(), MAX_DEVICES);
    drop(devices);
    assert_eq!(stored_rows(&path), i64::try_from(MAX_DEVICES).unwrap());
    // And the store still opens.
    assert_eq!(
        Devices::open(Some(path)).await.unwrap().list().len(),
        MAX_DEVICES
    );
}

/// A Fleet with one control host whose snapshot has an agent in `%3` and
/// a shell in `%4`; the fake relay answers `capture` with 1,000 lines and
/// records the pane keys it was asked for.
async fn fleet_with_an_agent() -> (
    crate::fleet::FleetRuntime,
    Arc<std::sync::Mutex<Vec<crate::topology::PaneKey>>>,
) {
    use crate::fleet::{FleetCommandResult, FleetOperation};
    let store = Arc::new(crate::fleet::FleetStore::new());
    let now = "2026-11-16T00:00:00Z";
    let pane = |id: &str| {
        json!({
            "pane_id": id, "session_id": "$1", "session": "work", "window_id": "@1",
            "window_name": "w", "window_index": "0", "pane_index": "0", "tty": "/dev/ttys1",
            "current_command": "node", "title": "t", "current_path": "/w", "pane_pid": 42,
            "socket": "default"
        })
    };
    let host: crate::fleet::FleetHostSnapshot = serde_json::from_value(json!({
        "alias": "mini", "local": false, "ssh_target": "jiun@mini", "labels": {}, "annotations": {},
        "mode": "control", "state": "online",
        "remote": {
            "revision": 1, "observed_at": now, "sessions": [], "backends": [],
            "panes": [pane("%3"), pane("%4")],
            "agents": [{
                "kind": "claude_code", "agent_session_id": "s-agent", "pane": "%3",
                "tmux_socket": "default", "state": "working", "started_at": now,
                "last_activity_at": now, "state_entered_at": now
            }]
        }
    }))
    .unwrap();
    store.upsert_host(host).await;
    let (runtime, mut commands) = crate::fleet::FleetRuntime::new(store);
    let asked = Arc::new(std::sync::Mutex::new(Vec::new()));
    let seen = asked.clone();
    tokio::spawn(async move {
        while let Some(command) = commands.recv().await {
            let result = match command.operation {
                FleetOperation::Capture { pane, .. } => {
                    seen.lock().unwrap().push(pane);
                    let text = (0..1000)
                        .map(|i| format!("line {i}"))
                        .collect::<Vec<_>>()
                        .join("\n");
                    Ok(FleetCommandResult::capture(Some(text)))
                }
                other => Err(format!("a device route sent {other:?}")),
            };
            let _ = command.reply.send(result);
        }
    });
    (runtime, asked)
}

#[tokio::test]
#[allow(clippy::too_many_lines)] // one device walked through every refusal
async fn an_operate_device_reads_one_agents_output_and_nothing_else() {
    let dir = tempfile::tempdir().unwrap();
    let audit = dir.path().join("decisions.jsonl");
    let (runtime, asked) = fleet_with_an_agent().await;
    let app = router(
        state(Some(TOKEN))
            .with_fleet(Some(runtime))
            .with_decision_audit(Some(audit.clone())),
    );
    let (token, device) = pair_with(&app, "phone", Some("operate"), Some("operate")).await;
    let (_, me) = call(&app, "GET", "/api/device", Some(&token), None).await;
    assert_eq!(
        me["features"],
        json!([
            "decision_submission",
            "decision_submission_check",
            "home",
            "task_finish",
            "capture",
            "work",
            "fleet_events"
        ])
    );
    let body = |session: &str| Some(json!({"host": "mini", "session_id": session}));

    let (status, out) = call(
        &app,
        "POST",
        "/api/device/capture",
        Some(&token),
        body("s-agent"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{out}");
    let text = out["capture"].as_str().unwrap();
    assert_eq!(text.lines().count(), 400, "bounded to the last lines");
    assert!(text.ends_with("line 999"));
    let keys = asked.lock().unwrap().clone();
    assert_eq!(keys.len(), 1);
    assert_eq!(
        keys[0].pane_id, "%3",
        "the agent's pane, resolved by the server"
    );

    // A pane without an agent, another host, an unknown session, extra
    // fields: refused before anything is sent.
    for (request, expected) in [
        (body("%4"), StatusCode::NOT_FOUND),
        (
            Some(json!({"host": "elsewhere", "session_id": "s-agent"})),
            StatusCode::NOT_FOUND,
        ),
        (body(""), StatusCode::NOT_FOUND),
        (
            Some(json!({"host": "mini", "session_id": "s-agent", "pane": "%4"})),
            StatusCode::BAD_REQUEST,
        ),
    ] {
        let (status, _) = call(
            &app,
            "POST",
            "/api/device/capture",
            Some(&token),
            request.clone(),
        )
        .await;
        assert_eq!(status, expected, "{request:?}");
    }
    assert_eq!(
        asked.lock().unwrap().len(),
        1,
        "no other capture reached the host"
    );

    // Too large to read: refused, and still recorded.
    let big = Some(json!({"host": "mini", "session_id": "x".repeat(4096)}));
    let (status, _) = call(&app, "POST", "/api/device/capture", Some(&token), big).await;
    assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE);
    // A decide device may not; the audit names every attempt.
    let (decide, _) = pair_with(&app, "other", None, None).await;
    let (status, _) = call(
        &app,
        "POST",
        "/api/device/capture",
        Some(&decide),
        body("s-agent"),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let lines: Vec<Value> = std::fs::read_to_string(&audit)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .collect();
    let action = |name: &str| {
        lines
            .iter()
            .filter(|l| l["action"] == name)
            .cloned()
            .collect::<Vec<_>>()
    };
    let captures = action("device_capture");
    assert_eq!(captures.len(), 6);
    assert_eq!(captures[0]["status"], 200);
    assert_eq!(captures[0]["account"]["device"], device.as_str());
    assert_eq!(captures[5]["status"], 413);
    let requested = action("device_capture_requested");
    assert_eq!(requested.len(), 1, "an intent line before the one dispatch");
    assert_eq!(requested[0]["pane"], "%3");
    assert_eq!(action("device_operate_refused").len(), 1);
    assert!(
        !serde_json::to_string(&lines).unwrap().contains("line 999"),
        "the audit never holds output"
    );
}

/// An assistant that asks about several agents at once reads them all, one
/// after another; it used to get `429` for all but the first.
#[tokio::test]
async fn a_capture_waits_for_the_same_devices_earlier_one() {
    let (runtime, asked) = fleet_with_an_agent().await;
    let state = state(Some(TOKEN)).with_fleet(Some(runtime));
    let app = router(state.clone());
    let (token, device) = pair_with(&app, "phone", Some("operate"), Some("operate")).await;
    assert!(state.devices.begin_capture(&device), "one is in flight");
    let waiting = tokio::spawn({
        let (app, token) = (app.clone(), token.clone());
        async move {
            call(
                &app,
                "POST",
                "/api/device/capture",
                Some(&token),
                Some(json!({"host": "mini", "session_id": "s-agent"})),
            )
            .await
        }
    });
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    assert!(!waiting.is_finished());
    assert!(asked.lock().unwrap().is_empty(), "still one at a time");
    state.devices.end_capture(&device);
    let (status, out) = waiting.await.unwrap();
    assert_eq!(status, StatusCode::OK, "{out}");
    assert_eq!(asked.lock().unwrap().len(), 1);
    assert!(state.devices.begin_capture(&device), "and gave it back");

    // Limited while it waited: nothing is read.
    let waiting = tokio::spawn(async move {
        call(
            &app,
            "POST",
            "/api/device/capture",
            Some(&token),
            Some(json!({"host": "mini", "session_id": "s-agent"})),
        )
        .await
    });
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    assert!(state.devices.limit(&device).unwrap());
    state.devices.end_capture(&device);
    assert_eq!(waiting.await.unwrap().0, StatusCode::FORBIDDEN);
    assert_eq!(asked.lock().unwrap().len(), 1);
}

#[test]
fn capture_tails_are_bounded_in_lines_and_bytes() {
    let long = vec!["é".repeat(20_000); 10].join(
        "
",
    );
    let out = super::operate::tail(&long);
    assert!(out.len() <= 64 * 1024);
    assert!(out.chars().all(|c| c == 'é' || c == '\n'));
    assert_eq!(super::operate::tail("a\nb\n"), "a\nb");
}

#[test]
fn an_agents_pane_is_told_apart_by_its_endpoint_or_not_at_all() {
    let pane = |id: &str, socket: Option<&str>| -> crate::tmux::PaneInfo {
        serde_json::from_value(json!({
            "pane_id": id, "session_id": "$1", "session": "s", "window_id": "@1",
            "window_name": "w", "window_index": "0", "pane_index": "0", "tty": "/dev/ttys1",
            "current_command": "zsh", "title": "t", "current_path": "/", "pane_pid": 1,
            "socket": socket
        }))
        .unwrap()
    };
    let panes = [
        pane("%3", Some("private-shell")),
        pane("%3", Some("default")),
    ];
    let pick = |socket| super::operate::agent_pane(&panes, "%3", socket).map(|p| p.socket.clone());
    // No socket on the agent: two %3 panes, so neither.
    assert_eq!(pick(None), None);
    assert_eq!(pick(Some("default")), Some(Some("default".into())));
    assert_eq!(pick(Some("elsewhere")), None);
    // One %3 pane: an agent without a socket gets it.
    let single = [pane("%3", Some("default"))];
    assert!(super::operate::agent_pane(&single, "%3", None).is_some());
    // A pane that names no socket does not match an agent that names one.
    let unnamed = [pane("%3", None)];
    assert!(super::operate::agent_pane(&unnamed, "%3", Some("default")).is_none());
}

// ---------------------------------------------------------------------------
// Starting new work from a device.

type Launched = Arc<std::sync::Mutex<Vec<crate::work_control::WorkUpRequest>>>;

/// A Fleet with one control host, `mini`, whose agent works in `/w/tend`;
/// its relay lists the pipeline `solo` (and `routes`), and a stand-in
/// `work up` answers `outcome` and records what it was asked to start.
async fn work_app(
    allow: bool,
    routes: Value,
    outcome: fn() -> Result<Value, crate::work_control::WorkUpError>,
    audit: Option<std::path::PathBuf>,
    devices: Option<Arc<Devices>>,
) -> (Router, Launched) {
    use crate::fleet::{FleetCommandResult, FleetOperation};
    let store = Arc::new(crate::fleet::FleetStore::new());
    let now = "2026-11-16T00:00:00Z";
    let host: crate::fleet::FleetHostSnapshot = serde_json::from_value(json!({
        "alias": "mini", "local": false, "ssh_target": "jiun@mini", "labels": {}, "annotations": {},
        "mode": "control", "state": "online",
        "remote": {
            "revision": 1, "observed_at": now, "sessions": [], "backends": [], "panes": [],
            "agents": [{
                "kind": "claude_code", "agent_session_id": "s1", "pane": "%3", "cwd": "/w/tend",
                "state": "idle", "started_at": now, "last_activity_at": now, "state_entered_at": now
            }]
        }
    }))
    .unwrap();
    store.upsert_host(host).await;
    let (runtime, mut commands) = crate::fleet::FleetRuntime::new(store);
    tokio::spawn(async move {
        while let Some(command) = commands.recv().await {
            let result = match command.operation {
                FleetOperation::WorkCommand { args, stdin } => {
                    assert_eq!(args, ["work", "options", "--json"]);
                    assert!(stdin.is_none());
                    let mut result = FleetCommandResult::accepted("options");
                    result.command_exit_code = Some(0);
                    result.command_stdout = Some(
                        json!({
                            "config_path": "/home/x/.config/tend/config.toml",
                            "pipelines": [{"name": "solo", "description": "one implementer",
                                           "agents": [{"prompt": "secret prompt"}]}],
                            "routes": routes,
                            "work_projects": ["/w/approved"],
                        })
                        .to_string(),
                    );
                    Ok(result)
                }
                other => Err(format!("a device route sent {other:?}")),
            };
            let _ = command.reply.send(result);
        }
    });
    let launched: Launched = Arc::default();
    let seen = launched.clone();
    let runner: super::WorkUpRunner = Arc::new(move |request| {
        seen.lock().unwrap().push(request);
        Box::pin(async move { outcome() })
    });
    let mut cfg = DashboardConfig::loopback_default();
    cfg.token = Some(TOKEN.to_owned());
    cfg.allow_work_start = allow;
    let mut state = AppState::new(
        Store::shared(),
        Arc::new(cfg),
        Arc::new(PaneCache::new(Duration::from_secs(60))),
        crate::session::PtySessionBackend::shared(),
    )
    .with_fleet(Some(runtime))
    .with_work_up(runner)
    .with_decision_audit(audit);
    if let Some(devices) = devices {
        state = state.with_devices(devices);
    }
    (router(state), launched)
}

#[allow(clippy::unnecessary_wraps)] // the runner's shape
fn started() -> Result<Value, crate::work_control::WorkUpError> {
    Ok(json!({"work": "x"}))
}

fn timed_out() -> Result<Value, crate::work_control::WorkUpError> {
    Err(crate::work_control::WorkUpError::Timeout)
}

fn start_body(key: &str) -> Value {
    json!({"idempotency_key": key, "host": "mini", "project": "/w/tend",
           "pipeline": "solo", "request": "fix the login timeout"})
}

const KEY: &str = "6f2b1b8e-3a5f-4f62-9a55-3c1f0c7b9d11";
const KEY2: &str = "0b7f6a1c-2d3e-4f5a-8b9c-0d1e2f3a4b5c";

#[tokio::test]
async fn work_options_list_only_what_a_phone_chooses_from() {
    let (app, _) = work_app(true, json!([]), started, None, None).await;
    let (token, _) = pair_with(&app, "phone", Some("operate"), Some("operate")).await;
    let (status, options) = call(
        &app,
        "GET",
        "/api/device/work-options?host=mini",
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{options}");
    assert_eq!(options["allow_work_start"], true);
    assert_eq!(options["projects"], json!(["/w/approved", "/w/tend"]));
    assert_eq!(options["pipelines"][0]["name"], "solo");
    assert_eq!(options["pipelines"][0]["agents"], 1);
    let text = options.to_string();
    assert!(
        !text.contains("config_path") && !text.contains("secret prompt"),
        "{text}"
    );
    let (_, me) = call(&app, "GET", "/api/device", Some(&token), None).await;
    assert_eq!(
        me["features"],
        json!([
            "decision_submission",
            "decision_submission_check",
            "home",
            "task_finish",
            "capture",
            "work",
            "fleet_events"
        ])
    );
}

#[tokio::test]
async fn a_device_starts_only_new_work_built_by_the_server() {
    let dir = tempfile::tempdir().unwrap();
    let audit = dir.path().join("decisions.jsonl");
    let (app, launched) = work_app(true, json!([]), started, Some(audit.clone()), None).await;
    let (token, device) = pair_with(&app, "phone", Some("operate"), Some("operate")).await;
    let (status, first) = call(
        &app,
        "POST",
        "/api/device/work",
        Some(&token),
        Some(start_body(KEY)),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{first}");
    assert_eq!(first["state"], "started");
    let work = first["work"].as_str().unwrap().to_owned();
    assert!(work.starts_with("phone-"), "{work}");
    {
        let sent = launched.lock().unwrap();
        assert_eq!(sent.len(), 1);
        let request = &sent[0];
        assert_eq!(request.work, work, "the server mints the id");
        assert!(request.new_only && request.no_ticket && !request.dry_run);
        assert_eq!(
            request.cwd.as_deref(),
            Some(std::path::Path::new("/w/tend"))
        );
        assert_eq!(request.pipeline.as_deref(), Some("solo"));
        assert_eq!(request.host.as_deref(), Some("mini"));
        assert_eq!(request.body.as_deref(), Some("fix the login timeout"));
        assert!(
            request.workspace.is_none() && request.skill.is_none() && request.context.is_none()
        );
        assert!(
            request.external.is_none()
                && request.queue_lease.is_none()
                && request.route_key.is_none()
        );
    }
    // A retry with the same key gets the same start, and nothing runs again.
    let (status, again) = call(
        &app,
        "POST",
        "/api/device/work",
        Some(&token),
        Some(start_body(KEY)),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(again["work"], work.as_str());
    assert_eq!(launched.lock().unwrap().len(), 1);
    // The same key for another request is refused.
    let mut other = start_body(KEY);
    other["request"] = json!("something else");
    let (status, _) = call(&app, "POST", "/api/device/work", Some(&token), Some(other)).await;
    assert_eq!(status, StatusCode::CONFLICT);
    // Intent before, result after, never the request text.
    let lines = std::fs::read_to_string(&audit).unwrap();
    let actions: Vec<String> = lines
        .lines()
        .map(|l| serde_json::from_str::<Value>(l).unwrap())
        .filter(|l| l["account"]["device"] == device.as_str())
        .map(|l| l["action"].as_str().unwrap_or("").to_owned())
        .collect();
    assert_eq!(actions, ["device_work_requested", "device_work_finished"]);
    assert!(!lines.contains("fix the login timeout"));
}

#[tokio::test]
async fn every_way_a_start_is_refused_runs_nothing() {
    let routes =
        json!([{"match": "^phone-", "cwd": "/elsewhere", "worktree": false, "prepare": false}]);
    for (allow, routes, body, expected) in [
        (
            false,
            json!([]),
            start_body(KEY),
            StatusCode::NOT_IMPLEMENTED,
        ),
        (
            true,
            json!([]),
            json!({"idempotency_key": KEY, "host": "mini", "project": "/w/other", "pipeline": "solo", "request": "x"}),
            StatusCode::BAD_REQUEST,
        ),
        (
            true,
            json!([]),
            json!({"idempotency_key": KEY, "host": "mini", "project": "/w/tend/../etc", "pipeline": "solo", "request": "x"}),
            StatusCode::BAD_REQUEST,
        ),
        (
            true,
            json!([]),
            json!({"idempotency_key": KEY, "host": "mini", "project": "/w/tend", "pipeline": "triad", "request": "x"}),
            StatusCode::BAD_REQUEST,
        ),
        (
            true,
            json!([]),
            json!({"idempotency_key": KEY, "host": "mini", "project": "/w/tend", "pipeline": "solo", "request": "x", "workspace": "w"}),
            StatusCode::BAD_REQUEST,
        ),
        (
            true,
            json!([]),
            json!({"idempotency_key": "not-a-uuid", "host": "mini", "project": "/w/tend", "pipeline": "solo", "request": "x"}),
            StatusCode::BAD_REQUEST,
        ),
        (
            true,
            json!([]),
            json!({"idempotency_key": KEY, "host": "mini", "project": "/w/tend", "pipeline": "solo", "request": "  "}),
            StatusCode::BAD_REQUEST,
        ),
        (
            true,
            json!([]),
            json!({"idempotency_key": KEY, "host": "nowhere", "project": "/w/tend", "pipeline": "solo", "request": "x"}),
            StatusCode::NOT_FOUND,
        ),
        (true, routes, start_body(KEY), StatusCode::CONFLICT),
    ] {
        let (app, launched) = work_app(allow, routes, started, None, None).await;
        let (token, _) = pair_with(&app, "phone", Some("operate"), Some("operate")).await;
        let (status, answer) = call(
            &app,
            "POST",
            "/api/device/work",
            Some(&token),
            Some(body.clone()),
        )
        .await;
        assert_eq!(status, expected, "{body} → {answer}");
        assert!(launched.lock().unwrap().is_empty(), "{body} ran");
    }
    // A decide device, and an operate device limited to deciding, may not.
    let (app, launched) = work_app(true, json!([]), started, None, None).await;
    let (decide, _) = pair_with(&app, "phone", None, None).await;
    let (status, _) = call(
        &app,
        "POST",
        "/api/device/work",
        Some(&decide),
        Some(start_body(KEY)),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (token, id) = pair_with(&app, "phone 2", Some("operate"), Some("operate")).await;
    call(
        &app,
        "POST",
        &format!("/api/devices/{id}/limit"),
        Some(TOKEN),
        None,
    )
    .await;
    let (status, _) = call(
        &app,
        "POST",
        "/api/device/work",
        Some(&token),
        Some(start_body(KEY)),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert!(launched.lock().unwrap().is_empty());
}

#[tokio::test]
async fn an_unwritable_audit_starts_nothing() {
    let dir = tempfile::tempdir().unwrap();
    // A directory where the audit file should be: the line cannot be written.
    let audit = dir.path().join("decisions.jsonl");
    std::fs::create_dir(&audit).unwrap();
    let (app, launched) = work_app(true, json!([]), started, Some(audit), None).await;
    let (token, _) = pair_with(&app, "phone", Some("operate"), Some("operate")).await;
    let (status, _) = call(
        &app,
        "POST",
        "/api/device/work",
        Some(&token),
        Some(start_body(KEY)),
    )
    .await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert!(launched.lock().unwrap().is_empty());
}

#[tokio::test]
async fn an_uncertain_start_is_never_dispatched_again() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("devices.sqlite3");
    let devices = Devices::open(Some(path.clone())).await.unwrap();
    let (app, launched) = work_app(true, json!([]), timed_out, None, Some(devices)).await;
    let (token, device) = pair_with(&app, "phone", Some("operate"), Some("operate")).await;
    let (_, first) = call(
        &app,
        "POST",
        "/api/device/work",
        Some(&token),
        Some(start_body(KEY)),
    )
    .await;
    assert_eq!(first["state"], "unknown", "a timeout may have started it");
    let (_, again) = call(
        &app,
        "POST",
        "/api/device/work",
        Some(&token),
        Some(start_body(KEY)),
    )
    .await;
    assert_eq!(again["state"], "unknown");
    assert_eq!(launched.lock().unwrap().len(), 1, "never dispatched twice");
    drop(app);

    // A start cut off while reserved (tendd stopped mid-dispatch) comes
    // back unknown after a restart, and is not dispatched either.
    let devices = Devices::open(Some(path.clone())).await.unwrap();
    let print = vec![1u8; 32];
    assert!(matches!(
        devices
            .reserve_start(&device, KEY2, &print, "phone-1116-aaaaaaaaaaaa")
            .unwrap(),
        super::Reservation::New(_)
    ));
    // Busy: one start per device in flight.
    assert!(matches!(
        devices
            .reserve_start(&device, "another", &print, "phone-1116-bbbbbbbbbbbb")
            .unwrap(),
        super::Reservation::Busy
    ));
    drop(devices);
    let reopened = Devices::open(Some(path)).await.unwrap();
    match reopened
        .reserve_start(&device, KEY2, &print, "phone-1116-cccccccccccc")
        .unwrap()
    {
        super::Reservation::Replay(start) => {
            assert_eq!(start.state, "unknown");
            assert_eq!(start.work, "phone-1116-aaaaaaaaaaaa");
        }
        other => panic!("expected the earlier start, got {other:?}"),
    }
}

fn failed_after_running() -> Result<Value, crate::work_control::WorkUpError> {
    Err(crate::work_control::WorkUpError::Failed(
        "second agent did not start".into(),
    ))
}

#[tokio::test]
async fn the_route_check_sees_the_id_that_is_launched() {
    // Matches about half of all minted ids: a check of one id and a launch
    // of another would let some matching launches through.
    let routes = json!([{"match": "[0-7]$", "cwd": "/elsewhere"}]);
    let (app, launched) = work_app(true, routes, started, None, None).await;
    let (token, _) = pair_with(&app, "phone", Some("operate"), Some("operate")).await;
    let pattern = regex::Regex::new("[0-7]$").unwrap();
    let mut refused = 0;
    for _ in 0..24 {
        let key = uuid::Uuid::new_v4().to_string();
        let (status, _) = call(
            &app,
            "POST",
            "/api/device/work",
            Some(&token),
            Some(start_body(&key)),
        )
        .await;
        if status == StatusCode::CONFLICT {
            refused += 1;
        }
    }
    let sent = launched.lock().unwrap();
    assert!(
        refused > 0 && !sent.is_empty(),
        "both outcomes should occur in 24 starts"
    );
    for request in sent.iter() {
        assert!(
            !pattern.is_match(&request.work),
            "{} launched past a route that matches it",
            request.work
        );
    }
}

#[tokio::test]
async fn an_unknown_start_survives_any_age_in_the_registry() {
    let devices = Devices::memory();
    let (app, launched) = work_app(true, json!([]), timed_out, None, Some(devices.clone())).await;
    let (token, _) = pair_with(&app, "phone", Some("operate"), Some("operate")).await;
    let (_, first) = call(
        &app,
        "POST",
        "/api/device/work",
        Some(&token),
        Some(start_body(KEY)),
    )
    .await;
    assert_eq!(first["state"], "unknown");
    devices.age_starts(400 * 24 * 3600);
    let (_, again) = call(
        &app,
        "POST",
        "/api/device/work",
        Some(&token),
        Some(start_body(KEY)),
    )
    .await;
    assert_eq!(again["state"], "unknown");
    assert_eq!(again["work"], first["work"]);
    assert_eq!(
        launched.lock().unwrap().len(),
        1,
        "an unknown start ran again"
    );
}

#[tokio::test]
async fn a_failure_after_launching_is_unknown_not_failed() {
    let (app, _) = work_app(true, json!([]), failed_after_running, None, None).await;
    let (token, _) = pair_with(&app, "phone", Some("operate"), Some("operate")).await;
    let (_, answer) = call(
        &app,
        "POST",
        "/api/device/work",
        Some(&token),
        Some(start_body(KEY)),
    )
    .await;
    assert_eq!(answer["state"], "unknown", "{answer}");
}

#[tokio::test]
async fn a_retry_gets_its_outcome_even_after_starting_is_turned_off() {
    let devices = Devices::memory();
    let (on, launched) = work_app(true, json!([]), started, None, Some(devices.clone())).await;
    let (token, _) = pair_with(&on, "phone", Some("operate"), Some("operate")).await;
    let (_, first) = call(
        &on,
        "POST",
        "/api/device/work",
        Some(&token),
        Some(start_body(KEY)),
    )
    .await;
    assert_eq!(first["state"], "started");
    let (off, _) = work_app(false, json!([]), started, None, Some(devices)).await;
    let (status, again) = call(
        &off,
        "POST",
        "/api/device/work",
        Some(&token),
        Some(start_body(KEY)),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{again}");
    assert_eq!(again["work"], first["work"]);
    // A new key, though, is refused with starting off.
    let (status, _) = call(
        &off,
        "POST",
        "/api/device/work",
        Some(&token),
        Some(start_body(KEY2)),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_IMPLEMENTED);
    assert_eq!(launched.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn later_from_decide_scope_reaches_the_linked_operator_and_other_devices() {
    let (reviews, _) = review_store().await;
    let app = router(state(Some(TOKEN)).with_reviews(reviews));
    let (decide, _) = pair(&app, "phone").await;
    let (operate, _) = pair_with(&app, "tablet", Some("operate"), Some("operate")).await;
    let (status, turn) = call(&app, "GET", "/api/decisions/turn", Some(&decide), None).await;
    assert_eq!(status, StatusCode::OK, "{turn}");
    assert!(turn.get("hosts").is_none() && turn["lanes"].get("running").is_none());
    assert_eq!(turn["counts"]["your_turn"], 1);
    let card = &turn["lanes"]["needs_you"]["groups"][0]["items"][0];
    let request = json!({
        "id": card["authority"], "revision": card["later_revision"], "choice": "until_change"
    });
    let (status, _) = call(
        &app,
        "POST",
        "/api/decisions/later",
        None,
        Some(request.clone()),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let (status, result) = call(
        &app,
        "POST",
        "/api/decisions/later",
        Some(&decide),
        Some(request),
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{result}");
    for (path, token) in [
        ("/api/home", TOKEN),
        ("/api/device/home", &operate),
        ("/api/decisions/turn", &decide),
    ] {
        let (status, board) = call(&app, "GET", path, Some(token), None).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(board["counts"]["your_turn"], 0, "{board}");
        assert_eq!(board["lanes"]["deferred"]["count"], 1, "{board}");
    }
}

#[tokio::test]
async fn an_operate_device_reads_homes_board_without_panes_and_a_deciding_one_does_not() {
    let (runtime, _asked) = fleet_with_an_agent().await;
    let app = router(state(Some(TOKEN)).with_fleet(Some(runtime)));
    let (operate, _) = pair_with(&app, "phone", Some("operate"), Some("operate")).await;
    let (decide, _) = pair(&app, "watch").await;
    let (status, _) = call(&app, "GET", "/api/device/home", Some(&decide), None).await;
    assert_eq!(
        status,
        StatusCode::FORBIDDEN,
        "a device that may only decide"
    );
    let (status, _) = call(&app, "GET", "/api/home", Some(&operate), None).await;
    assert_ne!(
        status,
        StatusCode::OK,
        "the operator route refuses every device"
    );
    let (status, board) = call(&app, "GET", "/api/device/home", Some(&operate), None).await;
    assert_eq!(status, StatusCode::OK, "{board}");
    assert!(board["lanes"]["running"].is_object(), "{board}");
    // No pane ids or sockets in the units' agent references (a decision
    // keeps the queue item's own `from_pane`, readable on the decision
    // routes too).
    for lane in ["needs_you", "running", "finished"] {
        for group in board["lanes"][lane]["groups"]
            .as_array()
            .into_iter()
            .flatten()
        {
            for item in group["items"]
                .as_array()
                .into_iter()
                .flatten()
                .filter(|i| i["kind"] == "unit")
            {
                let refs = json!([item["agents"], item["helpers"], item["focus"]]).to_string();
                assert!(
                    !refs.contains("\"pane\"") && !refs.contains("\"socket\""),
                    "{refs}"
                );
            }
        }
    }
    let units: Vec<&Value> = ["needs_you", "running", "finished"]
        .iter()
        .flat_map(|lane| {
            board["lanes"][lane]["groups"]
                .as_array()
                .into_iter()
                .flatten()
        })
        .flat_map(|group| group["items"].as_array().into_iter().flatten())
        .collect();
    assert!(!units.is_empty(), "{board}");
    for unit in units.iter().filter(|u| u["kind"] == "unit") {
        for agent in unit["agents"].as_array().unwrap() {
            assert!(
                agent["host"].is_string() && agent["session_id"].is_string(),
                "{agent}"
            );
        }
    }
}

#[test]
fn a_device_board_carries_stale_triage_for_units_and_decisions() {
    let triage = json!({"authority": "exact", "revision": "shown"});
    let board = json!({ "lanes": { "needs_you": { "groups": [{ "items": [
        { "type": "unit", "id": "unit", "stale": true, "triage": triage },
        { "type": "decision", "stale": true, "stale_close": true, "triage": triage,
          "entry": { "kind": "review", "id": "rv_1" } }
    ] }] } } });
    let projected = super::operate::device_board(&board, None);
    let items = &projected["lanes"]["needs_you"]["groups"][0]["items"];
    assert_eq!(items[0]["kind"], "unit");
    assert_eq!(items[0]["stale"], true);
    assert_eq!(items[1]["kind"], "review");
    assert_eq!(items[1]["stale"], true);
    assert_eq!(items[1]["stale_close"], true);
    assert_eq!(items[1]["triage"], triage);
}

#[test]
fn the_device_board_fixture_is_the_projection_of_the_board_fixture() {
    // apps/shared/Fixtures/home-board.json is a recorded GET /api/home;
    // device-home.json is what a device gets for it. UPDATE_FIXTURES=1
    // rewrites the second after a deliberate change.
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../apps/shared/Fixtures");
    let board: Value =
        serde_json::from_str(&std::fs::read_to_string(dir.join("home-board.json")).unwrap())
            .unwrap();
    let history: Value =
        serde_json::from_str(&std::fs::read_to_string(dir.join("decisions-history.json")).unwrap())
            .unwrap();
    let projected = super::operate::device_board(&board, Some(&history));
    let path = dir.join("device-home.json");
    if std::env::var_os("UPDATE_FIXTURES").is_some() {
        std::fs::write(
            &path,
            serde_json::to_string_pretty(&projected).unwrap() + "\n",
        )
        .unwrap();
    }
    let recorded: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    assert_eq!(projected, recorded);
}

#[test]
fn a_device_gets_decisions_unchanged_and_knows_when_history_is_partial() {
    let body = "x".repeat(20_000);
    let board = json!({"lanes": {"needs_you": {"count": 1, "groups": [{"project": null, "system": false, "items": [
        {"type": "decision", "host": "mba", "actionable": true, "entry": {"kind": "human_request", "request_id": "r", "body": body}},
    ]}]}}});
    let history = json!({"hosts": [{"alias": "mba", "local": true, "history": {"truncated": true, "items": [{"kind": "human_answer", "answer": "y".repeat(20_000)}]}}]});
    let device = super::operate::device_board(&board, Some(&history));
    let entry = &device["lanes"]["needs_you"]["groups"][0]["items"][0];
    assert_eq!(
        entry["body"].as_str().unwrap().len(),
        20_000,
        "the question the device decides is the queue's own"
    );
    assert_eq!(entry["host"], "mba");
    assert_eq!(device["decided"][0]["truncated"], true);
    assert_eq!(
        device["decided"][0]["items"][0]["answer"]
            .as_str()
            .unwrap()
            .len(),
        20_000
    );
}

#[test]
fn a_device_sees_the_backlog_without_its_ticket_and_with_bounded_text() {
    let board = json!({"backlog": [
        {"workspace": "tend", "work": "next", "title": "Next", "line": "z".repeat(20_000),
         "priority": 2, "pipeline": "solo", "external": "TICKET-1", "project": "tend"},
        "not a record",
    ]});
    let device = super::operate::device_board(&board, None);
    let backlog = device["backlog"].as_array().unwrap();
    assert_eq!(backlog.len(), 1, "{device}");
    let record = &backlog[0];
    assert_eq!(record["work"], "next");
    assert_eq!(record["priority"], 2);
    assert_eq!(record["project"], "tend");
    assert!(record.get("external").is_none(), "{record}");
    assert!(record["line"].as_str().unwrap().len() < 20_000);
    assert_eq!(
        super::operate::device_board(&json!({}), None)["backlog"],
        json!([])
    );
}

#[test]
fn what_review_shows_never_reaches_a_device() {
    // `review` (what was asked, what came back) is operator-only: the
    // device projection whitelists unit fields and leaves it out.
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../apps/shared/Fixtures");
    let mut board: Value =
        serde_json::from_str(&std::fs::read_to_string(dir.join("home-board.json")).unwrap())
            .unwrap();
    let mut planted = 0;
    for group in board["lanes"]["finished"]["groups"].as_array_mut().unwrap() {
        for item in group["items"].as_array_mut().unwrap() {
            item["review"] = serde_json::json!({"asked": "SENTINEL-ASKED", "result": "SENTINEL-RESULT", "result_truncated": false});
            planted += 1;
        }
    }
    assert!(planted > 0);
    let projected = super::operate::device_board(&board, None).to_string();
    assert!(!projected.contains("SENTINEL"), "{projected}");
}

/// A mailbox with one answered question and one item tend closed itself.
async fn mailbox_with_a_closure() -> Arc<crate::collaboration::CollaborationStore> {
    use crate::collaboration::system_asks::{
        SystemAskCloseReason, SystemAskCloser, SystemAskClosure, SystemAskState,
    };
    use crate::collaboration::{
        CollaborationOptions, CollaborationStore, HumanAction, NewRequest, Participant,
        RequestKind, RequestStatus,
    };
    let mailbox = CollaborationStore::in_memory(CollaborationOptions::default());
    let sender: Participant = serde_json::from_value(json!({
        "agent_kind":"codex", "agent_session_id":"a", "pane":"%1",
        "room":{"host":"tmux","socket":"default","window_id":"@1"},
        "state":"idle", "launch_purpose":"worker"
    }))
    .unwrap();
    let console = Participant::console(sender.room.clone());
    let question = mailbox
        .create(
            sender,
            console.clone(),
            NewRequest {
                body: "Merge?".into(),
                kind: RequestKind::Question,
                human_action: Some(HumanAction::Choice),
                ..NewRequest::default()
            },
        )
        .await
        .unwrap();
    mailbox
        .reply(
            &console,
            &question.id,
            RequestStatus::Completed,
            "merge".into(),
            vec![],
        )
        .await
        .unwrap();
    let mut closed = question.clone();
    closed.id = "req_wake_closed".into();
    closed.parent_request_id = Some(question.id.clone());
    closed.from.agent_session_id = "tend:reply-wake".into();
    closed.from.pane = "tend-reply-wake".into();
    closed.from.agent_kind = crate::AgentKind::Task;
    closed.human_action = Some(HumanAction::Information);
    closed.provenance = None;
    closed.reply = None;
    closed.status = RequestStatus::Cancelled;
    closed.system_ask = Some(SystemAskState {
        subject_session: "a".into(),
        covers: Vec::new(),
        start: None,
        external: false,
        closed: Some(SystemAskClosure {
            reason: SystemAskCloseReason::Stale,
            at: time::OffsetDateTime::now_utc(),
            by: SystemAskCloser::Daemon,
            into: None,
            subject_gone: None,
        }),
    });
    mailbox.put_rows_for_test(&[closed]).await;
    mailbox
}

/// tend's closures are in the history only for a page that asks; a device,
/// and its Home board, keep the history they decode today.
#[tokio::test]
async fn the_http_history_lists_closures_only_when_asked() {
    let mailbox = mailbox_with_a_closure().await;
    let app = router(state(Some(TOKEN)).with_collaboration(mailbox));
    let kinds = |body: &Value| -> Vec<String> {
        body["hosts"][0]["history"]["items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|item| item["kind"].as_str().unwrap().to_owned())
            .collect()
    };
    let (status, plain) = call(&app, "GET", "/api/decisions/history", Some(TOKEN), None).await;
    assert_eq!(status, StatusCode::OK, "{plain}");
    assert_eq!(kinds(&plain), vec!["human_answer"]);
    let (status, with) = call(
        &app,
        "GET",
        "/api/decisions/history?closures=true",
        Some(TOKEN),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{with}");
    let mut got = kinds(&with);
    got.sort();
    assert_eq!(got, vec!["closed_by_tend", "human_answer"]);
    let closure = with["hosts"][0]["history"]["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["kind"] == "closed_by_tend")
        .unwrap();
    assert_eq!(closure["reason"], "stale");
    assert_eq!(closure["closed_by"], "daemon");

    let (decide, _) = pair(&app, "watch").await;
    let (status, device) = call(&app, "GET", "/api/decisions/history", Some(&decide), None).await;
    assert_eq!(status, StatusCode::OK, "{device}");
    assert_eq!(kinds(&device), vec!["human_answer"]);
    let (operate, _) = pair_with(&app, "phone", Some("operate"), Some("operate")).await;
    let (status, board) = call(&app, "GET", "/api/device/home", Some(&operate), None).await;
    assert_eq!(status, StatusCode::OK, "{board}");
    assert!(
        !board.to_string().contains("closed_by_tend"),
        "the device board keeps the plain history: {board}"
    );
}

#[tokio::test]
async fn review_evidence_respects_decision_scope_and_accepts_only_the_review_locator() {
    let (reviews, id) = review_store().await;
    let dir = tempfile::tempdir().unwrap();
    let audit = dir.path().join("decisions.jsonl");
    let app = router(
        state(Some(TOKEN))
            .with_reviews(reviews)
            .with_decision_audit(Some(audit.clone())),
    );
    let (decide, device) = pair(&app, "decision phone").await;
    let (operate, _) = pair_with(&app, "operator phone", Some("operate"), Some("operate")).await;
    let uri = format!("/api/decisions/reviews/{id}/evidence");

    for bearer in [None, Some("wrong")] {
        assert_eq!(
            call(&app, "GET", &uri, bearer, None).await.0,
            StatusCode::UNAUTHORIZED
        );
    }
    for bearer in [TOKEN, &decide, &operate] {
        let (status, body) = call(&app, "GET", &uri, Some(bearer), None).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["review_id"], id);
        assert_eq!(body["reason"], "no_checkout_record");
    }
    let audit = std::fs::read_to_string(audit).unwrap();
    assert!(audit
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .any(|line| {
            line["action"] == "review_evidence_diff"
                && line["id"] == id
                && line["account"]["device"] == device
                && line["outcome"] == "no_checkout_record"
        }));

    for query in ["path=%2Ftmp", "revision=main", "host=local&host=rtzr"] {
        let uri = format!("{uri}?{query}");
        let (status, _) = call(&app, "GET", &uri, Some(&decide), None).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
    }

    let revocation = format!("/api/devices/{device}/remove");
    assert!(call(&app, "POST", &revocation, Some(TOKEN), None)
        .await
        .0
        .is_success());
    assert_eq!(
        call(&app, "GET", &uri, Some(&decide), None).await.0,
        StatusCode::UNAUTHORIZED
    );
}

/// The task form lists twelve folders. The rest were neither listed nor
/// accepted, so a task could not start there at all. A paired device still
/// cannot start in a folder its Fleet view hides, even by its exact path.
#[tokio::test]
#[allow(clippy::too_many_lines)] // One host's folders, for the operator and a phone.
async fn a_task_can_start_in_a_folder_past_the_first_twelve() {
    use crate::dashboard::{TaskAgent, TaskAgents, TaskLauncher};

    let directory = tempfile::tempdir().unwrap();
    let root = directory.path().canonicalize().unwrap();
    let mut folders: Vec<_> = (0..14).map(|n| root.join(format!("site-{n:02}"))).collect();
    folders.push(root.join("kestrel-xreq_0123456789abcdef_8_x"));
    for folder in &folders {
        std::fs::create_dir(folder).unwrap();
    }
    let store = Arc::new(crate::fleet::FleetStore::new());
    store
        .upsert_host(
            serde_json::from_value(json!({
                "alias": "mini", "local": true, "ssh_target": "", "labels": {}, "annotations": {},
                "mode": "control", "state": "online",
            }))
            .unwrap(),
        )
        .await;
    let (runtime, _commands) = crate::fleet::FleetRuntime::new(store);
    let mut state = state(Some(TOKEN))
        .with_fleet(Some(runtime))
        .with_devices(Devices::memory());
    let cfg = Arc::make_mut(&mut state.config);
    cfg.allow_work_start = true;
    cfg.work_projects.clone_from(&folders);
    state.task_launcher = Some(TaskLauncher {
        agents: Arc::new(|| TaskAgents {
            agents: vec![TaskAgent {
                id: "claude".into(),
                label: "Claude".into(),
            }],
            default_agent: None,
        }),
        mint_id: |_| "TASK-CHECK-12345678".into(),
        run: Arc::new(|task, _| Box::pin(async move { Ok(json!({"source": task.project})) })),
    });
    let app = router(state);
    let options = |query: &str| {
        let (app, path) = (
            app.clone(),
            format!("/api/work-control/task-options{query}"),
        );
        async move { call(&app, "GET", &path, Some(TOKEN), None).await }
    };

    let (status, first) = options("").await;
    assert_eq!(status, StatusCode::OK, "{first}");
    assert_eq!(first["projects"], json!(folders[..12]));
    assert_eq!(first["projects_truncated"], true);
    assert_eq!(first["projects_total"], 15);
    assert!(first.get("projects_matched").is_none(), "{first}");

    let last = &folders[13];
    let (_, found) = options("?q=%20SITE-13%20").await;
    assert_eq!(found["projects"], json!([last]), "{found}");
    assert_eq!(found["projects_truncated"], false);
    assert_eq!(found["projects_matched"], 1);
    assert_eq!(found["agents"][0]["id"], "claude");
    let (_, many) = options("?q=site").await;
    assert_eq!(many["projects"].as_array().unwrap().len(), 12);
    assert_eq!(many["projects_matched"], 14);
    let (_, none) = options("?q=absent").await;
    assert_eq!(none["projects"], json!([]));
    for bad in [
        format!("?q={}", "k".repeat(201)),
        "?q=a%07b".into(),
        "?host=mini".into(),
    ] {
        assert_eq!(options(&bad).await.0, StatusCode::BAD_REQUEST, "{bad}");
    }

    let preview = |project: Value| {
        let app = app.clone();
        let task = json!({"project": project, "request": "check", "agent": "claude"});
        async move {
            let path = "/api/work-control/task-preview";
            call(&app, "POST", path, Some(TOKEN), Some(task)).await
        }
    };
    let (status, info) = preview(json!(last)).await;
    assert_eq!(status, StatusCode::OK, "{info}");
    assert_eq!(info["source"], json!(last));
    let (status, _) = preview(json!(root.join("site-99"))).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    let hidden = &folders[14];
    let (status, info) = preview(json!(hidden)).await;
    assert_eq!(status, StatusCode::OK, "the operator sees it: {info}");
    let (operate, _) = pair_with(&app, "phone", Some("operate"), Some("operate")).await;
    for (folder, expected) in [(hidden, StatusCode::BAD_REQUEST), (last, StatusCode::OK)] {
        let task = json!({
            "project": folder, "request": "check", "agent": "claude",
            "expect_head": "abc", "worktree": false,
        });
        let start = json!({"idempotency_key": KEY, "task": task.clone()});
        for (path, body) in [("task-preview", task), ("task-start", start)] {
            let path = format!("/api/device/{path}");
            let (status, answer) = call(&app, "POST", &path, Some(&operate), Some(body)).await;
            assert_eq!(status, expected, "{path} {folder:?}: {answer}");
        }
    }
}

#[tokio::test]
#[allow(clippy::too_many_lines)] // One task, its failed attempts, and its durable receipt.
async fn single_agent_task_start_keeps_scope_project_and_retry_boundaries() {
    use crate::dashboard::{TaskAgent, TaskAgents, TaskLauncher, TaskReceipt, TaskRunError};
    use std::sync::atomic::{AtomicUsize, Ordering};

    let directory = tempfile::tempdir().unwrap();
    let database = directory.path().join("devices.sqlite3");
    let devices = Devices::open(Some(database.clone())).await.unwrap();
    let store = Arc::new(crate::fleet::FleetStore::new());
    let now = "2026-11-16T00:00:00Z";
    store
        .upsert_host(
            serde_json::from_value(json!({
                "alias": "mini", "local": true, "ssh_target": "", "labels": {}, "annotations": {},
                "mode": "control", "state": "online",
                "remote": {
                    "revision": 1, "observed_at": now, "sessions": [], "backends": [], "panes": [],
                    "agents": []
                }
            }))
            .unwrap(),
        )
        .await;
    let (runtime, _commands) = crate::fleet::FleetRuntime::new(store);
    let launches = Arc::new(AtomicUsize::new(0));
    let seen = launches.clone();
    let mut state = state(Some(TOKEN))
        .with_fleet(Some(runtime))
        .with_devices(devices);
    let project = directory.path().canonicalize().unwrap();
    let cfg = Arc::make_mut(&mut state.config);
    cfg.allow_work_start = true;
    cfg.work_projects = vec![
        project.clone(),
        directory.path().join("missing"),
        "relative".into(),
    ];
    let expected_project = project.clone();
    state.task_launcher = Some(TaskLauncher {
        agents: Arc::new(|| TaskAgents {
            agents: vec![TaskAgent {
                id: "claude".into(),
                label: "Claude".into(),
            }],
            default_agent: Some("claude".into()),
        }),
        mint_id: |_| "TASK-CHECK-12345678".into(),
        run: Arc::new(move |task, work| {
            let attempt = seen.fetch_add(1, Ordering::Relaxed);
            let expected_project = expected_project.clone();
            Box::pin(async move {
                assert_eq!(std::path::Path::new(&task.project), expected_project);
                assert_eq!(task.expect_head.as_deref(), Some("abc"));
                assert_eq!(work.as_deref(), Some("TASK-CHECK-12345678"));
                if attempt == 0 {
                    return Err(TaskRunError {
                        message: "launch stopped after saving".into(),
                        saved: Some(TaskReceipt {
                            workspace_id: "tend".into(),
                            needs_you: false,
                        }),
                    });
                }
                if attempt == 1 {
                    return Err(TaskRunError::refused("checkout changed".into()));
                }
                Ok(json!({"identity": {"work_id": work, "workspace_id": "tend"}}))
            })
        }),
    });
    let app = router(state);
    let (operate, _) = pair_with(&app, "phone", Some("operate"), Some("operate")).await;
    let (decide, _) = pair_with(&app, "decide", Some("decide"), Some("decide")).await;
    let body = json!({"idempotency_key": KEY, "task": {
        "host": "mini", "project": project, "request": "check", "agent": "claude",
        "expect_head": "abc", "worktree": false,
    }});
    let (status, options) = call(
        &app,
        "GET",
        "/api/work-control/task-options",
        Some(TOKEN),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(options["projects"], json!([project]));
    let start = "/api/device/task-start";
    for (path, token) in [
        (start, decide.as_str()),
        ("/api/work-control/task-start", operate.as_str()),
    ] {
        let (status, _) = call(&app, "POST", path, Some(token), Some(body.clone())).await;
        assert!(
            matches!(status, StatusCode::FORBIDDEN | StatusCode::UNAUTHORIZED),
            "{status}"
        );
    }
    let mut unlisted = body.clone();
    unlisted["task"]["project"] = json!("/unlisted");
    let (status, _) = call(&app, "POST", start, Some(&operate), Some(unlisted)).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(launches.load(Ordering::Relaxed), 0);

    let (status, failed) = call(&app, "POST", start, Some(&operate), Some(body.clone())).await;
    assert_eq!(status, StatusCode::OK, "{failed}");
    assert_eq!(failed["state"], "launch_failed");
    assert_eq!(failed["work"], "TASK-CHECK-12345678");
    assert_eq!(failed["task"]["workspace_id"], "tend");
    let (_, replayed) = call(&app, "POST", start, Some(&operate), Some(body.clone())).await;
    assert_eq!(replayed, failed);
    assert_eq!(launches.load(Ordering::Relaxed), 1);
    let mut retry = body.clone();
    retry["retry"] = json!(true);
    let (_, refreshed) = call(&app, "POST", start, Some(&operate), Some(retry.clone())).await;
    assert_eq!(refreshed["state"], "launch_failed");
    assert_eq!(refreshed["work"], failed["work"]);
    assert_eq!(refreshed["task"], failed["task"]);
    assert_eq!(refreshed["detail"], "checkout changed");
    let (status, started) = call(&app, "POST", start, Some(&operate), Some(retry)).await;
    assert_eq!(status, StatusCode::OK, "{started}");
    assert_eq!(started["state"], "started");
    assert_eq!(started["work"], failed["work"]);
    assert_eq!(started["task"], failed["task"]);
    let mut changed = body;
    changed["task"]["worktree"] = json!(true);
    let (status, _) = call(&app, "POST", start, Some(&operate), Some(changed)).await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(launches.load(Ordering::Relaxed), 3);

    drop(app);
    let devices = Devices::open(Some(database)).await.unwrap();
    let auth = devices
        .authenticate(Some(&format!("Bearer {operate}")))
        .unwrap();
    let stored = devices.find_start(&auth.id, KEY).unwrap();
    assert_eq!(stored.state, "started");
    assert_eq!(stored.task_receipt.unwrap().workspace_id, "tend");
}

#[tokio::test]
#[allow(clippy::too_many_lines)] // one route table, every finish action
async fn create_pr_and_clean_up_need_operate_on_a_phone_and_the_token_on_the_web() {
    use crate::task_control::FinishAction;
    let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
    let log = seen.clone();
    let runner: crate::dashboard::task_finish::FinishRunner =
        Arc::new(move |action, identity, token| {
            log.lock().unwrap().push((action, identity, token.clone()));
            Box::pin(async move {
                match (action, token.as_deref()) {
                    (FinishAction::PrPreview, _) => Ok(json!({"enabled": true, "token": "00ff"})),
                    (FinishAction::Pr, Some("00ff")) => {
                        Ok(json!({"url": "https://github.com/me/app/pull/1", "created": true}))
                    }
                    (FinishAction::Commit, Some("c0ff")) => {
                        Ok(json!({"commit": "abc", "branch": "task/x", "files": 2}))
                    }
                    _ => Err("The task changed since you looked; check again.".to_owned()),
                }
            })
        });
    let app = router(state(Some(TOKEN)).with_task_finish(runner));
    let path = "/api/device/tasks/app/TASK-1/pr";
    let (decide, _) = pair(&app, "watch").await;
    let (status, _) = call(
        &app,
        "POST",
        path,
        Some(&decide),
        Some(json!({"dry_run": true, "host": "remote-builder"})),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "deciding is not enough");
    assert!(seen.lock().unwrap().is_empty());
    let (operate, _) = pair_with(&app, "phone", Some("operate"), Some("operate")).await;
    let (status, preview) = call(
        &app,
        "POST",
        path,
        Some(&operate),
        Some(json!({"dry_run": true})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{preview}");
    assert_eq!(preview["token"], "00ff");
    let (status, made) = call(
        &app,
        "POST",
        path,
        Some(&operate),
        Some(json!({"token": "00ff"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{made}");
    assert_eq!(made["created"], true);
    // "Commit them" is its own action, operate-only too.
    let commit = "/api/device/tasks/app/TASK-1/commit";
    let (status, _) = call(
        &app,
        "POST",
        commit,
        Some(&decide),
        Some(json!({"token": "c0ff"})),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, committed) = call(
        &app,
        "POST",
        commit,
        Some(&operate),
        Some(json!({"token": "c0ff"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{committed}");
    assert_eq!(committed["files"], 2);
    // A stale token is a conflict; the web needs the operator's token.
    let (status, _) = call(
        &app,
        "POST",
        "/api/tasks/app/TASK-1/cleanup",
        Some(TOKEN),
        Some(json!({"token": "beef"})),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
    let (status, _) = call(
        &app,
        "POST",
        "/api/tasks/app/TASK-1/cleanup",
        None,
        Some(json!({"dry_run": true})),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let seen = seen.lock().unwrap();
    assert_eq!(
        seen.iter().map(|(action, ..)| *action).collect::<Vec<_>>(),
        [
            FinishAction::PrPreview,
            FinishAction::Pr,
            FinishAction::Commit,
            FinishAction::Cleanup
        ]
    );
    assert_eq!(seen[1].1, crate::work::WorkIdentity::new("app", "TASK-1"));
}

#[tokio::test]
async fn accepting_a_tasks_result_on_a_phone_closes_the_task_and_says_so() {
    use crate::work::{WorkEdit, WorkIdentity, WorkStage};
    let reviews = ReviewStore::in_memory();
    let item = reviews
        .create(NewReview {
            target: ReviewTarget::Work {
                workspace: "app".into(),
                work: "TASK-1".into(),
                alias: None,
                pipeline_generation: None,
            },
            summary: "fixed the login".into(),
            anchor: None,
            idempotency_key: None,
            requested_by: ReviewActor {
                kind: ActorKind::Agent,
                label: None,
            },
            decision: None,
        })
        .await
        .unwrap();
    let works: crate::dashboard::work_store::SharedWorkStore = Arc::new(tokio::sync::Mutex::new(
        crate::dashboard::work_store::WorkStore::memory(),
    ));
    let identity = WorkIdentity::new("app", "TASK-1");
    works
        .lock()
        .await
        .edit(
            identity.clone(),
            WorkEdit {
                title: Some("Fix the login".into()),
                stage: Some(WorkStage::Review),
                ..WorkEdit::default()
            },
        )
        .await
        .unwrap();
    let app = router(
        state(Some(TOKEN))
            .with_reviews(reviews)
            .with_work_store_path(None, Some(works.clone())),
    );
    let (token, _) = pair(&app, "phone").await;
    let (status, decided) = call(
        &app,
        "POST",
        &format!("/api/decisions/reviews/{}", item.id),
        Some(&token),
        Some(json!({"disposition": "accepted"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{decided}");
    assert_eq!(decided["review"]["work_close"]["state"], "done");
    assert_eq!(
        works.lock().await.get(&identity).unwrap().metadata.stage,
        WorkStage::Done
    );
}

#[test]
fn the_hosts_summary_names_hosts_and_counts_agents_only() {
    let snapshot = json!({
        "generated_at": "2026-12-06T00:00:00Z",
        "hosts": [{
            "alias": "mini", "local": false, "mode": "control", "state": "reachable",
            "tend_version": "0.10.54", "ssh_target": "june@mini", "labels": {"a": "b"},
            "remote": {"agents": [
                {"agent_session_id": "s1", "state": "busy", "cwd": "/secret/path", "last_prompt": "PROMPT"},
                {"agent_session_id": "s2", "state": "busy"},
                {"agent_session_id": "s3", "state": "idle"}
            ], "panes": [{"pane_id": "%1"}]}
        }]
    });
    let summary = super::operate::summary(&snapshot);
    let text = summary.to_string();
    for hidden in ["s1", "/secret/path", "PROMPT", "june@mini", "%1", "labels"] {
        assert!(!text.contains(hidden), "{hidden} leaked: {text}");
    }
    let host = &summary["hosts"][0];
    assert_eq!(host["alias"], "mini");
    assert_eq!(host["state"], "reachable");
    assert_eq!(host["agent_count"], 3);
    assert_eq!(host["agents_by_state"], json!({"busy": 2, "idle": 1}));
}

#[tokio::test]
async fn every_scope_reaches_the_hosts_summary_route() {
    let app = router(state(Some(TOKEN)));
    let (token, _) = pair(&app, "phone").await;
    // No Fleet here: the route exists for a decide device and says so.
    let (status, body) = call(&app, "GET", "/api/device/hosts", Some(&token), None).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{body}");
    let (status, _) = call(&app, "GET", "/api/device/hosts", None, None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn a_read_client_survives_a_restart_and_marks_the_store_v3() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("devices.sqlite3");
    let devices = Devices::open(Some(path.clone())).await.unwrap();
    // A phone first: the store stays at version 2.
    let (phone_code, phone_user, _, _) = devices.request("phone", "ios", Scope::Decide).unwrap();
    devices
        .approve(&phone_user, token_by(), Scope::Decide)
        .unwrap();
    assert!(matches!(devices.poll(&phone_code), Poll::Issued(..)));
    let version = |path: &std::path::Path| -> i64 {
        rusqlite::Connection::open(path)
            .unwrap()
            .query_row("PRAGMA user_version", [], |row| row.get(0))
            .unwrap()
    };
    assert_eq!(version(&path), 2);
    let (code, user, _, _) = devices
        .request_for_client(
            "Agent · client.example",
            "mcp",
            Scope::Read,
            Some("abc123".into()),
        )
        .unwrap();
    devices.approve(&user, token_by(), Scope::Operate).unwrap();
    let Poll::Issued(device, token) = devices.poll(&code) else {
        panic!("issued");
    };
    assert_eq!(device.scope, Scope::Read, "never more than it asked");
    drop(devices);
    assert_eq!(version(&path), 3, "an older tendd refuses this store");
    let reopened = Devices::open(Some(path)).await.unwrap();
    let auth = reopened
        .authenticate(Some(&format!("Bearer {token}")))
        .unwrap();
    assert_eq!(auth.scope, Scope::Read);
    assert_eq!(auth.client.as_deref(), Some("abc123"));
    let listed = reopened.list();
    assert_eq!(listed.len(), 2);
    assert!(listed
        .iter()
        .any(|d| d.platform == "mcp" && d.client.as_deref() == Some("abc123")));
    assert!(listed
        .iter()
        .any(|d| d.platform == "ios" && d.client.is_none()));
}

#[test]
fn external_approval_is_refused_for_a_non_eligible_request() {
    // #1: external is only for a remote MCP authorization (one that carries a
    // client). Asked for a plain phone pairing it is refused outright, never
    // silently approved as a decide-capable device.
    let devices = Devices::memory();
    let (phone_code, phone_user, _, _) = devices.request("phone", "ios", Scope::Decide).unwrap();
    assert!(
        matches!(
            devices.approve_as(
                &phone_user,
                token_by(),
                Scope::Decide,
                Principal::External {
                    name: "intruder".into(),
                    kind: "agent".into(),
                },
            ),
            Approval::NotExternalEligible
        ),
        "a phone pairing is not external-eligible"
    );
    // Nothing was approved as a side effect: the phone still polls pending.
    assert!(matches!(devices.poll(&phone_code), Poll::Pending));
    // An eligible request (a remote MCP authorization) does approve as
    // external, and then polls as an external principal — never a device
    // token.
    let (mcp_code, mcp_user, _, _) = devices
        .request_for_client(
            "Agent · client.example",
            "mcp",
            Scope::Read,
            Some("abc".into()),
        )
        .unwrap();
    assert!(matches!(
        devices.approve_as(
            &mcp_user,
            token_by(),
            Scope::Read,
            Principal::External {
                name: "dots".into(),
                kind: "agent".into(),
            },
        ),
        Approval::Approved(_)
    ));
    assert!(matches!(devices.poll(&mcp_code), Poll::External { .. }));
}

#[test]
fn a_full_device_table_does_not_block_an_external_approval() {
    // The device-slot capacity gate applies only to device approvals. An
    // external approval mints no device and takes no slot, so a full device
    // table must not turn its poll into Poll::Full (which would tell the owner
    // to remove a paired device for a participant that needs none).
    let devices = Devices::memory();
    for i in 0..MAX_DEVICES {
        let code = approved(&devices, &format!("d{i}"));
        assert!(matches!(devices.poll(&code), Poll::Issued(..)));
    }
    assert_eq!(devices.list().len(), MAX_DEVICES);
    // A device approval now is full.
    let full = approved(&devices, "one-too-many");
    assert!(matches!(devices.poll(&full), Poll::Full));
    // But an external approval polls as external, not Full.
    let (ext_code, ext_user, _, _) = devices
        .request_for_client(
            "Agent · client.example",
            "mcp",
            Scope::Read,
            Some("abc".into()),
        )
        .unwrap();
    assert!(matches!(
        devices.approve_as(
            &ext_user,
            token_by(),
            Scope::Read,
            Principal::External {
                name: "dots".into(),
                kind: "agent".into(),
            },
        ),
        Approval::Approved(_)
    ));
    assert!(
        matches!(devices.poll(&ext_code), Poll::External { .. }),
        "a full device table must not block an external approval"
    );
}

fn state_with_config(edit: impl FnOnce(&mut DashboardConfig)) -> AppState {
    let mut cfg = DashboardConfig::loopback_default();
    cfg.token = Some(TOKEN.to_owned());
    edit(&mut cfg);
    AppState::new(
        Store::shared(),
        Arc::new(cfg),
        Arc::new(PaneCache::new(Duration::from_secs(60))),
        crate::session::PtySessionBackend::shared(),
    )
}

fn sharing_at(public_url: &str) -> crate::dashboard::sharing::SharingConfig {
    crate::dashboard::sharing::SharingConfig {
        public_url: public_url.into(),
        issuer_url: "https://issuer.example.com".into(),
        client_id: "tend".into(),
        client_secret_env: None,
        storage_path: None,
    }
}

#[tokio::test]
async fn the_device_list_tells_only_the_operator_about_remote_mcp() {
    // On: the exact /mcp URL.
    let app = router(state_with_config(|cfg| {
        cfg.remote_mcp_origin = Some("https://tend.example".into());
    }));
    let (status, listed) = call(&app, "GET", "/api/devices", Some(TOKEN), None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        listed["remote_mcp"],
        json!({"enabled": true, "url": "https://tend.example/mcp", "eligible": true})
    );
    // Nobody else reads it: no credential, or a paired device's token.
    let (status, body) = call(&app, "GET", "/api/devices", None, None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert!(body.get("remote_mcp").is_none());
    let (token, _) = pair_with(&app, "phone", Some("operate"), Some("operate")).await;
    let (status, body) = call(&app, "GET", "/api/devices", Some(&token), None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert!(body.get("remote_mcp").is_none());

    // Off, but an https public URL and a token: it could be turned on.
    let app = router(state_with_config(|cfg| {
        cfg.sharing = Some(sharing_at("https://share.example.com"));
    }));
    let (_, listed) = call(&app, "GET", "/api/devices", Some(TOKEN), None).await;
    assert_eq!(
        listed["remote_mcp"],
        json!({"enabled": false, "url": null, "eligible": true})
    );

    // Off and not eligible: loopback only, or a public URL without https.
    for app in [
        router(state(Some(TOKEN))),
        router(state_with_config(|cfg| {
            cfg.sharing = Some(sharing_at("http://share.example.com"));
        })),
    ] {
        let (_, listed) = call(&app, "GET", "/api/devices", Some(TOKEN), None).await;
        assert_eq!(
            listed["remote_mcp"],
            json!({"enabled": false, "url": null, "eligible": false})
        );
    }
}

/// `alias` as a host that classifies its own agents, each listing nothing to
/// omit: a device reads their free text (an answer, a notification), as
/// [`crate::fleet::public_remote_agents`] lets through.
async fn public_view(store: &crate::fleet::FleetStore, alias: &str) {
    store
        .mutate_host(alias, |host| {
            host.capabilities
                .push(crate::fleet::FLEET_AGENT_PUBLIC_VIEW_CAPABILITY.into());
            for agent in &mut host.remote.as_mut().unwrap().agents {
                agent.public_omit = Some(Vec::new());
            }
        })
        .await;
}

/// `GET /api/device/events` with `bearer`: the response, unread.
async fn open_events(app: &Router, bearer: Option<&str>) -> axum::response::Response {
    let mut request = Request::builder().uri("/api/device/events");
    if let Some(bearer) = bearer {
        request = request.header(header::AUTHORIZATION, format!("Bearer {bearer}"));
    }
    app.clone()
        .oneshot(request.body(Body::empty()).unwrap())
        .await
        .unwrap()
}

/// An SSE body read one frame (`…\n\n`) at a time.
struct Frames {
    body: axum::body::BodyDataStream,
    buffer: String,
}

impl Frames {
    fn new(response: axum::response::Response) -> Self {
        Self {
            body: response.into_body().into_data_stream(),
            buffer: String::new(),
        }
    }

    /// Reads frames until none comes within `quiet`; the stream ending
    /// meanwhile is a failure.
    async fn drain(&mut self, quiet: Duration) {
        loop {
            match self.next(quiet).await {
                Ok(Some(_)) => {}
                Ok(None) => panic!("the stream ended"),
                Err(()) => return,
            }
        }
    }

    /// The next frame; `Err(())` on timeout, `Ok(None)` when the body ended.
    async fn next(&mut self, within: Duration) -> Result<Option<String>, ()> {
        use futures::StreamExt as _;
        let deadline = tokio::time::Instant::now() + within;
        loop {
            if let Some(end) = self.buffer.find("\n\n") {
                let frame = self.buffer[..end].to_owned();
                self.buffer.drain(..end + 2);
                return Ok(Some(frame));
            }
            match tokio::time::timeout_at(deadline, self.body.next()).await {
                Err(_) => return Err(()),
                Ok(None) => return Ok(None),
                Ok(Some(chunk)) => self
                    .buffer
                    .push_str(std::str::from_utf8(&chunk.unwrap()).unwrap()),
            }
        }
    }
}

#[tokio::test]
async fn device_events_need_an_operate_device_and_a_fleet() {
    let (runtime, _) = fleet_with_an_agent().await;
    let app = router(state(Some(TOKEN)).with_fleet(Some(runtime)));
    assert_eq!(
        open_events(&app, None).await.status(),
        StatusCode::UNAUTHORIZED
    );
    // The operator's token is not a device token.
    assert_eq!(
        open_events(&app, Some(TOKEN)).await.status(),
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        open_events(&app, Some("tdv_forged")).await.status(),
        StatusCode::UNAUTHORIZED
    );
    let (decide, _) = pair_with(&app, "decider", None, None).await;
    assert_eq!(
        open_events(&app, Some(&decide)).await.status(),
        StatusCode::FORBIDDEN
    );
    let (token, _) = pair_with(&app, "phone", Some("operate"), Some("operate")).await;
    let response = open_events(&app, Some(&token)).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        response.headers()[header::CONTENT_TYPE],
        "text/event-stream"
    );
    assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
    let mut frames = Frames::new(response);
    let ready = frames.next(Duration::from_secs(1)).await.unwrap().unwrap();
    assert!(ready.contains("event: ready"), "{ready}");
    assert!(ready.contains("retry: 3000"), "{ready}");

    // No Fleet, no stream (as `/api/device/fleet` answers 503).
    let bare = router(state(Some(TOKEN)));
    let (token, _) = pair_with(&bare, "phone", Some("operate"), Some("operate")).await;
    assert_eq!(
        open_events(&bare, Some(&token)).await.status(),
        StatusCode::SERVICE_UNAVAILABLE
    );
}

#[tokio::test]
async fn device_events_signal_a_fleet_change_at_once_and_coalesce_bursts() {
    let (runtime, _) = fleet_with_an_agent().await;
    let store = runtime.store.clone();
    public_view(&store, "mini").await;
    let app = router(state(Some(TOKEN)).with_fleet(Some(runtime)));
    let (token, _) = pair_with(&app, "phone", Some("operate"), Some("operate")).await;
    let mut frames = Frames::new(open_events(&app, Some(&token)).await);
    let ready = frames.next(Duration::from_secs(1)).await.unwrap().unwrap();
    assert!(ready.contains("event: ready"), "{ready}");

    // A helper's reply lands in the Fleet: one signal, at once.
    let changed_at = std::time::Instant::now();
    store
        .mutate_host("mini", |host| {
            let agent = &mut host.remote.as_mut().unwrap().agents[0];
            agent.state = crate::event::AgentState::Idle;
        })
        .await;
    let first = frames.next(Duration::from_secs(1)).await.unwrap().unwrap();
    let latency = changed_at.elapsed();
    eprintln!("device events: Fleet change -> signal in {latency:?}");
    assert_eq!(first, "event: changed\ndata: 1");
    // Well inside the coalescing window: not held back by it.
    assert!(latency < Duration::from_millis(150), "{latency:?}");

    // A mailbox notice changes nothing the device reads: no signal.
    store.notify_mailbox("mini", 7).await;
    // A burst right after (an answer being written): folded into one
    // signal at the window's end.
    let burst_at = std::time::Instant::now();
    for i in 0..50 {
        store
            .mutate_host("mini", |host| {
                host.remote.as_mut().unwrap().agents[0].last_response = Some(format!("part {i}"));
            })
            .await;
    }
    let second = frames.next(Duration::from_secs(1)).await.unwrap().unwrap();
    let waited = burst_at.elapsed();
    assert_eq!(second, "event: changed\ndata: 2");
    assert!(
        waited >= Duration::from_millis(100) && waited < Duration::from_millis(800),
        "{waited:?}"
    );
    // Nothing else is owed: the next frame would be the heartbeat.
    assert!(frames.next(Duration::from_millis(500)).await.is_err());

    // A mailbox notice alone, after a quiet window, still sends nothing.
    store.notify_mailbox("mini", 8).await;
    assert!(frames.next(Duration::from_millis(400)).await.is_err());

    // Nor does a change the device's Fleet answer does not show: the
    // agent's row turns into an external participant's wake (a signal),
    // then only its moments move, which that answer hides.
    store
        .mutate_host("mini", |host| {
            let agent = &mut host.remote.as_mut().unwrap().agents[0];
            agent.last_prompt = Some(format!(
                "[tend:dispatch-secret-1] @muse{}an update on your assignment.\n\nMerged?",
                crate::collaboration::EXTERNAL_NOTICE_MARK
            ));
        })
        .await;
    let third = frames.next(Duration::from_secs(1)).await.unwrap().unwrap();
    assert_eq!(third, "event: changed\ndata: 3");
    store
        .mutate_host("mini", |host| {
            let agent = &mut host.remote.as_mut().unwrap().agents[0];
            agent.last_activity_at += time::Duration::minutes(5);
            agent.state_entered_at += time::Duration::minutes(5);
        })
        .await;
    assert!(frames.next(Duration::from_millis(500)).await.is_err());
}

#[tokio::test]
async fn device_events_stay_quiet_while_only_clocks_and_pings_move() {
    let (runtime, _) = fleet_with_an_agent().await;
    let store = runtime.store.clone();
    public_view(&store, "mini").await;
    let app = router(state(Some(TOKEN)).with_fleet(Some(runtime)));
    let (token, _) = pair_with(&app, "phone", Some("operate"), Some("operate")).await;
    let mut frames = Frames::new(open_events(&app, Some(&token)).await);
    let ready = frames.next(Duration::from_secs(1)).await.unwrap().unwrap();
    assert!(ready.contains("event: ready"), "{ready}");

    // What moves on its own in a busy Fleet: an agent's activity clock,
    // the host's last contact and relay latency, a pane the device never
    // reads. None of it is a signal.
    for i in 0..40i64 {
        store
            .mutate_host("mini", |host| {
                let at = time::OffsetDateTime::UNIX_EPOCH + time::Duration::seconds(1_000 + i);
                host.remote.as_mut().unwrap().agents[0].last_activity_at = at;
                host.last_seen_at = Some(at);
                host.latency_ms = Some(i.unsigned_abs());
            })
            .await;
    }
    assert!(frames.next(Duration::from_millis(500)).await.is_err());

    // An answer arriving is signalled once; the same answer upserted again
    // (a relay resending the host) is not.
    store
        .mutate_host("mini", |host| {
            host.remote.as_mut().unwrap().agents[0].last_response = Some("done".into());
        })
        .await;
    let first = frames.next(Duration::from_secs(1)).await.unwrap().unwrap();
    assert_eq!(first, "event: changed\ndata: 1");
    store
        .mutate_host("mini", |host| {
            host.remote.as_mut().unwrap().agents[0].last_response = Some("done".into());
        })
        .await;
    assert!(frames.next(Duration::from_millis(500)).await.is_err());

    // A state change and a question are real changes too.
    store
        .mutate_host("mini", |host| {
            host.remote.as_mut().unwrap().agents[0].state = crate::event::AgentState::Idle;
        })
        .await;
    let second = frames.next(Duration::from_secs(1)).await.unwrap().unwrap();
    assert_eq!(second, "event: changed\ndata: 2");
    store
        .mutate_host("mini", |host| {
            host.remote.as_mut().unwrap().agents[0].last_notification =
                Some("Claude is waiting for your input".into());
        })
        .await;
    let third = frames.next(Duration::from_secs(1)).await.unwrap().unwrap();
    assert_eq!(third, "event: changed\ndata: 3");
}

#[tokio::test]
async fn device_events_signal_a_new_host_and_a_host_gone() {
    let (runtime, _) = fleet_with_an_agent().await;
    let store = runtime.store.clone();
    let app = router(state(Some(TOKEN)).with_fleet(Some(runtime)));
    let (token, _) = pair_with(&app, "phone", Some("operate"), Some("operate")).await;
    let mut frames = Frames::new(open_events(&app, Some(&token)).await);
    frames.next(Duration::from_secs(1)).await.unwrap().unwrap();

    let mut other = store.host_snapshot("mini").await.unwrap();
    other.alias = "rtzr".into();
    store.upsert_host(other).await;
    let added = frames.next(Duration::from_secs(1)).await.unwrap().unwrap();
    assert_eq!(added, "event: changed\ndata: 1");
    // The same host sent again reads the same: nothing.
    let same = store.host_snapshot("rtzr").await.unwrap();
    store.upsert_host(same).await;
    assert!(frames.next(Duration::from_millis(500)).await.is_err());
}

#[tokio::test]
async fn device_events_signal_a_state_that_came_and_went_while_unread() {
    let (runtime, _) = fleet_with_an_agent().await;
    let store = runtime.store.clone();
    public_view(&store, "mini").await;
    let app = router(state(Some(TOKEN)).with_fleet(Some(runtime)));
    let (token, _) = pair_with(&app, "phone", Some("operate"), Some("operate")).await;
    let mut frames = Frames::new(open_events(&app, Some(&token)).await);
    frames.next(Duration::from_secs(1)).await.unwrap().unwrap();
    // The stream is not read meanwhile: a question comes and goes (a fetch
    // may have shown it), and the host ends as it began.
    let set = |question: Option<&str>| {
        let question = question.map(str::to_owned);
        move |host: &mut crate::fleet::FleetHostSnapshot| {
            host.remote.as_mut().unwrap().agents[0].last_notification = question;
        }
    };
    store.mutate_host("mini", set(Some("Merge now?"))).await;
    store.mutate_host("mini", set(None)).await;
    let signal = frames.next(Duration::from_secs(1)).await.unwrap().unwrap();
    // At least once (the reversal may land in the next window and be
    // signalled again).
    assert_eq!(signal, "event: changed\ndata: 1");
    frames.drain(Duration::from_millis(500)).await;
}

#[tokio::test]
async fn device_events_after_a_lag_signal_and_look_again() {
    let (runtime, _) = fleet_with_an_agent().await;
    let store = runtime.store.clone();
    public_view(&store, "mini").await;
    let mut other = store.host_snapshot("mini").await.unwrap();
    other.alias = "mbp".into();
    store.upsert_host(other).await;
    let app = router(state(Some(TOKEN)).with_fleet(Some(runtime)));
    let (token, _) = pair_with(&app, "phone", Some("operate"), Some("operate")).await;
    let mut frames = Frames::new(open_events(&app, Some(&token)).await);
    frames.next(Duration::from_secs(1)).await.unwrap().unwrap();
    // More updates than the broadcast keeps (512), unread: an answer on
    // mini falls out of it, and what is kept is only mbp's clocks. Only the
    // lag says something was missed (it signals), and only looking again
    // learns the answer.
    let tick = |i: i64| {
        move |host: &mut crate::fleet::FleetHostSnapshot| {
            host.remote.as_mut().unwrap().agents[0].last_activity_at =
                time::OffsetDateTime::UNIX_EPOCH + time::Duration::seconds(i);
        }
    };
    for i in 0..600i64 {
        store.mutate_host("mini", tick(i)).await;
    }
    store
        .mutate_host("mini", |host| {
            host.remote.as_mut().unwrap().agents[0].last_response = Some("late".into());
        })
        .await;
    for i in 600..1200i64 {
        store.mutate_host("mbp", tick(i)).await;
    }
    let signal = frames.next(Duration::from_secs(1)).await.unwrap().unwrap();
    assert!(signal.starts_with("event: changed"), "{signal}");
    frames.drain(Duration::from_millis(300)).await;
    // Looked again, answer included: the same answer sent again and the
    // clocks alone stay quiet afterwards.
    store
        .mutate_host("mini", |host| {
            host.remote.as_mut().unwrap().agents[0].last_response = Some("late".into());
            host.latency_ms = Some(1);
        })
        .await;
    assert!(frames.next(Duration::from_millis(500)).await.is_err());
}

#[tokio::test]
async fn device_digests_match_the_look_and_stop_with_the_last_stream() {
    let (runtime, _) = fleet_with_an_agent().await;
    let store = runtime.store.clone();
    // What the store sends with a change equals what a stream works out
    // from the host it reads.
    let host = store.host_snapshot("mini").await.unwrap();
    let agents = host.remote.as_ref().unwrap().agents.clone();
    let mut shell = host.clone();
    shell.remote = None;
    assert_eq!(
        super::events::device_digest(&shell, &agents),
        super::events::host_digest(Some(&host))
    );

    let app = router(state(Some(TOKEN)).with_fleet(Some(runtime)));
    let (token, _) = pair_with(&app, "phone", Some("operate"), Some("operate")).await;
    let mut updates = store.subscribe();
    let frames = Frames::new(open_events(&app, Some(&token)).await);
    store
        .mutate_host("mini", |host| host.latency_ms = Some(2))
        .await;
    let update = updates.recv().await.unwrap();
    assert_eq!(
        update.device_digest,
        Some(super::events::host_digest(Some(&host)))
    );
    // The last stream gone: no digest work for nobody.
    drop(frames);
    store
        .mutate_host("mini", |host| host.latency_ms = Some(3))
        .await;
    assert_eq!(updates.recv().await.unwrap().device_digest, None);
}

#[tokio::test]
async fn device_events_a_change_before_ready_is_in_the_first_fetch() {
    let (runtime, _) = fleet_with_an_agent().await;
    let store = runtime.store.clone();
    public_view(&store, "mini").await;
    let app = router(state(Some(TOKEN)).with_fleet(Some(runtime)));
    let (token, _) = pair_with(&app, "phone", Some("operate"), Some("operate")).await;
    // Subscribed when the response is made; the first frame (and its look
    // at the Fleet) only when the body is read.
    let response = open_events(&app, Some(&token)).await;
    store
        .mutate_host("mini", |host| {
            host.remote.as_mut().unwrap().agents[0].last_response = Some("early".into());
        })
        .await;
    let mut frames = Frames::new(response);
    let ready = frames.next(Duration::from_secs(1)).await.unwrap().unwrap();
    assert!(ready.contains("event: ready"), "{ready}");
    // The app fetches after `ready` and sees it: no second signal for it.
    assert!(frames.next(Duration::from_millis(500)).await.is_err());
}

/// How long a reader waits for its next frame: a short step while `done`
/// is unset, then whatever is left of one quiet second from when it is
/// first seen set; `None` once that second is over.
fn quiet_second(
    done: &std::sync::atomic::AtomicBool,
    until: &mut Option<std::time::Instant>,
) -> Option<Duration> {
    let now = std::time::Instant::now();
    if until.is_none() && done.load(std::sync::atomic::Ordering::SeqCst) {
        *until = Some(now + Duration::from_secs(1));
    }
    match until {
        None => Some(Duration::from_millis(100)),
        Some(until) => until
            .checked_duration_since(now)
            .filter(|left| !left.is_zero()),
    }
}

/// A busy synthetic Fleet (4 hosts, 200 agents) whose agents tick their
/// activity clocks nonstop, with three real changes in it: how many
/// signals a device gets, with the old rule (any host update) beside it.
#[tokio::test]
#[allow(clippy::too_many_lines)] // one measured scenario, read top to bottom
async fn device_events_in_a_busy_fleet_signal_only_real_changes() {
    let (runtime, _) = fleet_with_an_agent().await;
    let store = runtime.store.clone();
    // Every host below is cloned from this one: their answers are read.
    public_view(&store, "mini").await;
    let template = store.host_snapshot("mini").await.unwrap();
    let agent = template.remote.as_ref().unwrap().agents[0].clone();
    for (h, alias) in ["mini", "mbp", "rtzr", "local"].iter().enumerate() {
        let mut host = template.clone();
        host.alias = (*alias).into();
        let remote = host.remote.as_mut().unwrap();
        remote.agents = (0..50)
            .map(|i| {
                let mut agent = agent.clone();
                agent.session_id = format!("s-{h}-{i}");
                agent
            })
            .collect();
        store.upsert_host(host).await;
    }
    // What a fingerprint costs per update: one host of 50 agents, each
    // with a 2 KiB answer.
    store
        .mutate_host("mini", |host| {
            for agent in &mut host.remote.as_mut().unwrap().agents {
                agent.last_response = Some("x".repeat(2048));
            }
        })
        .await;
    let host = store.host_snapshot("mini").await.unwrap();
    let timed = std::time::Instant::now();
    for _ in 0..100 {
        std::hint::black_box(super::events::host_digest(Some(&host)));
    }
    eprintln!(
        "fingerprint of a 50-agent host: {:?} each",
        timed.elapsed() / 100
    );

    let app = router(state(Some(TOKEN)).with_fleet(Some(runtime)));
    let (token, _) = pair_with(&app, "phone", Some("operate"), Some("operate")).await;
    let mut frames = Frames::new(open_events(&app, Some(&token)).await);
    frames.next(Duration::from_secs(1)).await.unwrap().unwrap();
    // Three more streams (four is a device's most): a digest is worked out
    // once per change, whatever the number of listeners.
    let mut others = Vec::new();
    for _ in 0..3 {
        let mut other = Frames::new(open_events(&app, Some(&token)).await);
        other.next(Duration::from_secs(1)).await.unwrap().unwrap();
        others.push(other);
    }
    let timed = std::time::Instant::now();
    for _ in 0..20 {
        store
            .mutate_host("mbp", |host| host.latency_ms = Some(1))
            .await;
    }
    eprintln!(
        "a change to a 50-agent host with digests on: {:?} each (store side, once for all streams)",
        timed.elapsed() / 20
    );
    for other in &mut others {
        other.drain(Duration::from_millis(100)).await;
    }
    // Each read alongside, as an app would, until the churn is over and a
    // quiet second has passed.
    let done = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let others: Vec<_> = others
        .into_iter()
        .map(|mut other| {
            let done = done.clone();
            tokio::spawn(async move {
                let mut got = 0u32;
                let mut until = None;
                while let Some(wait) = quiet_second(&done, &mut until) {
                    match other.next(wait).await {
                        Ok(Some(frame)) => got += u32::from(frame.starts_with("event: changed")),
                        Ok(None) => panic!("the stream ended"),
                        Err(()) => {}
                    }
                }
                got
            })
        })
        .collect();

    // The old rule's count: every visible host update, coalesced the same.
    let mut updates = store.subscribe();
    let old_signals = Arc::new(std::sync::atomic::AtomicU32::new(0));
    let counted = old_signals.clone();
    let old = tokio::spawn(async move {
        let mut last: Option<tokio::time::Instant> = None;
        let mut pending: Option<tokio::time::Instant> = None;
        loop {
            let wait = pending.map(tokio::time::sleep_until);
            tokio::select! {
                () = async { wait.unwrap().await }, if pending.is_some() => {
                    counted.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    last = Some(tokio::time::Instant::now());
                    pending = None;
                }
                update = updates.recv() => match update {
                    Ok(update) if update.mailbox_revision.is_some() && !update.resync => {}
                    Ok(_) | Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {
                        if pending.is_none() {
                            pending = Some(super::events::due(last, tokio::time::Instant::now()));
                        }
                    }
                    Err(_) => return,
                },
            }
        }
    });

    // 6 s: every 50 ms one host's agents tick their clocks; at 1, 3 and
    // 5 s an agent answers.
    let churn = {
        let store = store.clone();
        let done = done.clone();
        tokio::spawn(async move {
            let hosts = ["mini", "mbp", "rtzr", "local"];
            let mut answered = Vec::new();
            for tick in 0..120i64 {
                let alias = hosts[usize::try_from(tick % 4).unwrap()];
                store
                    .mutate_host(alias, |host| {
                        let at = time::OffsetDateTime::UNIX_EPOCH
                            + time::Duration::milliseconds(tick * 50);
                        for agent in &mut host.remote.as_mut().unwrap().agents {
                            agent.last_activity_at = at;
                        }
                        host.last_seen_at = Some(at);
                    })
                    .await;
                if tick % 40 == 20 {
                    store
                        .mutate_host(alias, |host| {
                            host.remote.as_mut().unwrap().agents[7].last_response =
                                Some(format!("answer {tick}"));
                        })
                        .await;
                    answered.push(std::time::Instant::now());
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            done.store(true, std::sync::atomic::Ordering::SeqCst);
            answered
        })
    };
    let mut latencies = Vec::new();
    let mut new_signals = 0u32;
    let mut until = None;
    while let Some(wait) = quiet_second(&done, &mut until) {
        match frames.next(wait).await {
            Ok(Some(frame)) if frame.starts_with("event: changed") => {
                new_signals += 1;
                latencies.push(std::time::Instant::now());
            }
            Ok(None) => panic!("the stream ended"),
            Ok(Some(_)) | Err(()) => {}
        }
    }
    let answered = churn.await.unwrap();
    // From each answer's publication to its signal.
    let latencies: Vec<Duration> = latencies
        .iter()
        .zip(&answered)
        .map(|(signal, answer)| {
            assert!(signal >= answer, "a signal before its answer");
            signal.duration_since(*answer)
        })
        .collect();
    old.abort();
    for other in others {
        assert_eq!(other.await.unwrap(), 3, "every stream sees the same three");
    }
    let old_signals = old_signals.load(std::sync::atomic::Ordering::Relaxed);
    eprintln!(
        "busy fleet 200 agents, 6 s: new rule {new_signals} signals, each {latencies:?} after its answer; old rule {old_signals} signals"
    );
    assert_eq!(new_signals, 3, "{latencies:?}");
    assert_eq!(answered.len(), 3);
    // Each well inside a coalescing window or two.
    assert!(
        latencies
            .iter()
            .all(|latency| *latency < Duration::from_millis(600)),
        "{latencies:?}"
    );
}

#[tokio::test]
async fn device_events_end_when_the_device_loses_operate_or_is_removed() {
    let (runtime, _) = fleet_with_an_agent().await;
    let store = runtime.store.clone();
    let app = router(state(Some(TOKEN)).with_fleet(Some(runtime)));
    let (token, device) = pair_with(&app, "phone", Some("operate"), Some("operate")).await;
    let mut frames = Frames::new(open_events(&app, Some(&token)).await);
    frames.next(Duration::from_secs(1)).await.unwrap().unwrap();
    let (status, _) = call(
        &app,
        "POST",
        &format!("/api/devices/{device}/limit"),
        Some(TOKEN),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    store.mutate_host("mini", |_| {}).await;
    assert_eq!(
        frames.next(Duration::from_secs(1)).await,
        Ok(None),
        "a limited device gets no further signal"
    );

    let (token, device) = pair_with(&app, "tablet", Some("operate"), Some("operate")).await;
    let mut frames = Frames::new(open_events(&app, Some(&token)).await);
    frames.next(Duration::from_secs(1)).await.unwrap().unwrap();
    let (status, _) = call(
        &app,
        "POST",
        &format!("/api/devices/{device}/remove"),
        Some(TOKEN),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    store.mutate_host("mini", |_| {}).await;
    assert_eq!(frames.next(Duration::from_secs(1)).await, Ok(None));
}

#[tokio::test]
async fn device_events_are_bounded_per_device_and_free_their_slot_on_disconnect() {
    let (runtime, _) = fleet_with_an_agent().await;
    let state = state(Some(TOKEN)).with_fleet(Some(runtime));
    let devices = state.devices.clone();
    let app = router(state);
    let (token, _) = pair_with(&app, "phone", Some("operate"), Some("operate")).await;
    let mut open = Vec::new();
    for _ in 0..events::PER_DEVICE {
        let response = open_events(&app, Some(&token)).await;
        assert_eq!(response.status(), StatusCode::OK);
        open.push(response);
    }
    assert_eq!(
        open_events(&app, Some(&token)).await.status(),
        StatusCode::TOO_MANY_REQUESTS
    );
    // Another device has its own slots.
    let (other, _) = pair_with(&app, "tablet", Some("operate"), Some("operate")).await;
    let other = open_events(&app, Some(&other)).await;
    assert_eq!(other.status(), StatusCode::OK);
    assert_eq!(devices.streams.open(), events::PER_DEVICE + 1);
    // A client that goes away frees its slot.
    drop(open.pop());
    drop(other);
    assert_eq!(devices.streams.open(), events::PER_DEVICE - 1);
    assert_eq!(
        open_events(&app, Some(&token)).await.status(),
        StatusCode::OK
    );
}

// Live benches (ignored): a dashboard on 127.0.0.1 with a busy synthetic
// fleet, for Tend Chat to connect to. apps/tend-chat/PERFORMANCE.md tells
// how to run them.

/// 4 hosts of 50 agents each, named after projects.
async fn busy_fleet() -> crate::fleet::FleetRuntime {
    let (runtime, _) = fleet_with_an_agent().await;
    let store = runtime.store.clone();
    public_view(&store, "mini").await;
    let template = store.host_snapshot("mini").await.unwrap();
    let agent = template.remote.as_ref().unwrap().agents[0].clone();
    let projects = ["tend", "tend-chat", "haejo", "blog", "infra"];
    for (h, alias) in BENCH_HOSTS.iter().enumerate() {
        let mut host = template.clone();
        host.alias = (*alias).into();
        host.remote.as_mut().unwrap().agents = (0..50)
            .map(|i| {
                let mut agent = agent.clone();
                agent.session_id = format!("s-{h}-{i}");
                agent.cwd = Some(format!("/work/{}", projects[i % projects.len()]));
                agent.ai_title = Some(format!("{} {i}", projects[i % projects.len()]));
                agent
            })
            .collect();
        store.upsert_host(host).await;
    }
    runtime
}

const BENCH_HOSTS: [&str; 4] = ["mini", "mbp", "rtzr", "local"];

fn bench_env(name: &str) -> Option<u64> {
    std::env::var(name).ok().map(|value| value.parse().unwrap())
}

/// One host's agents tick their clocks: what a busy fleet does nonstop.
async fn bench_tick(store: &crate::fleet::FleetStore, tick: usize) {
    store
        .mutate_host(BENCH_HOSTS[tick % 4], |host| {
            let at = time::OffsetDateTime::now_utc();
            for agent in &mut host.remote.as_mut().unwrap().agents {
                agent.last_activity_at = at;
            }
            host.last_seen_at = Some(at);
        })
        .await;
}

/// Measures a client: serves on `BENCH_PORT` for `BENCH_SECONDS`, a clock
/// tick every 50 ms and an answer ("bench-answer-N") every `BENCH_EVERY`
/// s, the first `BENCH_PHASE_MS` ms later. Writes the device token to
/// `BENCH_DIR/token`, and each request and answer, with its time in ms, to
/// `BENCH_DIR/log`.
///
/// `BENCH_MIX=1` turns the answers in turn into the cases a plain answer
/// does not try, each logged as `answer <key>`:
/// - `N`: an answer, the helper idle after it (as without the mix);
/// - `N`, then `bN`: work, an answer 300 ms later and another answer from
///   the same helper 300 ms after it, both inside the app's minimum gap:
///   no snapshot holds `N`, only the chat journal (logged `cover N bN`);
/// - `s<ms>`: one helper's turn ending in the same words every time
///   ("bench-same"), keyed by its response time in ms: working, then the
///   answer a second later;
/// - `qN`: a question ("bench-question-N").
///
/// `BENCH_NO_JOURNAL=1` drops `chat_since` from fleet requests: a client
/// then reads snapshots only, as from a dashboard without the journal.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "live bench, run by hand"]
#[allow(clippy::too_many_lines)] // one loop playing every case in turn
async fn live_bench_serve() {
    use crate::event::AgentState;
    use std::io::Write as _;
    /// One change to a helper, logged as `answer <key>` when it carries one.
    enum Step {
        Work(String),
        Answer(String, String),
        Ask(String, String),
    }
    fn ms() -> u128 {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_millis()
    }
    let port = u16::try_from(bench_env("BENCH_PORT").unwrap()).unwrap();
    let seconds = bench_env("BENCH_SECONDS").unwrap();
    let every = bench_env("BENCH_EVERY").unwrap_or(15) * 1000;
    let phase = bench_env("BENCH_PHASE_MS").unwrap_or(0);
    let mix = bench_env("BENCH_MIX") == Some(1);
    let no_journal = bench_env("BENCH_NO_JOURNAL") == Some(1);
    let dir = std::path::PathBuf::from(std::env::var("BENCH_DIR").unwrap());
    let log = Arc::new(std::sync::Mutex::new(
        std::fs::File::create(dir.join("log")).unwrap(),
    ));
    let runtime = busy_fleet().await;
    let store = runtime.store.clone();
    let app = router(state(Some(TOKEN)).with_fleet(Some(runtime)));
    let (token, _) = pair_with(&app, "bench", Some("operate"), Some("operate")).await;
    // The port first: the token file is the script's sign the server is up.
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", port))
        .await
        .unwrap();
    std::fs::write(dir.join("token"), &token).unwrap();
    let logged = log.clone();
    let app = app.layer(axum::middleware::from_fn(
        move |mut request: axum::extract::Request, next: axum::middleware::Next| {
            if no_journal && request.uri().path() == "/api/device/fleet" {
                *request.uri_mut() = "/api/device/fleet".parse().unwrap();
            }
            let line = format!(
                "{} req {} {}\n",
                ms(),
                request.method(),
                request.uri().path()
            );
            logged.lock().unwrap().write_all(line.as_bytes()).unwrap();
            next.run(request)
        },
    ));
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let started = std::time::Instant::now();
    let elapsed = || u64::try_from(started.elapsed().as_millis()).unwrap();
    let write = |key: &str| {
        let line = format!("{} answer {key}\n", ms());
        log.lock().unwrap().write_all(line.as_bytes()).unwrap();
    };
    // Due steps, oldest first: (at ms, host, agent, step).
    let mut steps: std::collections::VecDeque<(u64, &str, usize, Step)> =
        std::collections::VecDeque::new();
    let (mut tick, mut answers, mut same) = (0usize, 0u64, 0u64);
    while started.elapsed() < Duration::from_secs(seconds) {
        bench_tick(&store, tick).await;
        if steps.is_empty() && elapsed() >= phase + every * (answers + 1) {
            answers += 1;
            let now = elapsed();
            let alias = BENCH_HOSTS[tick % 4];
            let index = usize::try_from(answers % 50).unwrap();
            let key = answers.to_string();
            let mut plan =
                |after: u64, alias, index, step| steps.push_back((now + after, alias, index, step));
            match if mix { answers % 4 } else { 0 } {
                1 => {
                    // The work fetches at once; both answers come inside
                    // the app's 1.5 s minimum gap, so the next snapshot
                    // holds only the second: the first is in the journal.
                    plan(0, alias, index, Step::Work(format!("bench-task-{answers}")));
                    plan(
                        300,
                        alias,
                        index,
                        Step::Answer(format!("bench-answer-{answers}"), key),
                    );
                    plan(
                        600,
                        alias,
                        index,
                        Step::Answer(format!("bench-answer-b{answers}"), format!("b{answers}")),
                    );
                }
                2 => {
                    // Always the same helper, the same words, a new turn.
                    same += 1;
                    plan(0, "mini", 49, Step::Work(format!("bench-turn-{same}")));
                    plan(
                        1000,
                        "mini",
                        49,
                        Step::Answer("bench-same".into(), "s".into()),
                    );
                }
                3 => plan(
                    0,
                    alias,
                    index,
                    Step::Ask(
                        format!("bench-question-{answers}: may I go on?"),
                        format!("q{answers}"),
                    ),
                ),
                _ => plan(
                    0,
                    alias,
                    index,
                    Step::Answer(format!("bench-answer-{answers}"), key),
                ),
            }
        }
        while steps.front().is_some_and(|(at, ..)| elapsed() >= *at) {
            let (_, alias, index, step) = steps.pop_front().unwrap();
            // Whole ms, so the app's message time names the same turn.
            let now = time::OffsetDateTime::now_utc();
            let now = now.replace_millisecond(now.millisecond()).unwrap();
            store
                .mutate_host(alias, |host| {
                    let agent = &mut host.remote.as_mut().unwrap().agents[index];
                    agent.state_entered_at = now;
                    match &step {
                        Step::Work(prompt) => {
                            agent.state = AgentState::Working;
                            agent.last_prompt = Some(prompt.clone());
                            agent.last_prompt_at = Some(now);
                        }
                        Step::Answer(text, _) => {
                            agent.state = AgentState::Idle;
                            agent.last_response = Some(text.clone());
                            agent.last_response_at = Some(now);
                        }
                        Step::Ask(text, _) => {
                            agent.state = AgentState::WaitingInput;
                            agent.last_notification = Some(text.clone());
                        }
                    }
                })
                .await;
            match &step {
                Step::Answer(_, key) if key == "s" => {
                    write(&format!("s{}", now.unix_timestamp_nanos() / 1_000_000));
                }
                Step::Answer(_, key) | Step::Ask(_, key) => write(key),
                Step::Work(_) => {}
            }
            if let Step::Answer(_, key) = &step {
                if let Some(covered) = key.strip_prefix('b') {
                    let line = format!("{} cover {covered} {key}\n", ms());
                    log.lock().unwrap().write_all(line.as_bytes()).unwrap();
                }
            }
        }
        tick += 1;
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    server.abort();
}

/// For a person to pair Tend Chat with by hand: serves on `DEV_PORT` for
/// `DEV_SECONDS`, approves each pairing request at once (operate), ticks
/// clocks every 50 ms, and every `DEV_EVERY` s a helper asks, answers or
/// starts work, in turn.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "dev server, run by hand"]
async fn dev_serve() {
    use crate::event::AgentState;
    let port = u16::try_from(bench_env("DEV_PORT").unwrap()).unwrap();
    let seconds = bench_env("DEV_SECONDS").unwrap();
    let every = bench_env("DEV_EVERY").unwrap_or(30);
    let runtime = busy_fleet().await;
    let store = runtime.store.clone();
    let inner = router(state(Some(TOKEN)).with_fleet(Some(runtime)));
    let approver = inner.clone();
    let app = inner.layer(axum::middleware::from_fn(
        move |request: axum::extract::Request, next: axum::middleware::Next| {
            let approver = approver.clone();
            async move {
                let asks = request.uri().path() == "/auth/devices/request";
                let response = next.run(request).await;
                if !asks {
                    return response;
                }
                let (parts, body) = response.into_parts();
                let bytes = to_bytes(body, usize::MAX).await.unwrap();
                if let Some(code) = serde_json::from_slice::<Value>(&bytes)
                    .ok()
                    .and_then(|asked| asked["user_code"].as_str().map(str::to_owned))
                {
                    let approval = json!({"user_code": code, "scope": "operate"});
                    let (status, _) = call(
                        &approver,
                        "POST",
                        "/api/devices/approve",
                        Some(TOKEN),
                        Some(approval),
                    )
                    .await;
                    eprintln!("pairing {code} approved: {status}");
                }
                axum::response::Response::from_parts(parts, Body::from(bytes))
            }
        },
    ));
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", port))
        .await
        .unwrap();
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    eprintln!("dev server on http://127.0.0.1:{port}");
    let started = std::time::Instant::now();
    let (mut tick, mut events) = (0usize, 0u64);
    while started.elapsed() < Duration::from_secs(seconds) {
        bench_tick(&store, tick).await;
        if started.elapsed().as_secs() >= every * (events + 1) {
            events += 1;
            let index = usize::try_from((events * 7) % 50).unwrap();
            store
                .mutate_host(BENCH_HOSTS[tick % 4], |host| {
                    let now = time::OffsetDateTime::now_utc();
                    let agent = &mut host.remote.as_mut().unwrap().agents[index];
                    agent.state_entered_at = now;
                    match events % 3 {
                        1 => {
                            agent.state = AgentState::WaitingInput;
                            agent.last_notification =
                                Some(format!("Question {events}: may I run the tests again?"));
                        }
                        2 => {
                            agent.state = AgentState::Idle;
                            agent.last_response =
                                Some(format!("Answer {events}: built and tested, all green."));
                            agent.last_response_at = Some(now);
                        }
                        _ => {
                            agent.state = AgentState::Working;
                            agent.last_prompt = Some(format!("Task {events}: tidy the logs"));
                            agent.last_prompt_at = Some(now);
                        }
                    }
                })
                .await;
        }
        tick += 1;
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    server.abort();
}

/// `?chat_since=` opts into the chat journal: `start` is the snapshot and a
/// cursor, a cursor is the snapshot and every answer or question since, cut
/// as the snapshot's agents are. No query is the answer it always was.
#[tokio::test]
#[allow(clippy::too_many_lines)] // one client walked from start to a gap
async fn the_device_fleet_hands_out_missed_answers_after_a_cursor() {
    // A host that classifies its own agents, this one listing nothing to
    // omit: a device reads its answers ([`crate::fleet::public_remote_agents`]).
    let mini = |response: &str, at: &str| -> crate::fleet::FleetHostSnapshot {
        serde_json::from_value(json!({
            "alias": "mini", "local": false, "ssh_target": "jiun@mini", "labels": {},
            "annotations": {}, "mode": "control", "state": "online",
            "capabilities": [crate::fleet::FLEET_AGENT_PUBLIC_VIEW_CAPABILITY],
            "remote": {
                "revision": 1, "observed_at": at, "sessions": [], "backends": [], "panes": [],
                "agents": [{
                    "kind": "claude_code", "agent_session_id": "s1", "pane": "%3",
                    "tmux_socket": "/tmp/secret.sock", "pid": 42, "state": "idle",
                    "started_at": at, "last_activity_at": at, "state_entered_at": at,
                    "last_response": response, "last_response_at": at,
                    "public_omit": [],
                }]
            }
        }))
        .unwrap()
    };
    let store = Arc::new(crate::fleet::FleetStore::new());
    store.upsert_host(mini("A", "2026-12-17T00:00:01Z")).await;
    let (runtime, _commands) = crate::fleet::FleetRuntime::new(store.clone());
    let app = router(state(Some(TOKEN)).with_fleet(Some(runtime)));
    let (token, _) = pair_with(&app, "phone", Some("operate"), Some("operate")).await;
    let (decide, _) = pair_with(&app, "decide", Some("decide"), Some("decide")).await;
    let fleet = |since: String| {
        let app = app.clone();
        let token = token.clone();
        async move {
            let uri = format!("/api/device/fleet?chat_since={since}");
            call(&app, "GET", &uri, Some(&token), None).await
        }
    };

    // An older client: no query, no chat fields.
    let (status, plain) = call(&app, "GET", "/api/device/fleet", Some(&token), None).await;
    assert_eq!(status, StatusCode::OK);
    assert!(plain.get("chat_cursor").is_none());
    assert!(plain.get("chat_events").is_none());
    // The device scope is the route's own.
    let uri = "/api/device/fleet?chat_since=start";
    let (status, _) = call(&app, "GET", uri, Some(&decide), None).await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    let (status, start) = fleet("start".into()).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(start["chat_events"], json!([]));
    assert_eq!(start["chat_gap"], false);
    assert_eq!(
        start["hosts"][0]["remote"]["agents"][0]["last_response"],
        "A"
    );
    let cursor = start["chat_cursor"].as_str().unwrap().to_owned();

    // B overwritten by A again before the app looks, then a clock tick.
    store.upsert_host(mini("B", "2026-12-17T00:00:02Z")).await;
    store.upsert_host(mini("A", "2026-12-17T00:00:03Z")).await;
    store
        .mutate_host("mini", |host| {
            host.remote.as_mut().unwrap().agents[0].last_activity_at =
                time::macros::datetime!(2026-12-17 01:00 UTC);
        })
        .await;
    let (status, next) = fleet(cursor).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(next["chat_gap"], false);
    let events = next["chat_events"].as_array().unwrap();
    assert_eq!(events.len(), 2, "{events:?}");
    assert_eq!(events[0]["host"], "mini");
    assert_eq!(events[0]["agent"]["last_response"], "B");
    assert_eq!(events[1]["agent"]["last_response"], "A");
    assert_eq!(
        events[1]["agent"]["last_response_at"],
        "2026-12-17T00:00:03Z"
    );
    assert!(events[0]["seq"].as_u64().unwrap() < events[1]["seq"].as_u64().unwrap());
    // Cut as the snapshot's agents: nothing the app does not read.
    for gone in ["tmux_socket", "pid"] {
        assert!(events[0]["agent"].get(gone).is_none(), "{gone}");
    }
    assert!(!next.to_string().contains("secret.sock"));
    // The snapshot read with the cursor already shows the last event.
    assert_eq!(
        next["hosts"][0]["remote"]["agents"][0]["last_response"],
        "A"
    );
    let cursor = next["chat_cursor"].as_str().unwrap().to_owned();
    let (_, again) = fleet(cursor.clone()).await;
    assert_eq!(again["chat_events"], json!([]));
    assert_eq!(again["chat_gap"], false);
    assert_eq!(again["chat_cursor"], cursor.as_str());

    // A cursor from before a restart (another epoch) or made up: a gap and
    // the current cursor, no history.
    for stale in ["00000000000000000000000000000000.1", "nope"] {
        let (status, gap) = fleet(stale.into()).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(gap["chat_gap"], true, "{stale}");
        assert_eq!(gap["chat_events"], json!([]), "{stale}");
        assert_eq!(gap["chat_cursor"], cursor.as_str());
    }
    // The plain answer is unchanged once the journal is on.
    let (_, plain) = call(&app, "GET", "/api/device/fleet", Some(&token), None).await;
    assert!(plain.get("chat_cursor").is_none());
}

/// A folder is held by one start at a time, let go when the start ran
/// nothing, and free again once its agents had time to show.
#[tokio::test]
async fn a_folder_is_held_until_its_start_ends_without_running() {
    let dir = tempfile::tempdir().unwrap();
    let devices = Devices::open(Some(dir.path().join("devices.sqlite3")))
        .await
        .unwrap();
    let hold = devices.hold_folder("a", "k1", "mini", "/w/tend/").unwrap();
    assert!(devices.hold_folder("b", "k2", "mini", "/w/tend").is_err());
    assert!(devices.hold_folder("b", "k2", "mini", "/w/other").is_ok());
    assert!(devices.hold_folder("b", "k2", "mbp", "/w/tend").is_ok());
    // A retry with the same key that ends first leaves the folder held.
    drop(devices.hold_folder("a", "k1", "mini", "/w/tend").unwrap());
    assert!(devices.hold_folder("b", "k2", "mini", "/w/tend").is_err());
    drop(hold);
    drop(devices.hold_folder("b", "k2", "mini", "/w/tend").unwrap());

    let start = |key: &str| match devices
        .reserve_start(OPERATOR_START_ID, key, b"print", "w1")
        .unwrap()
    {
        Reservation::New(start) => start,
        _ => panic!("a new start"),
    };
    let hold = devices
        .hold_folder(OPERATOR_START_ID, "k3", "mini", "/w/tend")
        .unwrap();
    devices.note_folder_start(&start("k3"), "mini", "/w/tend");
    drop(hold);
    let found = devices
        .hold_folder("b", "k4", "mini", "/w/tend")
        .err()
        .unwrap();
    assert_eq!(found.work.as_deref(), Some("w1"));
    devices.forget_folder_start(OPERATOR_START_ID, "k3");
    drop(devices.hold_folder("b", "k4", "mini", "/w/tend").unwrap());

    devices.finish_start(OPERATOR_START_ID, "k3", "started", None);
    devices.note_folder_start(&start("k5"), "mini", "/w/tend");
    devices.age_folder_starts(570);
    assert!(devices.hold_folder("b", "k6", "mini", "/w/tend").is_err());
    devices.age_folder_starts(30);
    assert!(devices.hold_folder("b", "k6", "mini", "/w/tend").is_ok());
}

#[test]
fn version_status_uses_live_versions_only() {
    let summary = super::operate::summary(&json!({"hosts":[
        {"state":"online","tend_version":env!("CARGO_PKG_VERSION")},
        {"state":"offline","tend_version":env!("CARGO_PKG_VERSION")},
        {"state":"online","tend_version":"0.0.1"},
        {"state":"online"}
    ]}));
    let hosts = &summary["hosts"];
    assert_eq!(hosts[0]["version_status"], "matches_hub");
    assert_eq!(hosts[1]["version_status"], "unverified");
    assert_eq!(hosts[2]["version_status"], "differs_from_hub");
    assert_eq!(hosts[3]["version_status"], "unverified");
}
