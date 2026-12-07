//! Follow-ups to an existing session: one test per state, plus the gate,
//! idempotency, per-device keys and the text rules.
//!
//! The fake host stands in for the host's collaboration mailbox and waker:
//! it records each session-pinned send and, when `deliver` is on, marks the
//! request delivered as the waker does for an idle session.
use super::followup::{clean_text, TTL};
use super::tests::{call, pair_with, TOKEN};
use super::Devices;
use crate::collaboration::{CollaborationRequest, NewRequest};
use crate::dashboard::server::{router, AppState};
use crate::dashboard::DashboardConfig;
use crate::fleet::{FleetCommandResult, FleetOperation, FleetStore};
use crate::state::Store;
use crate::tmux::scanner::PaneCache;
use crate::topology::PaneKey;
use axum::http::StatusCode;
use axum::Router;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// What the fake host's mailbox saw.
#[derive(Default)]
pub(in crate::dashboard) struct FakeHost {
    pub sends: Vec<(PaneKey, NewRequest, Option<String>)>,
    pub requests: HashMap<String, CollaborationRequest>,
    /// The waker delivers a new request at once (its session is idle).
    pub deliver: bool,
}

pub(in crate::dashboard) type Host = Arc<Mutex<FakeHost>>;

fn pane(id: &str) -> Value {
    json!({
        "pane_id": id, "session_id": "$1", "session": "work", "window_id": "@1",
        "window_name": "w", "window_index": "0", "pane_index": "0", "tty": "/dev/ttys1",
        "current_command": "node", "title": "t", "current_path": "/w/api", "pane_pid": 42,
        "socket": "default"
    })
}

pub(in crate::dashboard) fn agent(session: &str, pane: &str, state: &str) -> Value {
    let now = "2026-12-07T00:00:00Z";
    json!({
        "kind": "claude_code", "agent_session_id": session, "pane": pane, "cwd": "/w/api",
        "tmux_socket": "default", "state": state, "started_at": now,
        "last_activity_at": now, "state_entered_at": now
    })
}

/// Host `mini` (control mode) in `state`, with these agents in `%3`/`%4`.
pub(in crate::dashboard) async fn set_host(store: &FleetStore, state: &str, agents: Value) {
    let now = "2026-12-07T00:00:00Z";
    let host: crate::fleet::FleetHostSnapshot = serde_json::from_value(json!({
        "alias": "mini", "local": false, "ssh_target": "jiun@mini", "labels": {}, "annotations": {},
        "mode": "control", "state": state,
        "capabilities": ["collaboration", crate::fleet::FLEET_COLLABORATION_SESSION_CAPABILITY],
        "remote": {
            "revision": 1, "observed_at": now, "sessions": [], "backends": [],
            "panes": [pane("%3"), pane("%4")], "agents": agents
        }
    }))
    .unwrap();
    store.upsert_host(host).await;
}

fn mailbox_request(id: &str, session: &str, body: &str) -> CollaborationRequest {
    let console = json!({"agent_kind": "unknown", "agent_session_id": "console", "pane": "console",
        "room": {"host": "tmux", "window_id": "@1"}, "state": "idle", "console": true});
    let to = json!({"agent_kind": "claude_code", "agent_session_id": session, "pane": "%3",
        "room": {"host": "tmux", "window_id": "@1"}, "state": "idle"});
    serde_json::from_value(json!({
        "id": id, "from": console, "to": to, "kind": "task", "work_mode": "execute",
        "body": body, "expects_reply": false, "status": "queued",
        "created_at": "2026-12-07T00:00:00Z"
    }))
    .unwrap()
}

/// A Fleet whose host `mini` answers collaboration sends and reads from a
/// fake mailbox, and nothing else.
pub(in crate::dashboard) async fn fleet(
    agents: Value,
) -> (crate::fleet::FleetRuntime, Arc<FleetStore>, Host) {
    let store = Arc::new(FleetStore::new());
    set_host(&store, "online", agents).await;
    let (runtime, mut commands) = crate::fleet::FleetRuntime::new(Arc::clone(&store));
    let host: Host = Arc::new(Mutex::new(FakeHost {
        deliver: true,
        ..FakeHost::default()
    }));
    let seen = Arc::clone(&host);
    tokio::spawn(async move {
        while let Some(command) = commands.recv().await {
            let mut host = seen.lock().unwrap();
            let result = match command.operation {
                FleetOperation::CollaborationSend {
                    pane,
                    request,
                    session,
                } => {
                    let id = format!("dispatch-{}", request.dispatch_id.clone().unwrap());
                    let to = session
                        .clone()
                        .unwrap_or_else(|| "whoever-holds-the-pane".into());
                    let mut row = host
                        .requests
                        .get(&id)
                        .cloned()
                        .unwrap_or_else(|| mailbox_request(&id, &to, &request.body));
                    if host.deliver {
                        row.notified_at = Some(time::OffsetDateTime::now_utc());
                    }
                    host.requests.insert(id, row.clone());
                    host.sends.push((pane, *request, session));
                    Ok(FleetCommandResult::collaboration_request(row))
                }
                FleetOperation::CollaborationGet { request_id, .. } => host
                    .requests
                    .get(&request_id)
                    .cloned()
                    .map(FleetCommandResult::collaboration_request)
                    .ok_or_else(|| "no such request".to_owned()),
                other => Err(format!("a follow-up sent {other:?}")),
            };
            let _ = command.reply.send(result);
        }
    });
    (runtime, store, host)
}

pub(in crate::dashboard) fn config(allow: bool) -> DashboardConfig {
    let mut cfg = DashboardConfig::loopback_default();
    cfg.token = Some(TOKEN.to_owned());
    cfg.allow_session_followup = allow;
    cfg
}

fn app_state(
    cfg: DashboardConfig,
    runtime: crate::fleet::FleetRuntime,
    audit: Option<std::path::PathBuf>,
    devices: Option<Arc<Devices>>,
) -> AppState {
    let mut state = AppState::new(
        Store::shared(),
        Arc::new(cfg),
        Arc::new(PaneCache::new(Duration::from_secs(60))),
        crate::session::PtySessionBackend::shared(),
    )
    .with_fleet(Some(runtime))
    .with_decision_audit(audit);
    if let Some(devices) = devices {
        state = state.with_devices(devices);
    }
    state
}

struct Rig {
    state: AppState,
    app: Router,
    store: Arc<FleetStore>,
    host: Host,
    token: String,
    audit: std::path::PathBuf,
    _dir: tempfile::TempDir,
}

async fn rig(agents: Value) -> Rig {
    let dir = tempfile::tempdir().unwrap();
    let audit = dir.path().join("decisions.jsonl");
    let (runtime, store, host) = fleet(agents).await;
    let state = app_state(config(true), runtime, Some(audit.clone()), None);
    let app = router(state.clone());
    let (token, _) = pair_with(&app, "phone", Some("operate"), Some("operate")).await;
    Rig {
        state,
        app,
        store,
        host,
        token,
        audit,
        _dir: dir,
    }
}

fn body(key: &str, session: &str, text: &str) -> Value {
    json!({"host": "mini", "session_id": session, "text": text, "idempotency_key": key})
}

fn key() -> String {
    uuid::Uuid::new_v4().to_string()
}

impl Rig {
    async fn send(&self, key: &str, session: &str, text: &str) -> (StatusCode, Value) {
        self.send_as(&self.token, key, session, text).await
    }

    async fn send_as(
        &self,
        token: &str,
        key: &str,
        session: &str,
        text: &str,
    ) -> (StatusCode, Value) {
        call(
            &self.app,
            "POST",
            "/api/device/followup",
            Some(token),
            Some(body(key, session, text)),
        )
        .await
    }

    async fn get(&self, id: &Value) -> Value {
        let (status, out) = call(
            &self.app,
            "GET",
            &format!("/api/device/followup/{}", id.as_str().unwrap()),
            Some(&self.token),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{out}");
        out
    }

    fn sends(&self) -> usize {
        self.host.lock().unwrap().sends.len()
    }

    fn audit(&self) -> Vec<Value> {
        std::fs::read_to_string(&self.audit)
            .unwrap_or_default()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect()
    }

    fn actions(&self) -> Vec<String> {
        self.audit()
            .iter()
            .filter_map(|l| l["action"].as_str())
            .filter(|a| a.starts_with("device_followup"))
            .map(str::to_owned)
            .collect()
    }
}

#[tokio::test]
async fn an_idle_session_without_a_question_gets_it_now() {
    let rig = rig(json!([agent("s1", "%3", "idle")])).await;
    let (status, out) = rig.send(&key(), "s1", "also run the linter").await;
    assert_eq!(status, StatusCode::OK, "{out}");
    assert_eq!(out["state"], "delivered");
    assert!(out["delivered_at"].is_string());
    assert!(out.get("reason").is_none());

    let host = rig.host.lock().unwrap();
    let (pane, request, session) = &host.sends[0];
    assert_eq!(host.sends.len(), 1);
    assert_eq!(pane.pane_id, "%3", "the session's own pane");
    assert_eq!(session.as_deref(), Some("s1"), "pinned to that session");
    assert_eq!(request.dispatch_id.as_deref(), out["id"].as_str());
    assert_eq!(request.kind, crate::collaboration::RequestKind::Task);
    assert!(!request.expects_reply);
    assert!(request.body.ends_with("also run the linter"));
    drop(host);

    assert_eq!(
        rig.actions(),
        [
            "device_followup_accepted",
            "device_followup_handoff",
            "device_followup_delivered"
        ]
    );
    let audit = serde_json::to_string(&rig.audit()).unwrap();
    assert!(!audit.contains("linter"), "the audit never holds the text");
    assert_eq!(rig.audit().last().unwrap()["text_bytes"], 19);
}

#[tokio::test]
async fn a_busy_session_gets_it_when_it_goes_idle() {
    let rig = rig(json!([agent("s1", "%3", "working")])).await;
    let (status, out) = rig.send(&key(), "s1", "then open a PR").await;
    assert_eq!(status, StatusCode::ACCEPTED, "{out}");
    assert_eq!(out["state"], "accepted");
    assert_eq!(out["phase"], "queued_until_idle");
    assert!(out["expires_at"].is_string());

    // Still working, or stuck on a choice: nothing is typed anywhere.
    super::followup::reconcile(&rig.state).await;
    set_host(
        &rig.store,
        "online",
        json!([agent("s1", "%3", "waiting_choice")]),
    )
    .await;
    super::followup::reconcile(&rig.state).await;
    assert_eq!(rig.sends(), 0);
    assert_eq!(rig.get(&out["id"]).await["state"], "accepted");

    set_host(&rig.store, "online", json!([agent("s1", "%3", "idle")])).await;
    super::followup::reconcile(&rig.state).await;
    let now = rig.get(&out["id"]).await;
    assert_eq!(now["state"], "delivered", "{now}");
    assert_eq!(rig.sends(), 1);
    assert_eq!(rig.host.lock().unwrap().sends[0].2.as_deref(), Some("s1"));
}

#[tokio::test]
async fn an_offline_host_gets_it_on_reconnect_or_it_expires() {
    let rig = rig(json!([agent("s1", "%3", "idle")])).await;
    set_host(&rig.store, "offline", json!([agent("s1", "%3", "idle")])).await;
    let (status, first) = rig.send(&key(), "s1", "first").await;
    assert_eq!(status, StatusCode::ACCEPTED, "{first}");
    assert_eq!(first["phase"], "host_unreachable");
    let (_, second) = rig.send(&key(), "s1", "second").await;
    super::followup::reconcile(&rig.state).await;
    assert_eq!(rig.sends(), 0, "nothing reaches an offline host");

    set_host(&rig.store, "online", json!([agent("s1", "%3", "idle")])).await;
    super::followup::reconcile(&rig.state).await;
    assert_eq!(rig.get(&first["id"]).await["state"], "delivered");
    assert_eq!(rig.get(&second["id"]).await["state"], "delivered");

    // Offline past the window: failed, and never sent.
    set_host(&rig.store, "offline", json!([agent("s1", "%3", "idle")])).await;
    let (_, late) = rig.send(&key(), "s1", "too late").await;
    rig.state.devices.age_followups(TTL + 1);
    set_host(&rig.store, "online", json!([agent("s1", "%3", "idle")])).await;
    super::followup::reconcile(&rig.state).await;
    let late = rig.get(&late["id"]).await;
    assert_eq!(late["state"], "failed", "{late}");
    assert_eq!(late["reason"], "expired");
    assert_eq!(rig.sends(), 2);
}

#[tokio::test]
async fn an_ended_session_fails_with_handoff_guidance() {
    let rig = rig(json!([agent("s1", "%3", "working")])).await;
    let (status, out) = rig.send(&key(), "gone", "anything").await;
    assert_eq!(status, StatusCode::CONFLICT, "{out}");
    assert_eq!(out["state"], "failed");
    assert_eq!(out["reason"], "session_ended");
    let options = out["handoff"]["options"].to_string();
    assert!(options.contains("start_work"), "{options}");
    assert!(options.contains("ask the person"), "{options}");

    // Accepted while it worked, then it ended: failed, sent nowhere.
    let (_, queued) = rig.send(&key(), "s1", "after this").await;
    set_host(&rig.store, "online", json!([])).await;
    super::followup::reconcile(&rig.state).await;
    let now = rig.get(&queued["id"]).await;
    assert_eq!(now["state"], "failed", "{now}");
    assert_eq!(now["reason"], "session_ended");
    assert_eq!(now["handoff"]["project"], "/w/api");
    assert_eq!(rig.sends(), 0);
    assert!(rig.actions().contains(&"device_followup_failed".to_owned()));
}

#[tokio::test]
async fn a_replaced_session_fails_and_is_never_rerouted() {
    let replaced = json!([agent("s1", "%3", "stopped"), agent("s2", "%3", "idle")]);
    let rig = rig(replaced.clone()).await;
    let (status, out) = rig.send(&key(), "s1", "for the old one").await;
    assert_eq!(status, StatusCode::CONFLICT, "{out}");
    assert_eq!(out["reason"], "session_replaced");
    assert_eq!(out["handoff"]["replacement_session_id"], "s2");
    let options = out["handoff"]["options"].to_string();
    assert!(
        options.contains("start_work") && options.contains("s2"),
        "{options}"
    );
    assert_eq!(rig.sends(), 0, "the idle successor got nothing");

    // Queued for a working session that is then replaced in its pane.
    set_host(&rig.store, "online", json!([agent("s1", "%3", "working")])).await;
    let (_, queued) = rig.send(&key(), "s1", "after this").await;
    assert_eq!(queued["state"], "accepted");
    set_host(&rig.store, "online", replaced).await;
    super::followup::reconcile(&rig.state).await;
    let now = rig.get(&queued["id"]).await;
    assert_eq!(now["reason"], "session_replaced", "{now}");
    assert_eq!(now["handoff"]["replacement_session_id"], "s2");
    assert_eq!(rig.sends(), 0);
}

#[tokio::test]
async fn a_handed_off_follow_up_waits_in_that_sessions_mailbox() {
    // The host takes it but the session turned busy first: it stays
    // accepted (handed off) until that session's next idle turn.
    let rig = rig(json!([agent("s1", "%3", "idle")])).await;
    rig.host.lock().unwrap().deliver = false;
    let (status, out) = rig.send(&key(), "s1", "when you can").await;
    assert_eq!(status, StatusCode::ACCEPTED, "{out}");
    assert_eq!(out["phase"], "handed_off");
    let request = out["request_id"].as_str().unwrap().to_owned();
    rig.host
        .lock()
        .unwrap()
        .requests
        .get_mut(&request)
        .unwrap()
        .notified_at = Some(time::OffsetDateTime::now_utc());
    super::followup::reconcile(&rig.state).await;
    assert_eq!(rig.get(&out["id"]).await["state"], "delivered");
    assert_eq!(rig.sends(), 1);
}

#[tokio::test]
async fn a_retry_returns_the_first_outcome_and_never_sends_twice() {
    let rig = rig(json!([agent("s1", "%3", "idle")])).await;
    let same = key();
    let (_, first) = rig.send(&same, "s1", "do it").await;
    assert_eq!(first["state"], "delivered");
    let (status, again) = rig.send(&same, "s1", "do it").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(again["id"], first["id"]);
    assert_eq!(rig.sends(), 1, "a retry after delivery sends nothing");
    let (status, _) = rig.send(&same, "s1", "something else").await;
    assert_eq!(status, StatusCode::CONFLICT);

    // A retry while queued is the same follow-up, still queued.
    set_host(&rig.store, "online", json!([agent("s1", "%3", "working")])).await;
    let queued_key = key();
    let (_, queued) = rig.send(&queued_key, "s1", "later").await;
    let (status, again) = rig.send(&queued_key, "s1", "later").await;
    assert_eq!(status, StatusCode::ACCEPTED);
    assert_eq!(again["id"], queued["id"]);
    // Uppercase is the same UUID.
    let (_, again) = rig
        .send(&queued_key.to_ascii_uppercase(), "s1", "later")
        .await;
    assert_eq!(again["id"], queued["id"]);
    assert_eq!(rig.sends(), 1);
}

#[tokio::test]
async fn another_devices_key_is_its_own() {
    let rig = rig(json!([agent("s1", "%3", "idle")])).await;
    let (other, _) = pair_with(&rig.app, "tablet", Some("operate"), Some("operate")).await;
    let shared = key();
    let (_, mine) = rig.send(&shared, "s1", "from the phone").await;
    let (status, theirs) = rig.send_as(&other, &shared, "s1", "from the tablet").await;
    assert_eq!(status, StatusCode::OK, "{theirs}");
    assert_ne!(mine["id"], theirs["id"]);
    assert_eq!(rig.sends(), 2);
    // Neither reads the other's.
    let (status, _) = call(
        &rig.app,
        "GET",
        &format!("/api/device/followup/{}", mine["id"].as_str().unwrap()),
        Some(&other),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn the_flag_and_operate_are_both_required() {
    // Off: refused, nothing recorded or sent.
    let (runtime, _, host) = fleet(json!([agent("s1", "%3", "idle")])).await;
    let app = router(app_state(config(false), runtime, None, None));
    let (token, _) = pair_with(&app, "phone", Some("operate"), Some("operate")).await;
    let (status, out) = call(
        &app,
        "POST",
        "/api/device/followup",
        Some(&token),
        Some(body(&key(), "s1", "x")),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_IMPLEMENTED);
    assert!(out["error"]
        .as_str()
        .unwrap()
        .contains("allow_session_followup"));
    let (_, me) = call(&app, "GET", "/api/device", Some(&token), None).await;
    assert!(!me["features"].to_string().contains("followup"));

    // On, but a deciding device: refused.
    let rig = rig(json!([agent("s1", "%3", "idle")])).await;
    let (decide, _) = pair_with(&rig.app, "watch", None, None).await;
    let (status, _) = rig.send_as(&decide, &key(), "s1", "x").await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (_, me) = call(&rig.app, "GET", "/api/device", Some(&rig.token), None).await;
    assert!(me["features"].to_string().contains("followup"));
    assert_eq!(rig.sends() + host.lock().unwrap().sends.len(), 0);

    // Narrowed before it was sent: never sent.
    set_host(&rig.store, "online", json!([agent("s1", "%3", "working")])).await;
    let (_, queued) = rig.send(&key(), "s1", "x").await;
    let device = rig.state.devices.list()[0].id.clone();
    assert!(rig.state.devices.limit(&device).unwrap());
    set_host(&rig.store, "online", json!([agent("s1", "%3", "idle")])).await;
    super::followup::reconcile(&rig.state).await;
    let now = rig
        .state
        .devices
        .followup(queued["id"].as_str().unwrap())
        .unwrap();
    assert_eq!(super::followup::view(&now)["reason"], "revoked");
    assert_eq!(rig.sends(), 0);
}

#[test]
fn text_is_cleaned_and_capped() {
    let dirty =
        "\u{1b}[31mred\u{1b}[0m\r\nnext\rline\u{7}\u{1b}]0;title\u{7}\t tab \u{202e}rtl\u{9b}2Jend";
    let clean = clean_text(dirty).unwrap();
    assert_eq!(clean, "red\nnext\nline\t tab rtlend");
    assert!(crate::collaboration::instruction::terminal_safe(&clean));
    assert!(clean_text(" \u{1b}[2J \n ").is_err(), "nothing left");
    let max = "é".repeat(super::followup::MAX_TEXT_BYTES / 2);
    assert_eq!(
        clean_text(&max).unwrap().len(),
        super::followup::MAX_TEXT_BYTES
    );
    assert!(clean_text(&format!("{max}x")).is_err());
}

#[tokio::test]
async fn long_or_empty_text_is_refused_and_control_sequences_never_reach_the_host() {
    let rig = rig(json!([agent("s1", "%3", "idle")])).await;
    let (status, _) = rig.send(&key(), "s1", &"a".repeat(9000)).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status, _) = rig.send(&key(), "s1", "\u{1b}[2J").await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(rig.sends(), 0);
    let (status, out) = rig.send(&key(), "s1", "ok\u{1b}[2Jgo\u{0}").await;
    assert_eq!(status, StatusCode::OK, "{out}");
    let body = rig.host.lock().unwrap().sends[0].1.body.clone();
    assert!(body.ends_with("okgo"));
    assert!(crate::collaboration::instruction::terminal_safe(&body));
}

#[tokio::test]
async fn a_queued_follow_up_survives_a_restart() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("devices.sqlite3");
    let (runtime, store, host) = fleet(json!([agent("s1", "%3", "working")])).await;
    let devices = Devices::open(Some(path.clone())).await.unwrap();
    let state = app_state(config(true), runtime.clone(), None, Some(devices));
    let app = router(state.clone());
    let (token, _) = pair_with(&app, "phone", Some("operate"), Some("operate")).await;
    let (_, queued) = call(
        &app,
        "POST",
        "/api/device/followup",
        Some(&token),
        Some(body(&key(), "s1", "after restart")),
    )
    .await;
    assert_eq!(queued["state"], "accepted");
    drop(app);
    drop(state);

    let devices = Devices::open(Some(path)).await.unwrap();
    let state = app_state(config(true), runtime, None, Some(devices));
    set_host(&store, "online", json!([agent("s1", "%3", "idle")])).await;
    super::followup::reconcile(&state).await;
    let now = state
        .devices
        .followup(queued["id"].as_str().unwrap())
        .unwrap();
    assert_eq!(super::followup::view(&now)["state"], "delivered");
    assert!(host.lock().unwrap().sends[0]
        .1
        .body
        .ends_with("after restart"));
}
