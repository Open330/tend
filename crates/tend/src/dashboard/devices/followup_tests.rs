//! Follow-ups to an existing session: one test per state, plus the gate,
//! idempotency, per-device keys and the text rules.
//!
//! The fake host stands in for the host's collaboration mailbox and waker:
//! it records each session-pinned send and, when `deliver` is on, marks the
//! request delivered as the waker does for an idle session.
use super::followup::{clean_text, HandoffGate, TTL};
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
#[allow(clippy::struct_excessive_bools)]
#[derive(Default)]
pub(in crate::dashboard) struct FakeHost {
    pub sends: Vec<(PaneKey, NewRequest, Option<String>)>,
    pub requests: HashMap<String, CollaborationRequest>,
    /// The waker delivers a new request at once (its session is idle).
    pub deliver: bool,
    /// Sends fail before the host stores anything.
    pub fail_send: bool,
    /// The host stores a send, and its answer is lost on the way back.
    pub drop_reply: bool,
    /// Reads get no answer.
    pub get_fails: bool,
    /// Holds each send before the host takes it.
    pub send_gate: Option<Arc<HandoffGate>>,
    /// Every send that reached the fake host, landed or not.
    pub attempts: usize,
    /// The machine behind `mini`: a command pinned to another node is
    /// refused, as the Fleet manager refuses it.
    pub node: Option<String>,
    /// `mini` is served by the local Fleet manager, which refuses any
    /// node-pinned command (as tendd's does).
    pub local: bool,
    /// The send's answer carries another follow-up's request.
    pub ack_other: bool,
    /// Attested follow-ups the host took, as it got them.
    pub attested: Vec<(
        PaneKey,
        crate::owner_attestation::FollowupInput,
        crate::owner_attestation::Attestation,
    )>,
    /// The host's daemon refuses every attestation (its trust was removed).
    pub refuse_attestation: bool,
    /// The host stores an attested follow-up without its stamp (an older
    /// or misbehaving daemon).
    pub drop_stamp: bool,
    /// A Fleet refresh finds that the host now trusts this hub (enrolled
    /// while the connection was up).
    pub trust_on_refresh: Option<crate::fleet::NodeId>,
    /// Fleet refreshes asked of the host.
    pub refreshes: usize,
    /// Attested follow-ups the host's mailbox refused (`refuse`).
    pub attested_refused: usize,
    /// The host's mailbox refuses each send before storing it, as this
    /// error (another agent's hold, or no reservation at all).
    pub refuse: Option<String>,
    /// Reads of a request (`CollaborationGet`) that reached the host.
    pub gets: usize,
    /// Those of them that would mark a reply read (not `peek`).
    pub acking_gets: usize,
    /// The relay predates non-acknowledging reads and refuses them.
    pub refuse_peek: bool,
}

/// How a current host's overlap refusal reaches the dashboard: the typed
/// code first, then the host's words (with the holder's id and path, which
/// a device must never see).
pub(in crate::dashboard) fn overlap_refusal() -> String {
    crate::collaboration::refusal::SendRefusal::PathOverlap.fleet_error(
        "sending collaboration request: execute paths overlap open execute request req_hidden_7 held by another agent at /w/api; narrow paths, wait for it, use a separate worktree, or set allow_path_overlap",
    )
}

/// The same refusal from a relay that predates the typed code.
fn legacy_overlap_refusal() -> String {
    "remote request_failed: sending collaboration request: execute paths overlap open execute request req_hidden_7 held by another agent at /w/api; narrow paths, wait for it, use a separate worktree, or set allow_path_overlap".into()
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
        "mode": "control", "state": state, "node_id": "node-mini",
        "capabilities": ["collaboration", crate::fleet::FLEET_COLLABORATION_SESSION_CAPABILITY],
        "remote": {
            "revision": 1, "observed_at": now, "sessions": [], "backends": [],
            "panes": [pane("%3"), pane("%4")], "agents": agents
        }
    }))
    .unwrap();
    store.upsert_host(host).await;
}

/// Host `mini` as a current relay: it sends its own decision queue (its
/// waiting agents) and leaves external cards out at the source, so a paired
/// device reads it.
pub(in crate::dashboard) async fn with_decision_queue(store: &FleetStore) {
    let mut host = store
        .snapshot_selected(None)
        .await
        .hosts
        .into_iter()
        .find(|host| host.alias == "mini")
        .unwrap();
    host.capabilities.extend([
        crate::fleet::FLEET_DECISION_QUEUE_CAPABILITY.to_owned(),
        crate::fleet::FLEET_DECISION_EXTERNAL_FILTER_CAPABILITY.to_owned(),
        crate::fleet::FLEET_DEVICE_REDACTION_CAPABILITY.to_owned(),
    ]);
    store.upsert_host(host).await;
}

pub(in crate::dashboard) fn mailbox_request_for(id: &str, session: &str) -> CollaborationRequest {
    mailbox_request(id, session, "late")
}

/// Host `mini` as [`set_host`] puts it, behind Fleet node `node`.
async fn set_host_node(store: &FleetStore, node: &str, agents: Value) {
    set_host(store, "online", agents).await;
    let mut host = store
        .snapshot_selected(None)
        .await
        .hosts
        .into_iter()
        .find(|host| host.alias == "mini")
        .unwrap();
    host.node_id = Some(serde_json::from_value(json!(node)).unwrap());
    store.upsert_host(host).await;
}

fn mailbox_request(id: &str, session: &str, body: &str) -> CollaborationRequest {
    let console = json!({"agent_kind": "unknown", "agent_session_id": "console", "pane": "console",
        "room": {"host": "tmux", "window_id": "@1"}, "state": "idle", "console": true});
    let to = json!({"agent_kind": "claude_code", "agent_session_id": session, "pane": "%3",
        "room": {"host": "tmux", "window_id": "@1"}, "state": "idle"});
    serde_json::from_value(json!({
        "id": id, "from": console, "to": to, "kind": "task", "work_mode": "execute",
        "body": body, "expects_reply": true, "status": "queued",
        "created_at": "2026-12-07T00:00:00Z"
    }))
    .unwrap()
}

/// A Fleet whose host `mini` answers collaboration sends and reads from a
/// fake mailbox, and (once given the capability) its decision queue.
#[allow(clippy::too_many_lines)] // one fake host, every operation it answers
pub(in crate::dashboard) async fn fleet(
    agents: Value,
) -> (crate::fleet::FleetRuntime, Arc<FleetStore>, Host) {
    let store = Arc::new(FleetStore::new());
    set_host(&store, "online", agents.clone()).await;
    let (runtime, mut commands) = crate::fleet::FleetRuntime::new(Arc::clone(&store));
    let host: Host = Arc::new(Mutex::new(FakeHost {
        deliver: true,
        node: Some("node-mini".into()),
        ..FakeHost::default()
    }));
    let seen = Arc::clone(&host);
    let hosts = Arc::clone(&store);
    let waiting: Vec<crate::Agent> = serde_json::from_value(agents).unwrap_or_default();
    tokio::spawn(async move {
        while let Some(command) = commands.recv().await {
            if matches!(command.operation, FleetOperation::Refresh) {
                let trust = {
                    let mut host = seen.lock().unwrap();
                    host.refreshes += 1;
                    host.trust_on_refresh.take()
                };
                if let Some(hub) = trust {
                    let mut mini = hosts
                        .snapshot_selected(None)
                        .await
                        .hosts
                        .into_iter()
                        .find(|host| host.alias == "mini")
                        .unwrap();
                    mini.trusted_hubs.push(hub);
                    hosts.upsert_host(mini).await;
                }
                let _ = command
                    .reply
                    .send(Ok(FleetCommandResult::accepted("refreshed")));
                continue;
            }
            // Asked only of a host given `fleet_decision_queue_v1`
            // ([`with_decision_queue`]): its waiting agents.
            if let FleetOperation::DecisionQueue { limit, .. } = command.operation {
                let queue = crate::decision_queue::assemble_queue(&[], &waiting, Vec::new(), limit);
                let _ = command
                    .reply
                    .send(Ok(FleetCommandResult::decision_queue(queue)));
                continue;
            }
            let gate = seen.lock().unwrap().send_gate.clone();
            if let (Some(gate), FleetOperation::CollaborationSend { .. }) =
                (gate, &command.operation)
            {
                gate.reached.notify_one();
                gate.release.notified().await;
            }
            let mut host = seen.lock().unwrap();
            if matches!(command.operation, FleetOperation::CollaborationSend { .. }) {
                host.attempts += 1;
            }
            if let FleetOperation::CollaborationGet { peek, .. } = &command.operation {
                host.gets += 1;
                if !peek {
                    host.acking_gets += 1;
                }
            }
            let pinned = command
                .expected_node
                .as_ref()
                .map(|node| serde_json::to_value(node).unwrap());
            if host.local && pinned.is_some() {
                let _ = command
                    .reply
                    .send(Err("this Fleet command requires a remote relay".to_owned()));
                continue;
            }
            if !host.local && pinned != host.node.clone().map(Value::from) {
                let _ = command
                    .reply
                    .send(Err("host 'mini' is now another node; refused".to_owned()));
                continue;
            }
            let result = match command.operation {
                FleetOperation::CollaborationFollowupAttested { .. } if host.refuse_attestation => {
                    Err(format!(
                        "{}this host does not trust hub x",
                        crate::owner_attestation::REFUSED
                    ))
                }
                // The daemon's mailbox refuses it as it would a send.
                FleetOperation::CollaborationFollowupAttested { .. } if host.refuse.is_some() => {
                    host.attested_refused += 1;
                    Err(host.refuse.clone().unwrap())
                }
                // The host's daemon verified it: the row carries the stamp.
                FleetOperation::CollaborationFollowupAttested {
                    pane,
                    input,
                    attestation,
                } => {
                    use base64::Engine as _;
                    let id = format!("dispatch-{}", input.dispatch_id);
                    let mut row = mailbox_request(&id, &input.session, &input.text);
                    row.dispatch_id = Some(input.dispatch_id.clone());
                    let claims: crate::owner_attestation::Claims = serde_json::from_slice(
                        &base64::engine::general_purpose::URL_SAFE_NO_PAD
                            .decode(&attestation.payload)
                            .unwrap(),
                    )
                    .unwrap();
                    let mut provenance = json!({
                        "client_kind": "cli", "origin_match": "unverifiable",
                        "owner": {"op": "followup", "request_id": id,
                            "attestation_id": claims.jti,
                            "hub_node": claims.issuer_node,
                            "hub_label": claims.issuer_label, "device_id": claims.device_id,
                            "device_label": claims.device_label,
                            "owner": claims.owner, "verified_at": "2026-12-21T00:00:00Z"}
                    });
                    if host.drop_stamp {
                        provenance["owner"] = Value::Null;
                    }
                    row.provenance = Some(serde_json::from_value(provenance).unwrap());
                    if host.deliver {
                        row.notified_at = Some(time::OffsetDateTime::now_utc());
                    }
                    host.requests.insert(id, row.clone());
                    host.attested.push((pane, input, attestation));
                    Ok(FleetCommandResult::collaboration_request(row))
                }
                FleetOperation::CollaborationSend {
                    pane,
                    request,
                    session,
                } if host.fail_send => {
                    let _ = (pane, request, session);
                    Err("connection reset before the host answered".to_owned())
                }
                FleetOperation::CollaborationSend { .. } if host.refuse.is_some() => {
                    Err(host.refuse.clone().unwrap())
                }
                FleetOperation::CollaborationSend {
                    pane,
                    request,
                    session,
                } => {
                    let id = format!("dispatch-{}", request.dispatch_id.clone().unwrap());
                    let to = session
                        .clone()
                        .unwrap_or_else(|| "whoever-holds-the-pane".into());
                    let mut row = host.requests.get(&id).cloned().unwrap_or_else(|| {
                        let mut row = mailbox_request(&id, &to, &request.body);
                        row.dispatch_id = request.dispatch_id.clone();
                        row
                    });
                    if host.deliver {
                        row.notified_at = Some(time::OffsetDateTime::now_utc());
                    }
                    host.requests.insert(id, row.clone());
                    host.sends.push((pane, *request, session));
                    if host.drop_reply {
                        Err("timed out waiting for the host".to_owned())
                    } else if host.ack_other {
                        let mut other = row;
                        other.dispatch_id = Some("another-follow-up".into());
                        Ok(FleetCommandResult::collaboration_request(other))
                    } else {
                        Ok(FleetCommandResult::collaboration_request(row))
                    }
                }
                FleetOperation::CollaborationGet { peek: true, .. } if host.refuse_peek => {
                    Err(format!(
                        "{}: host 'mini' does not take a paired device's decisions",
                        crate::fleet::DEVICE_DECISION_REFUSED
                    ))
                }
                FleetOperation::CollaborationGet { .. } if host.get_fails => {
                    Err("host is not connected".to_owned())
                }
                FleetOperation::CollaborationGet { request_id, .. } => host
                    .requests
                    .get(&request_id)
                    .cloned()
                    .map(FleetCommandResult::collaboration_request)
                    // The host's own words, as the relay passes them on.
                    .ok_or_else(|| {
                        format!("reading collaboration request: request not found: {request_id}")
                    }),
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

pub(in crate::dashboard) fn app_state(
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
    assert!(request.expects_reply);
    assert!(request.body.contains("also run the linter"));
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

/// No line of a follow-up, its alert's included, keeps a session name that
/// was never found or any key; one that was found is named to the end.
#[tokio::test]
async fn no_later_line_of_a_follow_up_keeps_what_was_not_found() {
    let known = json!([agent("s1", "%3", "stopped"), agent("s2", "%4", "working")]);
    let rig = rig(known).await;
    let (ended, queued) = (key(), key());
    let secrets = [
        "/tmp/PRIVATE-NOTE",
        "5ec2e700-aaaa-4bbb-8ccc-0123456789ab",
        "sk-live-PLANTED-0123456789",
    ];
    let mut keys = vec![ended.clone(), queued.clone()];
    for secret in secrets {
        keys.push(key());
        let (status, out) = rig.send(keys.last().unwrap(), secret, "x").await;
        assert_eq!(status, StatusCode::CONFLICT, "{out}");
        // A retry with its key.
        rig.send(keys.last().unwrap(), secret, "x").await;
    }
    let (status, gone) = rig.send(&ended, "s1", "x").await;
    assert_eq!(status, StatusCode::CONFLICT, "{gone}");
    let (status, late) = rig.send(&queued, "s2", "x").await;
    assert_eq!(status, StatusCode::ACCEPTED, "{late}");
    // Neither session is in the fleet any more when the rest is written.
    set_host(&rig.store, "offline", json!([])).await;
    rig.state.devices.age_followups(TTL + 1);
    super::followup::reconcile(&rig.state).await;

    let text = std::fs::read_to_string(&rig.audit).unwrap();
    for hidden in secrets
        .iter()
        .copied()
        .chain(keys.iter().map(String::as_str))
    {
        assert!(!text.contains(hidden), "{hidden}: {text}");
    }
    let alerted = rig
        .actions()
        .iter()
        .filter(|a| *a == "device_followup_alerted")
        .count();
    assert_eq!(alerted, 5, "{text}");
    for (id, session, lines) in [(&gone["id"], "s1", 2), (&late["id"], "s2", 3)] {
        let audit = rig.audit();
        let own: Vec<_> = audit.iter().filter(|l| l["followup"] == *id).collect();
        assert_eq!(own.len(), lines, "{own:#?}");
        assert!(own.iter().all(|l| l["session_id"] == session), "{own:#?}");
    }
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
    // The C1 string forms lose their payload, closed by ST, BEL or ESC \,
    // or left open to the end.
    for (intro, name) in [
        ('\u{90}', "dcs"),
        ('\u{98}', "sos"),
        ('\u{9d}', "osc"),
        ('\u{9e}', "pm"),
        ('\u{9f}', "apc"),
    ] {
        for close in ["\u{9c}", "\u{7}", "\u{1b}\\"] {
            let text = format!("a{intro}{name} payload;\u{1b}[2J{close}b");
            assert_eq!(clean_text(&text).unwrap(), "ab", "{name}");
        }
        let open = format!("keep{intro}{name} payload to the end");
        assert_eq!(clean_text(&open).unwrap(), "keep", "{name}");
    }
    for (intro, name) in [('P', "dcs"), ('X', "sos"), ('^', "pm"), ('_', "apc")] {
        let text = format!("a\u{1b}{intro}{name} payload\u{1b}\\b");
        assert_eq!(clean_text(&text).unwrap(), "ab", "{name}");
    }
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
    assert!(body.contains("okgo"));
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
        .contains("after restart"));
}

fn device_id(rig: &Rig) -> String {
    rig.state.devices.list()[0].id.clone()
}

fn stored(rig: &Rig, id: &Value) -> Value {
    super::followup::view(&rig.state.devices.followup(id.as_str().unwrap()).unwrap())
}

#[tokio::test]
async fn a_device_limited_while_its_hand_off_is_audited_sends_nothing() {
    let rig = rig(json!([agent("s1", "%3", "working")])).await;
    let (_, out) = rig.send(&key(), "s1", "after the audit").await;
    assert_eq!(out["phase"], "queued_until_idle");
    set_host(&rig.store, "online", json!([agent("s1", "%3", "idle")])).await;

    let gate = rig.state.devices.hold_followup_handoffs();
    let state = rig.state.clone();
    let task = tokio::spawn(async move { super::followup::reconcile(&state).await });
    gate.reached.notified().await;
    // The hand-off line is written; the device loses operate before the
    // hand-off is authorized.
    assert!(rig.state.devices.limit(&device_id(&rig)).unwrap());
    gate.release.notify_one();
    task.await.unwrap();

    assert_eq!(rig.sends(), 0, "never sent");
    let now = stored(&rig, &out["id"]);
    assert_eq!(now["state"], "failed", "{now}");
    assert_eq!(now["reason"], "revoked");
    assert_eq!(
        rig.actions(),
        [
            "device_followup_accepted",
            "device_followup_handoff",
            "device_followup_failed",
            // The person is told once that it will not run.
            "device_followup_alerted"
        ]
    );
}

#[tokio::test]
async fn a_device_removed_while_its_hand_off_is_audited_sends_nothing() {
    let rig = rig(json!([agent("s1", "%3", "working")])).await;
    let (_, out) = rig.send(&key(), "s1", "after the audit").await;
    set_host(&rig.store, "online", json!([agent("s1", "%3", "idle")])).await;
    let gate = rig.state.devices.hold_followup_handoffs();
    let state = rig.state.clone();
    let task = tokio::spawn(async move { super::followup::reconcile(&state).await });
    gate.reached.notified().await;
    assert!(rig.state.devices.remove(&device_id(&rig)).unwrap());
    gate.release.notify_one();
    task.await.unwrap();
    assert_eq!(rig.sends(), 0, "never sent");
    assert!(rig
        .state
        .devices
        .followup(out["id"].as_str().unwrap())
        .is_none());
}

#[tokio::test]
async fn a_hand_off_authorized_before_a_limit_is_sent_once() {
    // Authorization and limiting take the same lock: one wins. Here the
    // hand-off was authorized (and stored as dispatching) first.
    let rig = rig(json!([agent("s1", "%3", "working")])).await;
    let (_, out) = rig.send(&key(), "s1", "authorized first").await;
    set_host(&rig.store, "online", json!([agent("s1", "%3", "idle")])).await;
    let gate = Arc::new(HandoffGate::default());
    rig.host.lock().unwrap().send_gate = Some(Arc::clone(&gate));
    let state = rig.state.clone();
    let task = tokio::spawn(async move { super::followup::reconcile(&state).await });
    gate.reached.notified().await;
    assert_eq!(stored(&rig, &out["id"])["phase"], "dispatching");
    assert!(rig.state.devices.limit(&device_id(&rig)).unwrap());
    gate.release.notify_one();
    task.await.unwrap();
    assert_eq!(rig.sends(), 1);
    assert_eq!(stored(&rig, &out["id"])["state"], "delivered");
}

#[tokio::test]
async fn a_lost_reply_is_read_back_by_its_dispatch_id() {
    let rig = rig(json!([agent("s1", "%3", "idle")])).await;
    rig.host.lock().unwrap().drop_reply = true;
    let (status, out) = rig.send(&key(), "s1", "the reply gets lost").await;
    assert_eq!(status, StatusCode::ACCEPTED, "{out}");
    assert_eq!(out["state"], "unknown", "never failed on a lost answer");
    assert!(out["request_id"].is_string());

    rig.host.lock().unwrap().drop_reply = false;
    super::followup::reconcile(&rig.state).await;
    let now = rig.get(&out["id"]).await;
    assert_eq!(now["state"], "delivered", "{now}");
    assert_eq!(
        rig.host.lock().unwrap().attempts,
        1,
        "read back, not sent again"
    );
}

#[tokio::test]
async fn an_unconfirmed_send_its_host_never_got_is_offered_again_under_its_id() {
    let rig = rig(json!([agent("s1", "%3", "idle")])).await;
    rig.host.lock().unwrap().fail_send = true;
    let (_, out) = rig.send(&key(), "s1", "lost on the way").await;
    assert_eq!(out["state"], "unknown", "{out}");
    let id = out["id"].as_str().unwrap().to_owned();

    // The host cannot be asked: it may be there, so nothing is sent.
    rig.host.lock().unwrap().get_fails = true;
    rig.reconcile_due().await;
    assert_eq!(rig.attempts(), 1, "silence is not an absence");

    // It says it has none, and the next send is lost too: still unknown,
    // and not offered on every tick.
    rig.host.lock().unwrap().get_fails = false;
    rig.reconcile_due().await;
    assert_eq!(rig.attempts(), 2);
    for _ in 0..5 {
        super::followup::reconcile(&rig.state).await;
    }
    assert_eq!(rig.attempts(), 2, "a growing wait between offers");
    let row = rig.state.devices.followup(&id).unwrap();
    assert!(row
        .next_check_at
        .is_some_and(|at| at <= row.updated_at + 600));
    assert_eq!(stored(&rig, &out["id"])["state"], "unknown");

    // The host answers: delivered once, under the first id and text.
    rig.host.lock().unwrap().fail_send = false;
    for _ in 0..3 {
        rig.reconcile_due().await;
    }
    let now = stored(&rig, &out["id"]);
    assert_eq!(now["state"], "delivered", "{now}");
    assert_eq!((rig.attempts(), rig.sends()), (3, 1));
    let host = rig.host.lock().unwrap();
    let (_, request, session) = &host.sends[0];
    assert_eq!(request.dispatch_id.as_deref(), Some(id.as_str()));
    assert!(request.body.ends_with("lost on the way"));
    assert_eq!(session.as_deref(), Some("s1"));
    drop(host);
    assert!(rig.state.devices.followup(&id).unwrap().text.is_none());
}

/// The first send may land while another is being offered, so nothing that
/// stops the other says the follow-up failed.
#[tokio::test]
async fn a_refused_second_offer_never_fails_a_follow_up_whose_first_send_landed() {
    for limited in [true, false] {
        let rig = rig(json!([agent("s1", "%3", "idle")])).await;
        rig.host.lock().unwrap().fail_send = true;
        let (_, out) = rig.send(&key(), "s1", "slow to land").await;
        assert_eq!(out["state"], "unknown", "{out}");
        rig.host.lock().unwrap().fail_send = false;
        if limited {
            // Limited between the second authorization and its signature.
            let gate = rig.state.devices.hold_followup_attestations();
            rig.state.devices.followups_due();
            let running = rig.state.clone();
            let task = tokio::spawn(async move { super::followup::reconcile(&running).await });
            gate.reached.notified().await;
            assert!(rig.state.devices.limit(&device_id(&rig)).unwrap());
            rig.state.devices.drop_followup_gates();
            gate.release.notify_one();
            task.await.unwrap();
        } else {
            rig.refuse(Some(overlap_refusal()));
            rig.reconcile_due().await;
        }
        let now = stored(&rig, &out["id"]);
        assert_eq!(now["state"], "unknown", "{now}");
        assert!(now.get("conflict").is_none_or(Value::is_null), "{now}");

        let request = out["request_id"].as_str().unwrap().to_owned();
        let mut late = mailbox_request_for(&request, "s1");
        late.dispatch_id = out["id"].as_str().map(str::to_owned);
        late.notified_at = Some(time::OffsetDateTime::now_utc());
        rig.host.lock().unwrap().requests.insert(request, late);
        rig.reconcile_due().await;
        assert_eq!(stored(&rig, &out["id"])["state"], "delivered");
        assert_eq!(rig.sends(), 0, "the first send, not another");
    }
}

/// A refusal is an answer: the ten minutes still run from the send nobody
/// confirmed, for the offers and for the follow-ups behind it.
#[tokio::test]
async fn a_refused_second_offer_does_not_extend_the_ten_minutes() {
    let rig = rig(json!([agent("s1", "%3", "idle")])).await;
    rig.host.lock().unwrap().fail_send = true;
    let (_, out) = rig.send(&key(), "s1", "lost").await;
    let id = out["id"].as_str().unwrap().to_owned();
    rig.host.lock().unwrap().fail_send = false;
    rig.state.devices.age_followups(590);
    let sent = rig.state.devices.followup(&id).unwrap().updated_at;

    rig.refuse(Some(overlap_refusal()));
    rig.reconcile_due().await;
    assert_eq!(rig.attempts(), 2);
    let row = rig.state.devices.followup(&id).unwrap();
    assert_eq!(row.updated_at, sent);
    assert!(row.next_check_at.is_some_and(|at| at <= sent + 600));
    let now = stored(&rig, &out["id"]);
    assert_eq!(now["state"], "unknown", "{now}");
    assert!(
        !now["detail"].as_str().unwrap().contains("nothing was"),
        "the first send may have been: {now}"
    );

    rig.state.devices.age_followups(20);
    rig.refuse(None);
    let (_, next) = rig.send(&key(), "s1", "the next one").await;
    assert_eq!(next["state"], "delivered", "not held any longer: {next}");
    rig.reconcile_due().await;
    assert_eq!((rig.attempts(), rig.sends()), (3, 1), "the next one only");
    assert!(rig.state.devices.followup(&id).unwrap().text.is_none());
}

/// Its ten minutes run out while the second hand-off's audit is written: a
/// later follow-up may pass it from then on, so it is not sent after all.
#[tokio::test]
async fn a_second_offer_that_outlasts_its_ten_minutes_is_not_sent() {
    let rig = rig(json!([agent("s1", "%3", "idle")])).await;
    rig.host.lock().unwrap().fail_send = true;
    let (_, out) = rig.send(&key(), "s1", "held up").await;
    rig.host.lock().unwrap().fail_send = false;
    let gate = rig.state.devices.hold_followup_handoffs();
    rig.state.devices.followups_due();
    let running = rig.state.clone();
    let task = tokio::spawn(async move { super::followup::reconcile(&running).await });
    gate.reached.notified().await;
    rig.state.devices.age_followups(11 * 60);
    rig.state.devices.drop_followup_gates();
    gate.release.notify_one();
    task.await.unwrap();
    assert_eq!(rig.attempts(), 1);
    assert_eq!(stored(&rig, &out["id"])["state"], "unknown");
}

#[tokio::test]
async fn an_unconfirmed_send_is_not_offered_again_after_ten_minutes() {
    let rig = rig(json!([agent("s1", "%3", "idle")])).await;
    rig.host.lock().unwrap().fail_send = true;
    let (_, out) = rig.send(&key(), "s1", "too old by then").await;
    let id = out["id"].as_str().unwrap().to_owned();
    rig.host.lock().unwrap().fail_send = false;
    rig.state.devices.age_followups(11 * 60);
    let aged = rig.state.devices.followup(&id).unwrap();
    assert!(aged.text.is_some());
    rig.reconcile_due().await;
    let kept = rig.state.devices.followup(&id).unwrap();
    assert!(kept.text.is_none(), "its text is dropped");
    assert_eq!(kept.updated_at, aged.updated_at, "which is not news");
    rig.reconcile_due().await;
    assert_eq!(rig.attempts(), 1, "later follow-ups may have passed it");
    assert_eq!(stored(&rig, &out["id"])["state"], "unknown");
}

#[tokio::test]
async fn an_unconfirmed_send_of_a_limited_device_is_not_sent_again_and_a_late_commit_counts() {
    let rig = rig(json!([agent("s1", "%3", "idle")])).await;
    rig.host.lock().unwrap().fail_send = true;
    let (_, out) = rig.send(&key(), "s1", "maybe sent").await;
    assert_eq!(out["state"], "unknown", "{out}");
    let request = out["request_id"].as_str().unwrap().to_owned();

    // The host says it has none, but the switch is off, then the device no
    // longer operates: still unknown, not failed, and nothing sent again.
    rig.host.lock().unwrap().fail_send = false;
    let mut off = rig.state.clone();
    off.config = Arc::new(config(false));
    super::followup::reconcile(&off).await;
    assert!(rig.state.devices.limit(&device_id(&rig)).unwrap());
    rig.reconcile_due().await;
    assert_eq!(stored(&rig, &out["id"])["state"], "unknown");
    assert_eq!(rig.host.lock().unwrap().attempts, 1, "never sent again");

    // The send commits late and the waker delivers it: read back.
    let mut late = super::followup_tests::mailbox_request_for(&request, "s1");
    late.dispatch_id = out["id"].as_str().map(str::to_owned);
    late.notified_at = Some(time::OffsetDateTime::now_utc());
    rig.host.lock().unwrap().requests.insert(request, late);
    rig.state.devices.followups_due();
    super::followup::reconcile(&rig.state).await;
    let now = stored(&rig, &out["id"]);
    assert_eq!(now["state"], "delivered", "{now}");
    assert_eq!(rig.host.lock().unwrap().attempts, 1);
}

#[tokio::test]
async fn an_unconfirmed_send_survives_a_restart_as_unknown_and_is_not_resent() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("devices.sqlite3");
    let (runtime, _store, host) = fleet(json!([agent("s1", "%3", "idle")])).await;
    host.lock().unwrap().fail_send = true;
    let devices = Devices::open(Some(path.clone())).await.unwrap();
    let state = app_state(config(true), runtime.clone(), None, Some(devices));
    let app = router(state.clone());
    let (token, _) = pair_with(&app, "phone", Some("operate"), Some("operate")).await;
    let (_, out) = call(
        &app,
        "POST",
        "/api/device/followup",
        Some(&token),
        Some(body(&key(), "s1", "before restart")),
    )
    .await;
    assert_eq!(out["state"], "unknown", "{out}");
    drop(app);
    drop(state);

    host.lock().unwrap().fail_send = false;
    let devices = Devices::open(Some(path)).await.unwrap();
    let state = app_state(config(false), runtime, None, Some(devices));
    super::followup::reconcile(&state).await;
    let now = super::followup::view(&state.devices.followup(out["id"].as_str().unwrap()).unwrap());
    assert_eq!(now["state"], "unknown", "{now}");
    assert_eq!(host.lock().unwrap().attempts, 1);
}

#[tokio::test]
async fn sends_and_read_backs_go_to_the_node_it_was_authorized_for() {
    let rig = rig(json!([agent("s1", "%3", "idle")])).await;
    // `mini` is node n-1 when the hand-off is authorized.
    set_host_node(&rig.store, "n-1", json!([agent("s1", "%3", "idle")])).await;
    {
        let mut host = rig.host.lock().unwrap();
        host.node = Some("n-1".into());
        host.deliver = false;
    }
    let (_, out) = rig.send(&key(), "s1", "to n-1").await;
    assert_eq!(out["phase"], "handed_off", "{out}");

    // The alias now leads to another machine: its answers count for
    // nothing, so the follow-up stays as it was.
    rig.host.lock().unwrap().node = Some("n-2".into());
    let request = out["request_id"].as_str().unwrap().to_owned();
    rig.host.lock().unwrap().requests.remove(&request);
    super::followup::reconcile(&rig.state).await;
    let now = stored(&rig, &out["id"]);
    assert_eq!(
        now["state"], "accepted",
        "another node's absence proves nothing: {now}"
    );
    assert_eq!(rig.host.lock().unwrap().attempts, 1);
}

#[tokio::test]
async fn a_read_back_naming_another_session_is_not_delivery() {
    let rig = rig(json!([agent("s1", "%3", "idle")])).await;
    rig.host.lock().unwrap().deliver = false;
    let (_, out) = rig.send(&key(), "s1", "only s1").await;
    let request = out["request_id"].as_str().unwrap().to_owned();
    {
        let mut host = rig.host.lock().unwrap();
        let row = host.requests.get_mut(&request).unwrap();
        row.to.agent_session_id = "s-other".into();
        row.notified_at = Some(time::OffsetDateTime::now_utc());
    }
    super::followup::reconcile(&rig.state).await;
    let now = stored(&rig, &out["id"]);
    assert_eq!(now["state"], "unknown", "{now}");
}

#[tokio::test]
async fn a_host_that_cannot_confirm_leaves_it_unknown_not_failed() {
    // Handed off, then the host has no record of it.
    let rig = rig(json!([agent("s1", "%3", "idle")])).await;
    rig.host.lock().unwrap().deliver = false;
    let same = key();
    let (_, lost) = rig.send(&same, "s1", "lost on the host").await;
    assert_eq!(lost["phase"], "handed_off");
    rig.host.lock().unwrap().requests.clear();
    super::followup::reconcile(&rig.state).await;
    let now = rig.get(&lost["id"]).await;
    assert_eq!(now["state"], "unknown", "{now}");
    assert!(now.get("reason").is_none());
    let (status, again) = rig.send(&same, "s1", "lost on the host").await;
    assert_eq!(status, StatusCode::ACCEPTED, "{again}");
    assert_eq!(again["state"], "unknown");

    // Handed off, the host stops answering and the session ends: unknown,
    // until the host says it was never read.
    // (Long enough after the unconfirmed one that it no longer goes first.)
    rig.state.devices.age_followups(11 * 60);
    let (_, quiet) = rig.send(&key(), "s1", "host goes quiet").await;
    assert_eq!(quiet["phase"], "handed_off");
    rig.host.lock().unwrap().get_fails = true;
    set_host(&rig.store, "online", json!([])).await;
    super::followup::reconcile(&rig.state).await;
    assert_eq!(rig.get(&quiet["id"]).await["state"], "unknown");
    rig.host.lock().unwrap().get_fails = false;
    // The next read-back waits its turn; here it is due.
    rig.state.devices.followups_due();
    super::followup::reconcile(&rig.state).await;
    let now = rig.get(&quiet["id"]).await;
    assert_eq!(now["state"], "failed", "{now}");
    assert_eq!(now["reason"], "session_ended");

    // No answer to the send at all: unknown at once, and it stays so.
    set_host(&rig.store, "online", json!([agent("s2", "%4", "idle")])).await;
    {
        let mut host = rig.host.lock().unwrap();
        host.drop_reply = true;
        host.get_fails = true;
    }
    let (_, silent) = rig.send(&key(), "s2", "no answers").await;
    assert_eq!(silent["state"], "unknown", "{silent}");
    rig.state.devices.age_followups(TTL + 1);
    super::followup::reconcile(&rig.state).await;
    assert_eq!(stored(&rig, &silent["id"])["state"], "unknown");
    assert!(rig
        .actions()
        .contains(&"device_followup_unknown".to_owned()));
}

#[tokio::test]
async fn a_follow_up_cut_off_before_its_audit_is_never_sent_and_fails_on_restart() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("devices.sqlite3");
    let (runtime, _store, host) = fleet(json!([agent("s1", "%3", "idle")])).await;
    let devices = Devices::open(Some(path.clone())).await.unwrap();
    let state = app_state(config(true), runtime.clone(), None, Some(devices.clone()));
    let app = router(state.clone());
    let _ = pair_with(&app, "phone", Some("operate"), Some("operate")).await;
    let device = devices.list()[0].id.clone();
    let id = uuid::Uuid::new_v4().to_string();
    let reserving: super::followup::Followup = serde_json::from_value(json!({
        "id": id, "device": device, "key": key(), "fingerprint": "f", "host": "mini",
        "session_id": "s1", "pane": "%3", "project": null, "state": "accepted",
        "phase": "reserving", "reason": null, "detail": null,
        "replacement_session_id": null, "pane_key": null, "text": "cut off",
        "text_bytes": 7, "created_at": 1, "updated_at": 1, "delivered_at": null,
        "expires_at": i64::MAX
    }))
    .unwrap();
    assert!(matches!(
        devices.reserve_followup(reserving).unwrap(),
        super::followup::Reserved::New(_)
    ));
    super::followup::reconcile(&state).await;
    assert_eq!(
        host.lock().unwrap().sends.len(),
        0,
        "not moved before its audit"
    );
    drop(app);
    drop(state);
    drop(devices);

    let devices = Devices::open(Some(path)).await.unwrap();
    let state = app_state(config(true), runtime, None, Some(devices));
    super::followup::reconcile(&state).await;
    let now = super::followup::view(&state.devices.followup(&id).unwrap());
    assert_eq!(now["state"], "failed", "{now}");
    assert_eq!(now["reason"], "audit_unavailable");
    assert_eq!(host.lock().unwrap().sends.len(), 0);
}

/// `mini` as this dashboard's own machine (still node `node-mini`).
async fn set_local_host(store: &FleetStore, agents: Value) {
    set_host(store, "online", agents).await;
    let mut host = store
        .snapshot_selected(None)
        .await
        .hosts
        .into_iter()
        .find(|host| host.alias == "mini")
        .unwrap();
    host.local = true;
    store.upsert_host(host).await;
}

#[tokio::test]
async fn a_local_session_is_reached_through_the_local_fleet_manager() {
    let rig = rig(json!([agent("s1", "%3", "idle")])).await;
    set_local_host(&rig.store, json!([agent("s1", "%3", "idle")])).await;
    rig.host.lock().unwrap().local = true;
    let (status, out) = rig.send(&key(), "s1", "local work").await;
    assert_eq!(status, StatusCode::OK, "{out}");
    assert_eq!(out["state"], "delivered");

    // Read back the same way.
    rig.host.lock().unwrap().deliver = false;
    let (_, queued) = rig.send(&key(), "s1", "read back locally").await;
    assert_eq!(queued["phase"], "handed_off", "{queued}");
    let request = queued["request_id"].as_str().unwrap().to_owned();
    rig.host
        .lock()
        .unwrap()
        .requests
        .get_mut(&request)
        .unwrap()
        .notified_at = Some(time::OffsetDateTime::now_utc());
    super::followup::reconcile(&rig.state).await;
    assert_eq!(stored(&rig, &queued["id"])["state"], "delivered");
}

#[tokio::test]
async fn a_remote_host_without_a_node_identity_is_never_sent_to() {
    let rig = rig(json!([agent("s1", "%3", "idle")])).await;
    let mut host = rig
        .store
        .snapshot_selected(None)
        .await
        .hosts
        .into_iter()
        .find(|host| host.alias == "mini")
        .unwrap();
    host.node_id = None;
    rig.store.upsert_host(host).await;
    let (_, out) = rig.send(&key(), "s1", "no identity").await;
    assert_eq!(out["state"], "failed", "{out}");
    assert_eq!(out["reason"], "host_unsupported");
    assert_eq!(rig.host.lock().unwrap().attempts, 0);
}

#[tokio::test]
async fn a_send_answered_with_another_request_is_unknown() {
    let rig = rig(json!([agent("s1", "%3", "idle")])).await;
    rig.host.lock().unwrap().ack_other = true;
    let (_, out) = rig.send(&key(), "s1", "same session, other dispatch").await;
    assert_eq!(out["state"], "unknown", "{out}");
    assert_eq!(rig.host.lock().unwrap().attempts, 1);
}

/// A rig whose dashboard has a Fleet hub key, and whose host `mini` relays
/// attested follow-ups (`capable`) and trusts this hub (`trusted`).
async fn hub_rig(agents: Value, capable: bool, trusted: bool) -> (Rig, crate::fleet::NodeId) {
    let dir = tempfile::tempdir().unwrap();
    let audit = dir.path().join("decisions.jsonl");
    let (runtime, store, host) = fleet(agents).await;
    let mut state = app_state(config(true), runtime, Some(audit.clone()), None);
    let paths =
        crate::owner_attestation::TrustPaths::in_dir(dir.path(), dir.path().join("host-id"));
    let hub_node = crate::fleet::load_or_create_node_id(&paths.node_id).unwrap();
    state.owner_trust = Some(Arc::new(paths));
    hub_host(&store, &hub_node, capable, trusted).await;
    let app = router(state.clone());
    let (token, _) = pair_with(&app, "phone", Some("operate"), Some("operate")).await;
    (
        Rig {
            state,
            app,
            store,
            host,
            token,
            audit,
            _dir: dir,
        },
        hub_node,
    )
}

/// Make `mini` relay attested follow-ups (`capable`) and trust `hub`.
async fn hub_host(
    store: &crate::fleet::FleetStore,
    hub: &crate::fleet::NodeId,
    capable: bool,
    trusted: bool,
) {
    let mut mini = store
        .snapshot_selected(None)
        .await
        .hosts
        .into_iter()
        .find(|host| host.alias == "mini")
        .unwrap();
    if capable {
        mini.capabilities
            .push(crate::owner_attestation::FLEET_FOLLOWUP_CAPABILITY.to_owned());
    }
    if trusted {
        mini.trusted_hubs.push(hub.clone());
    }
    store.upsert_host(mini).await;
}

#[tokio::test]
async fn a_host_that_trusts_this_hub_gets_the_owners_signed_followup() {
    use base64::Engine as _;
    use p256::ecdsa::signature::Verifier as _;
    let (rig, hub_node) = hub_rig(json!([agent("s1", "%3", "idle")]), true, true).await;
    let (status, out) = rig.send(&key(), "s1", "push the branch").await;
    assert_eq!(status, StatusCode::OK, "{out}");
    assert_eq!(out["state"], "delivered");
    assert_eq!(out["provenance"], "verified");
    assert_eq!(rig.sends(), 0, "never also sent unverified");
    let host = rig.host.lock().unwrap();
    let (pane, input, attestation) = &host.attested[0];
    assert_eq!(pane.pane_id, "%3");
    assert_eq!(input.session, "s1");
    assert_eq!(input.text, "push the branch");
    assert_eq!(Some(input.dispatch_id.as_str()), out["id"].as_str());
    // Signed by this hub's key, for that host, that session and that text.
    let b64 = base64::engine::general_purpose::URL_SAFE_NO_PAD;
    let payload = b64.decode(&attestation.payload).unwrap();
    let claims: crate::owner_attestation::Claims = serde_json::from_slice(&payload).unwrap();
    assert_eq!(claims.issuer_node, hub_node);
    assert_eq!(claims.audience_node.as_str(), "node-mini");
    assert_eq!(claims.session.as_deref(), Some("s1"));
    assert_eq!(claims.scope, "operate");
    assert!(claims.device_label.starts_with("app:phone#"));
    assert_eq!(
        claims.content_sha256,
        crate::owner_attestation::content_digest("push the branch")
    );
    let paths = rig.state.owner_trust.as_deref().unwrap();
    let public = std::fs::read_to_string(paths.hub_public_key()).unwrap();
    let key = p256::ecdsa::VerifyingKey::from_sec1_bytes(
        &base64::engine::general_purpose::STANDARD
            .decode(public.trim())
            .unwrap(),
    )
    .unwrap();
    let signature =
        p256::ecdsa::Signature::from_slice(&b64.decode(&attestation.sig).unwrap()).unwrap();
    key.verify(&payload, &signature).unwrap();
}

#[tokio::test]
async fn a_host_that_cannot_verify_or_does_not_trust_gets_it_unverified() {
    for (capable, trusted, why) in [
        (false, true, "host_unsupported"),
        (true, false, "hub_not_trusted"),
    ] {
        let (rig, _) = hub_rig(json!([agent("s1", "%3", "idle")]), capable, trusted).await;
        let (status, out) = rig.send(&key(), "s1", "run the linter").await;
        assert_eq!(status, StatusCode::OK, "{out}");
        assert_eq!(out["provenance"], "unverified");
        assert_eq!(out["provenance_reason"], why);
        assert_eq!(rig.sends(), 1);
        assert!(rig.host.lock().unwrap().attested.is_empty());
    }
}

#[tokio::test]
async fn a_refused_attestation_is_unknown_and_never_resent_unverified() {
    let (rig, _) = hub_rig(json!([agent("s1", "%3", "idle")]), true, true).await;
    rig.host.lock().unwrap().refuse_attestation = true;
    let (_, out) = rig.send(&key(), "s1", "push the branch").await;
    assert_eq!(out["state"], "unknown", "{out}");
    assert_eq!(out["provenance"], "pending");
    super::followup::reconcile(&rig.state).await;
    assert_eq!(rig.sends(), 0, "no unverified fallback");
    assert_eq!(rig.host.lock().unwrap().attested.len(), 0);
}

#[tokio::test]
async fn a_receipt_without_the_matching_stamp_is_not_called_verified() {
    let (rig, _) = hub_rig(json!([agent("s1", "%3", "idle")]), true, true).await;
    rig.host.lock().unwrap().drop_stamp = true;
    let (status, out) = rig.send(&key(), "s1", "push the branch").await;
    assert_eq!(status, StatusCode::OK, "{out}");
    assert_eq!(out["provenance"], "unverified");
    assert_eq!(out["provenance_reason"], "host_did_not_record");
}

#[tokio::test]
async fn a_device_limited_after_authorization_sends_no_attested_followup() {
    let (rig, hub) = hub_rig(json!([agent("s1", "%3", "working")]), true, true).await;
    let (_, out) = rig.send(&key(), "s1", "authorized, then limited").await;
    set_host(&rig.store, "online", json!([agent("s1", "%3", "idle")])).await;
    hub_host(&rig.store, &hub, true, true).await;
    let gate = rig.state.devices.hold_followup_attestations();
    let state = rig.state.clone();
    let task = tokio::spawn(async move { super::followup::reconcile(&state).await });
    gate.reached.notified().await;
    assert_eq!(stored(&rig, &out["id"])["phase"], "dispatching");
    assert!(rig.state.devices.limit(&device_id(&rig)).unwrap());
    gate.release.notify_one();
    task.await.unwrap();
    assert_eq!(rig.sends(), 0, "never sent unverified");
    assert!(rig.host.lock().unwrap().attested.is_empty(), "never signed");
    let now = stored(&rig, &out["id"]);
    assert_eq!(now["state"], "failed", "{now}");
    assert_eq!(now["reason"], "revoked");
}

#[tokio::test]
async fn a_hub_enrolled_while_connected_is_seen_before_the_send() {
    let (rig, hub) = hub_rig(json!([agent("s1", "%3", "idle")]), true, false).await;
    rig.host.lock().unwrap().trust_on_refresh = Some(hub);
    let (status, out) = rig.send(&key(), "s1", "after enrolment").await;
    assert_eq!(status, StatusCode::OK, "{out}");
    assert_eq!(out["provenance"], "verified", "{out}");
    assert_eq!(rig.sends(), 0);
    assert_eq!(rig.host.lock().unwrap().refreshes, 1);
}

#[tokio::test]
async fn a_device_limited_after_authorization_sends_no_unverified_followup() {
    let (rig, hub) = hub_rig(json!([agent("s1", "%3", "working")]), false, false).await;
    let (_, out) = rig.send(&key(), "s1", "authorized, then limited").await;
    set_host(&rig.store, "online", json!([agent("s1", "%3", "idle")])).await;
    hub_host(&rig.store, &hub, false, false).await;
    let gate = rig.state.devices.hold_followup_attestations();
    let state = rig.state.clone();
    let task = tokio::spawn(async move { super::followup::reconcile(&state).await });
    gate.reached.notified().await;
    assert!(rig.state.devices.limit(&device_id(&rig)).unwrap());
    gate.release.notify_one();
    task.await.unwrap();
    assert_eq!(rig.sends(), 0, "never sent");
    assert_eq!(stored(&rig, &out["id"])["reason"], "revoked");
}

#[tokio::test]
async fn a_recovered_followup_is_verified_by_the_hosts_stamp() {
    let (rig, hub) = hub_rig(json!([agent("s1", "%3", "idle")]), true, true).await;
    let (_, out) = rig.send(&key(), "s1", "committed before a restart").await;
    let id = out["id"].as_str().unwrap();
    // As stored before the send's outcome: no provenance recorded yet.
    let mut recovered = rig.state.devices.followup(id).unwrap();
    recovered.provenance = None;
    let request = rig.host.lock().unwrap().requests[&format!("dispatch-{id}")].clone();
    super::followup::confirm_provenance(&mut recovered, &request, Some(&hub));
    assert_eq!(
        recovered.provenance,
        Some(super::followup::Provenance::Verified)
    );
    // Another hub's stamp proves nothing.
    recovered.provenance = None;
    let other = crate::fleet::NodeId::generate();
    super::followup::confirm_provenance(&mut recovered, &request, Some(&other));
    assert_eq!(recovered.provenance, None);
}

#[tokio::test]
async fn a_stale_alias_of_the_same_node_does_not_decide_the_route() {
    let (rig, _) = hub_rig(json!([agent("s1", "%3", "idle")]), true, true).await;
    // An older alias of the same machine, offline, from before enrolment.
    let mut stale = rig
        .store
        .snapshot_selected(None)
        .await
        .hosts
        .into_iter()
        .find(|host| host.alias == "mini")
        .unwrap();
    stale.alias = "a-old-mini".into();
    stale.trusted_hubs.clear();
    stale.state = crate::fleet::FleetHostState::Offline;
    rig.store.upsert_host(stale).await;
    let (status, out) = rig.send(&key(), "s1", "to the live alias").await;
    assert_eq!(status, StatusCode::OK, "{out}");
    assert_eq!(out["provenance"], "verified", "{out}");
}

// ---------------------------------------------------------------------------
// Waiting on another agent's hold (a definite path-overlap refusal).

impl Rig {
    fn attempts(&self) -> usize {
        self.host.lock().unwrap().attempts
    }

    fn refuse(&self, error: Option<String>) {
        self.host.lock().unwrap().refuse = error;
    }

    /// Advance every open follow-up once, after any wait is over.
    async fn reconcile_due(&self) {
        self.state.devices.followups_due();
        super::followup::reconcile(&self.state).await;
    }

    /// A follow-up the host refused once for another agent's hold.
    async fn waiting(&self, key: &str, text: &str) -> Value {
        self.refuse(Some(overlap_refusal()));
        let (status, out) = self.send(key, "s1", text).await;
        assert_eq!(status, StatusCode::ACCEPTED, "{out}");
        assert_eq!(out["phase"], "waiting_on_conflict", "{out}");
        out
    }
}

#[tokio::test]
async fn an_overlap_refusal_waits_and_is_delivered_exactly_once_after_the_hold_ends() {
    let rig = rig(json!([agent("s1", "%3", "idle")])).await;
    let same = key();
    let out = rig.waiting(&same, "commit and open a PR").await;
    assert_eq!(out["state"], "accepted");
    assert_eq!(out["conflict"]["attempts"], 1);
    assert!(out["conflict"]["next_retry_at"].is_string(), "{out}");
    assert!(out["conflict"]["waiting_since"].is_string(), "{out}");
    assert!(out["expires_at"].is_string(), "{out}");
    assert!(out.get("reason").is_none());
    assert!(out["detail"]
        .as_str()
        .unwrap()
        .contains("same idempotency_key"));
    // The device never sees the other agent's request or its paths.
    let shown = out.to_string();
    assert!(
        !shown.contains("req_hidden_7") && !shown.contains("/w/api"),
        "{shown}"
    );
    assert!(!rig
        .audit()
        .iter()
        .any(|line| line.to_string().contains("req_hidden_7")));

    // Before its wait is over nothing is offered, whatever the device asks.
    for _ in 0..5 {
        super::followup::reconcile(&rig.state).await;
    }
    assert_eq!(rig.get(&out["id"]).await["phase"], "waiting_on_conflict");
    let (_, again) = rig.send(&same, "s1", "commit and open a PR").await;
    assert_eq!(again["id"], out["id"], "the same key is the same follow-up");
    assert_eq!(rig.attempts(), 1);

    // Still held when its wait is over: refused again, waits longer.
    rig.reconcile_due().await;
    assert_eq!(rig.attempts(), 2);
    let now = stored(&rig, &out["id"]);
    assert_eq!(now["phase"], "waiting_on_conflict", "{now}");
    assert_eq!(now["conflict"]["attempts"], 2);
    assert_eq!(
        now["conflict"]["waiting_since"],
        out["conflict"]["waiting_since"]
    );

    // The hold ends: delivered once, under its first id and text, to s1.
    rig.refuse(None);
    rig.reconcile_due().await;
    let now = stored(&rig, &out["id"]);
    assert_eq!(now["state"], "delivered", "{now}");
    for _ in 0..3 {
        rig.reconcile_due().await;
    }
    assert_eq!(rig.attempts(), 3);
    assert_eq!(rig.sends(), 1, "exactly one delivery");
    let host = rig.host.lock().unwrap();
    let (_, request, session) = &host.sends[0];
    assert_eq!(request.dispatch_id.as_deref(), out["id"].as_str());
    assert!(request.body.contains("commit and open a PR"));
    assert!(!request.allow_path_overlap, "never overrides the hold");
    assert_eq!(session.as_deref(), Some("s1"));
    drop(host);
    let actions = rig.actions();
    assert_eq!(
        actions
            .iter()
            .filter(|a| *a == "device_followup_waiting_on_conflict")
            .count(),
        2,
        "{actions:?}"
    );
    assert_eq!(actions.last().unwrap(), "device_followup_delivered");
}

#[tokio::test]
async fn refusals_are_read_by_their_type_and_old_hosts_are_understood() {
    let rig = rig(json!([
        agent("s1", "%3", "idle"),
        agent("s2", "%4", "idle")
    ]))
    .await;
    // A relay that predates the typed code: the same definite refusal.
    rig.refuse(Some(legacy_overlap_refusal()));
    let (_, legacy) = rig.send(&key(), "s1", "from an old host").await;
    assert_eq!(legacy["phase"], "waiting_on_conflict", "{legacy}");
    assert!(!legacy.to_string().contains("req_hidden_7"));
    rig.refuse(None);
    rig.reconcile_due().await;
    assert_eq!(stored(&rig, &legacy["id"])["state"], "delivered");
    assert_eq!(rig.attempts(), 2);

    // No reservation at all is definite too, and not worth waiting on.
    rig.refuse(Some(
        crate::collaboration::refusal::SendRefusal::ExecuteUnreserved
            .fleet_error("sending collaboration request: execute request refused: no folder"),
    ));
    let (status, unreserved) = rig.send(&key(), "s2", "unreserved").await;
    assert_eq!(status, StatusCode::CONFLICT, "{unreserved}");
    assert_eq!(unreserved["reason"], "host_refused");
    rig.reconcile_due().await;
    assert_eq!(stored(&rig, &unreserved["id"])["state"], "failed");
    assert_eq!(rig.attempts(), 3);

    // The words of a refusal anywhere but at the start prove nothing: the
    // send may have landed, so it is unknown until the host says it has none.
    rig.refuse(Some(format!(
        "fleet command timed out after 20s; {}",
        legacy_overlap_refusal()
    )));
    let (_, timed_out) = rig.send(&key(), "s2", "maybe landed").await;
    assert_eq!(timed_out["state"], "unknown", "{timed_out}");
    assert!(
        !timed_out.to_string().contains("req_hidden_7")
            && !timed_out.to_string().contains("/w/api"),
        "the host's words never reach the device: {timed_out}"
    );
    rig.refuse(None);
    rig.reconcile_due().await;
    assert_eq!(stored(&rig, &timed_out["id"])["state"], "delivered");
    assert_eq!(rig.attempts(), 5);
}

#[tokio::test]
async fn a_conflict_wait_ends_on_revocation() {
    let rig = rig(json!([agent("s1", "%3", "idle")])).await;
    let out = rig.waiting(&key(), "revoked while waiting").await;
    assert!(rig.state.devices.limit(&device_id(&rig)).unwrap());
    rig.refuse(None);
    rig.reconcile_due().await;
    let now = stored(&rig, &out["id"]);
    assert_eq!(now["state"], "failed", "{now}");
    assert_eq!(now["reason"], "revoked");
    assert_eq!(
        rig.attempts(),
        1,
        "authorization is rechecked before a retry"
    );
    let row = rig
        .state
        .devices
        .followup(out["id"].as_str().unwrap())
        .unwrap();
    assert!(row.text.is_none(), "the text is dropped once it fails");
}

#[tokio::test]
async fn a_conflict_wait_ends_when_the_session_is_replaced() {
    let rig = rig(json!([agent("s1", "%3", "idle")])).await;
    let out = rig.waiting(&key(), "replaced while waiting").await;
    rig.refuse(None);
    set_host(&rig.store, "online", json!([agent("s9", "%3", "idle")])).await;
    rig.reconcile_due().await;
    let now = stored(&rig, &out["id"]);
    assert_eq!(now["reason"], "session_replaced", "{now}");
    assert_eq!(now["handoff"]["replacement_session_id"], "s9");
    assert_eq!(rig.attempts(), 1, "never sent to the new session");
}

#[tokio::test]
async fn a_conflict_wait_expires_at_the_original_deadline() {
    let rig = rig(json!([agent("s1", "%3", "idle")])).await;
    let out = rig.waiting(&key(), "held too long").await;
    rig.state.devices.age_followups(TTL + 1);
    super::followup::reconcile(&rig.state).await;
    let now = stored(&rig, &out["id"]);
    assert_eq!(now["reason"], "expired", "{now}");
    assert!(now["detail"].as_str().unwrap().contains("held the files"));
    assert!(!now.to_string().contains("/w/api"));
    assert_eq!(rig.attempts(), 1);
}

#[tokio::test]
async fn a_conflict_wait_is_offered_again_only_to_the_same_machine() {
    let rig = rig(json!([agent("s1", "%3", "idle")])).await;
    let out = rig.waiting(&key(), "only to node-mini").await;
    rig.refuse(None);
    // The alias now leads to another machine, which would take it.
    set_host_node(&rig.store, "node-other", json!([agent("s1", "%3", "idle")])).await;
    rig.host.lock().unwrap().node = Some("node-other".into());
    rig.reconcile_due().await;
    let now = stored(&rig, &out["id"]);
    assert_eq!(now["reason"], "host_refused", "{now}");
    assert_eq!(rig.attempts(), 1);
}

#[tokio::test]
async fn follow_ups_to_one_session_keep_their_order_through_a_conflict() {
    let rig = rig(json!([agent("s1", "%3", "idle")])).await;
    let first = rig.waiting(&key(), "first").await;
    // The hold ends, but the first one's wait is not over: the second, to
    // the same session, does not overtake it.
    rig.refuse(None);
    let (_, second) = rig.send(&key(), "s1", "second").await;
    assert_eq!(second["phase"], "queued_until_idle", "{second}");
    assert!(second["detail"]
        .as_str()
        .unwrap()
        .contains("earlier follow-up"));
    super::followup::reconcile(&rig.state).await;
    assert_eq!(rig.attempts(), 1);

    rig.reconcile_due().await;
    assert_eq!(stored(&rig, &first["id"])["state"], "delivered");
    rig.reconcile_due().await;
    assert_eq!(stored(&rig, &second["id"])["state"], "delivered");
    let host = rig.host.lock().unwrap();
    let bodies: Vec<_> = host.sends.iter().map(|(_, r, _)| r.body.clone()).collect();
    assert_eq!(bodies.len(), 2);
    assert!(
        bodies[0].ends_with("first") && bodies[1].ends_with("second"),
        "{bodies:?}"
    );
}

#[tokio::test]
async fn a_conflict_wait_survives_a_restart_and_is_delivered_once() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("devices.sqlite3");
    let (runtime, _store, host) = fleet(json!([agent("s1", "%3", "idle")])).await;
    host.lock().unwrap().refuse = Some(overlap_refusal());
    let devices = Devices::open(Some(path.clone())).await.unwrap();
    let state = app_state(config(true), runtime.clone(), None, Some(devices));
    let app = router(state.clone());
    let (token, _) = pair_with(&app, "phone", Some("operate"), Some("operate")).await;
    let (_, out) = call(
        &app,
        "POST",
        "/api/device/followup",
        Some(&token),
        Some(body(&key(), "s1", "across a restart")),
    )
    .await;
    assert_eq!(out["phase"], "waiting_on_conflict", "{out}");
    drop(app);
    drop(state);

    host.lock().unwrap().refuse = None;
    let devices = Devices::open(Some(path)).await.unwrap();
    let state = app_state(config(true), runtime, None, Some(devices));
    let id = out["id"].as_str().unwrap();
    let kept = super::followup::view(&state.devices.followup(id).unwrap());
    assert_eq!(kept["phase"], "waiting_on_conflict", "{kept}");
    state.devices.followups_due();
    super::followup::reconcile(&state).await;
    let now = super::followup::view(&state.devices.followup(id).unwrap());
    assert_eq!(now["state"], "delivered", "{now}");
    let host = host.lock().unwrap();
    assert_eq!(host.attempts, 2);
    assert_eq!(host.sends.len(), 1);
    assert!(host.sends[0].1.body.ends_with("across a restart"));
}

/// tendd stops after a retry was stored as dispatching and before the
/// host's answer was recorded. Whether the host refused or took it, it is
/// never sent again, only read back.
async fn cut_off_mid_retry(host_takes_it: bool) -> (Value, usize, usize) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("devices.sqlite3");
    let (runtime, _store, host) = fleet(json!([agent("s1", "%3", "idle")])).await;
    host.lock().unwrap().refuse = Some(overlap_refusal());
    let devices = Devices::open(Some(path.clone())).await.unwrap();
    let state = app_state(config(true), runtime.clone(), None, Some(devices));
    let app = router(state.clone());
    let (token, _) = pair_with(&app, "phone", Some("operate"), Some("operate")).await;
    let (_, out) = call(
        &app,
        "POST",
        "/api/device/followup",
        Some(&token),
        Some(body(&key(), "s1", "cut off")),
    )
    .await;
    assert_eq!(out["phase"], "waiting_on_conflict", "{out}");
    let id = out["id"].as_str().unwrap().to_owned();

    let gate = Arc::new(HandoffGate::default());
    host.lock().unwrap().send_gate = Some(Arc::clone(&gate));
    state.devices.followups_due();
    let running = state.clone();
    let task = tokio::spawn(async move { super::followup::reconcile(&running).await });
    gate.reached.notified().await;
    assert_eq!(
        super::followup::view(&state.devices.followup(&id).unwrap())["phase"],
        "dispatching"
    );
    // tendd stops here; the host then answers a send nobody hears.
    task.abort();
    let _ = task.await;
    drop(app);
    drop(state);
    {
        let mut host = host.lock().unwrap();
        host.send_gate = None;
        if host_takes_it {
            host.refuse = None;
        }
    }
    gate.release.notify_one();

    let devices = Devices::open(Some(path)).await.unwrap();
    let state = app_state(config(true), runtime, None, Some(devices));
    host.lock().unwrap().refuse = None;
    for _ in 0..3 {
        state.devices.followups_due();
        super::followup::reconcile(&state).await;
    }
    let now = super::followup::view(&state.devices.followup(&id).unwrap());
    let host = host.lock().unwrap();
    (now, host.attempts, host.sends.len())
}

#[tokio::test]
async fn a_retry_cut_off_mid_send_is_never_sent_again() {
    // The host refused it: unknown (the host has no record), not resent.
    let (now, attempts, sends) = cut_off_mid_retry(false).await;
    assert_eq!(now["state"], "unknown", "{now}");
    assert_eq!((attempts, sends), (2, 0), "never sent a third time");
    // The host took it: read back as delivered, once.
    let (now, attempts, sends) = cut_off_mid_retry(true).await;
    assert_eq!(now["state"], "delivered", "{now}");
    assert_eq!((attempts, sends), (2, 1));
}

#[tokio::test]
async fn an_unknown_follow_up_is_not_asked_about_every_tick() {
    let rig = rig(json!([agent("s1", "%3", "idle")])).await;
    rig.host.lock().unwrap().fail_send = true;
    let (_, out) = rig.send(&key(), "s1", "never reached the host").await;
    assert_eq!(out["state"], "unknown", "{out}");
    rig.host.lock().unwrap().get_fails = true;
    let before = stored(&rig, &out["id"]);
    for _ in 0..20 {
        super::followup::reconcile(&rig.state).await;
        let _ = rig.get(&out["id"]).await;
    }
    assert_eq!(
        rig.host.lock().unwrap().gets,
        1,
        "read back once, then after a growing wait"
    );
    let row = rig
        .state
        .devices
        .followup(out["id"].as_str().unwrap())
        .unwrap();
    assert!(row.next_check_at.is_some_and(|at| at > row.updated_at));
    // Rescheduling is not news: how long it is still asked about holds.
    assert_eq!(stored(&rig, &out["id"])["updated_at"], before["updated_at"]);
    assert_eq!(rig.attempts(), 1);
}

#[tokio::test]
async fn a_later_follow_up_waits_a_while_behind_an_unconfirmed_one() {
    let rig = rig(json!([agent("s1", "%3", "idle")])).await;
    rig.host.lock().unwrap().fail_send = true;
    let (_, first) = rig.send(&key(), "s1", "first, unconfirmed").await;
    assert_eq!(first["state"], "unknown", "{first}");
    rig.host.lock().unwrap().fail_send = false;
    // It may still commit late: the next one does not overtake it yet.
    let (_, second) = rig.send(&key(), "s1", "second").await;
    assert_eq!(second["phase"], "queued_until_idle", "{second}");
    assert_eq!(rig.attempts(), 1);
    // Not for good: after a while the queue moves on.
    rig.state.devices.age_followups(11 * 60);
    rig.reconcile_due().await;
    assert_eq!(stored(&rig, &second["id"])["state"], "delivered");
    assert_eq!(rig.attempts(), 2);
}

/// A conflict wait is stored so that a tendd that predates it fails it at
/// start (`reserving`: never sent) rather than sending it as an ordinary
/// queued follow-up to whatever machine the host name reaches then; this
/// tendd reads it back as waiting.
#[tokio::test]
async fn a_stored_conflict_wait_is_never_sent_by_an_older_tendd() {
    let rig = rig(json!([agent("s1", "%3", "idle")])).await;
    let out = rig.waiting(&key(), "stored safely").await;
    let row = rig
        .state
        .devices
        .followup(out["id"].as_str().unwrap())
        .unwrap();
    let stored: Value = serde_json::to_value(row.stored().as_ref()).unwrap();
    assert_eq!(stored["phase"], "reserving", "{stored}");
    let back: super::followup::Followup = serde_json::from_value(stored).unwrap();
    assert_eq!(back.loaded(), row);
}

/// A relay that just reconnected holds an empty placeholder until its first
/// snapshot: a waiting follow-up does not take that as its session ending.
#[tokio::test]
async fn a_reconnecting_host_does_not_end_a_conflict_wait() {
    let rig = rig(json!([agent("s1", "%3", "idle")])).await;
    let out = rig.waiting(&key(), "across a reconnect").await;
    let mut host = rig
        .store
        .snapshot_selected(None)
        .await
        .hosts
        .into_iter()
        .find(|host| host.alias == "mini")
        .unwrap();
    let remote = host.remote.as_mut().unwrap();
    remote.revision = 0;
    remote.agents.clear();
    remote.panes.clear();
    rig.store.upsert_host(host).await;
    rig.reconcile_due().await;
    let now = stored(&rig, &out["id"]);
    assert_eq!(now["state"], "accepted", "{now}");
    assert_eq!(rig.attempts(), 1);
    rig.refuse(None);
    set_host(&rig.store, "online", json!([agent("s1", "%3", "idle")])).await;
    rig.reconcile_due().await;
    assert_eq!(stored(&rig, &out["id"])["state"], "delivered");
}

#[tokio::test]
async fn an_attested_followup_refused_for_a_hold_waits_and_is_signed_afresh() {
    let (rig, _) = hub_rig(json!([agent("s1", "%3", "idle")]), true, true).await;
    rig.refuse(Some(overlap_refusal()));
    let (status, out) = rig.send(&key(), "s1", "after their hold").await;
    assert_eq!(status, StatusCode::ACCEPTED, "{out}");
    assert_eq!(out["phase"], "waiting_on_conflict", "{out}");
    assert!(
        out.get("provenance").is_none(),
        "nothing pending while it waits: {out}"
    );
    assert_eq!(rig.host.lock().unwrap().attested_refused, 1);

    rig.refuse(None);
    rig.reconcile_due().await;
    let now = stored(&rig, &out["id"]);
    assert_eq!(now["state"], "delivered", "{now}");
    assert_eq!(now["provenance"], "verified", "{now}");
    assert_eq!(rig.sends(), 0, "never sent unverified");
    assert_eq!(rig.host.lock().unwrap().attested.len(), 1);
}

#[tokio::test]
async fn a_device_limited_while_its_attested_followup_waits_sends_nothing() {
    let (rig, _) = hub_rig(json!([agent("s1", "%3", "idle")]), true, true).await;
    rig.refuse(Some(overlap_refusal()));
    let (_, out) = rig.send(&key(), "s1", "after their hold").await;
    assert_eq!(out["phase"], "waiting_on_conflict", "{out}");
    rig.refuse(None);
    assert!(rig.state.devices.limit(&device_id(&rig)).unwrap());
    rig.reconcile_due().await;
    let now = stored(&rig, &out["id"]);
    assert_eq!(now["reason"], "revoked", "{now}");
    assert!(rig.host.lock().unwrap().attested.is_empty());
    assert_eq!(rig.sends(), 0);
}

fn instruction(work: &str, session: &str, revision: u32, epoch: u32) -> Value {
    let mut request = body(&key(), session, "check this change");
    request["work"] = json!({"id":work,"revision":revision,"owner_epoch":epoch});
    request
}

#[tokio::test]
async fn work_claim_is_atomic_across_devices_and_never_redirects() {
    let rig = rig(json!([
        agent("s1", "%3", "idle"),
        agent("s2", "%4", "idle")
    ]))
    .await;
    let (other, _) = pair_with(&rig.app, "tablet", Some("operate"), Some("operate")).await;
    let work = key();
    let a = instruction(&work, "s1", 1, 1);
    let b = instruction(&work, "s2", 1, 1);
    let send = |token, value| {
        call(
            &rig.app,
            "POST",
            "/api/device/followup",
            Some(token),
            Some(value),
        )
    };
    let (left, right) = tokio::join!(send(&rig.token, a.clone()), send(&other, b.clone()));
    let (winner, loser, token, original, target) = if left.0.is_success() {
        (left, right, &rig.token, a, "s2")
    } else {
        (right, left, &other, b, "s1")
    };
    assert_eq!(winner.0, StatusCode::OK, "{winner:?}");
    assert_eq!(winner.1["work"], original["work"]);
    assert_eq!(loser.0, StatusCode::CONFLICT);
    assert!(!loser
        .1
        .to_string()
        .contains(winner.1["id"].as_str().unwrap()));
    assert_eq!(
        send(token, instruction(&work, target, 2, 2)).await.0,
        StatusCode::CONFLICT
    );
    assert_eq!(send(token, original.clone()).await.1["id"], winner.1["id"]);
    let mut changed = original;
    changed["work"]["id"] = json!(key());
    assert_eq!(send(token, changed).await.0, StatusCode::CONFLICT);
    assert_eq!(rig.sends(), 1);
    assert_eq!(
        send(token, instruction(&key(), target, 1, 1)).await.0,
        StatusCode::OK
    );
}

#[tokio::test]
async fn work_handoff_waits_for_earlier_revisions_too() {
    let rig = rig(json!([
        agent("s1", "%3", "idle"),
        agent("s2", "%4", "idle")
    ]))
    .await;
    let work = key();
    let send = |value| {
        call(
            &rig.app,
            "POST",
            "/api/device/followup",
            Some(&rig.token),
            Some(value),
        )
    };
    let (_, first) = send(instruction(&work, "s1", 1, 1)).await;
    let (_, second) = send(instruction(&work, "s1", 2, 1)).await;
    let close = |receipt: &Value| {
        let mut row = rig
            .state
            .devices
            .followup(receipt["id"].as_str().unwrap())
            .unwrap();
        row.outcome.closed = Some(crate::collaboration::RequestStatus::Cancelled);
        rig.state.devices.put_followup(&row);
    };
    close(&second);
    let next = instruction(&work, "s2", 3, 2);
    assert_eq!(send(next.clone()).await.0, StatusCode::CONFLICT);
    close(&first);
    assert_eq!(send(next).await.0, StatusCode::OK);
}

#[tokio::test]
async fn work_epoch_changes_only_after_confirmed_end_and_survives_restart() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("devices.sqlite3");
    let (runtime, store, host) = fleet(json!([
        agent("s1", "%3", "working"),
        agent("s2", "%4", "idle")
    ]))
    .await;
    let work = key();
    let first = instruction(&work, "s1", 1, 1);
    let (token, id) = {
        let devices = Devices::open(Some(path.clone())).await.unwrap();
        let app = router(app_state(
            config(true),
            runtime.clone(),
            None,
            Some(devices),
        ));
        let (token, _) = pair_with(&app, "phone", Some("operate"), Some("operate")).await;
        let (status, out) = call(
            &app,
            "POST",
            "/api/device/followup",
            Some(&token),
            Some(first.clone()),
        )
        .await;
        assert_eq!(status, StatusCode::ACCEPTED, "{out}");
        (token, out["id"].clone())
    };
    let devices = Devices::open(Some(path)).await.unwrap();
    let state = app_state(config(true), runtime, None, Some(devices));
    let app = router(state.clone());
    let send = |value| {
        call(
            &app,
            "POST",
            "/api/device/followup",
            Some(&token),
            Some(value),
        )
    };
    let next = instruction(&work, "s2", 2, 2);
    assert_eq!(send(next.clone()).await.0, StatusCode::CONFLICT);
    set_host(&store, "online", json!([agent("s2", "%4", "idle")])).await;
    super::followup::reconcile(&state).await;
    assert_eq!(
        send(instruction(&work, "s2", 2, 1)).await.0,
        StatusCode::CONFLICT
    );
    let (status, out) = send(next).await;
    assert_eq!(status, StatusCode::OK, "{out}");
    assert_eq!(send(first).await.1["id"], id);
    assert_eq!(
        send(instruction(&work, "s1", 3, 1)).await.0,
        StatusCode::CONFLICT
    );
    assert_eq!(
        send(instruction(&work, "s2", 2, 2)).await.0,
        StatusCode::CONFLICT
    );
    assert_eq!(host.lock().unwrap().sends.len(), 1);
}

#[tokio::test]
async fn work_unknown_prevents_transfer_and_legacy_duplicate_stays_unsent() {
    let rig = rig(json!([
        agent("s1", "%3", "idle"),
        agent("s2", "%4", "idle")
    ]))
    .await;
    rig.host.lock().unwrap().drop_reply = true;
    let work = key();
    let send = |value| {
        call(
            &rig.app,
            "POST",
            "/api/device/followup",
            Some(&rig.token),
            Some(value),
        )
    };
    assert_eq!(
        send(instruction(&work, "s1", 1, 1)).await.1["state"],
        "unknown"
    );
    assert_eq!(
        send(instruction(&work, "s2", 2, 2)).await.0,
        StatusCode::CONFLICT
    );
    assert_eq!(
        rig.send(&key(), "s2", "check this change").await.0,
        StatusCode::CONFLICT
    );
    assert_eq!(rig.attempts(), 1);
}

#[tokio::test]
async fn work_release_rechecks_conflicts_and_board_only_shows_own_receipts() {
    let rig = rig(json!([
        agent("s1", "%3", "idle"),
        agent("s2", "%4", "idle")
    ]))
    .await;
    let work = key();
    let (_, receipt) = call(
        &rig.app,
        "POST",
        "/api/device/followup",
        Some(&rig.token),
        Some(instruction(&work, "s2", 1, 1)),
    )
    .await;
    let mine = device_id(&rig);
    let board = rig.state.devices.work_board(&mine);
    assert_eq!(board["items"][0]["pending"], 1);
    assert_eq!(board["items"][0]["work"]["id"], work);
    assert!(!board.to_string().contains("check this change"));
    assert_eq!(rig.state.devices.work_board("other")["total"], 0);
    let waiting = rig.waiting(&key(), "another change").await;
    rig.refuse(None);
    let id = receipt["id"].as_str().unwrap();
    let mut row = rig.state.devices.followup(id).unwrap();
    row.outcome.closed = Some(crate::collaboration::RequestStatus::Cancelled);
    rig.state.devices.put_followup(&row);
    assert_eq!(
        rig.state.devices.work_board(&mine)["items"][0]["pending"],
        0
    );
    super::followup::reconcile(&rig.state).await;
    assert_eq!(stored(&rig, &waiting["id"])["state"], "delivered");
}

#[tokio::test]
async fn work_recent_completion_guards_exact_repeats_but_allows_retries() {
    use crate::collaboration::RequestStatus;
    for (status, age, expected) in [
        (RequestStatus::Completed, 20, StatusCode::CONFLICT),
        (RequestStatus::Completed, 601, StatusCode::OK),
        (RequestStatus::Failed, 20, StatusCode::OK),
    ] {
        let rig = rig(json!([
            agent("s1", "%3", "idle"),
            agent("s2", "%4", "idle")
        ]))
        .await;
        let text = "fix the failing parser test";
        assert_eq!(rig.send(&key(), "s1", text).await.0, StatusCode::OK);
        rig.state.devices.age_followups(3700);
        rig.state.devices.followup_list()[0].outcome.reply =
            Some(super::followup_outcome::ReplySummary {
                status,
                at: super::followup::now_unix() - age,
                evidence: super::followup_outcome::EvidenceCounts::default(),
                links: Vec::new(),
                withheld: 0,
            });
        assert_eq!(rig.send(&key(), "s2", text).await.0, expected);
        assert_eq!(rig.sends(), if expected == StatusCode::OK { 2 } else { 1 });
    }
}

#[tokio::test]
async fn work_legacy_duplicate_filter_distinguishes_text_from_issue() {
    let rig = rig(json!([
        agent("s1", "%3", "idle"),
        agent("s2", "%4", "idle")
    ]))
    .await;
    let text = "fix the failing parser test";
    let (_, first) = rig.send(&key(), "s1", text).await;
    assert_eq!(rig.send(&key(), "s2", text).await.0, StatusCode::CONFLICT);
    rig.state.devices.age_followups(61);
    assert_eq!(rig.send(&key(), "s2", text).await.0, StatusCode::CONFLICT);
    rig.state.devices.age_followups(3540);
    assert_eq!(rig.send(&key(), "s2", text).await.0, StatusCode::OK);
    // The length is for the text alone: an issue key counts at any.
    assert_eq!(rig.send(&key(), "s1", "ABC-7 fix").await.0, StatusCode::OK);
    assert_eq!(
        rig.send(&key(), "s2", "ABC-7 test").await.0,
        StatusCode::CONFLICT
    );
    // A short word is said to every agent, and `UTF-8` is no issue.
    for text in ["continue", "UTF-8 output, please check"] {
        for session in ["s1", "s2"] {
            let text = format!(
                "{text}{}",
                if session == "s1" || text == "continue" {
                    ""
                } else {
                    " again"
                }
            );
            assert_eq!(rig.send(&key(), session, &text).await.0, StatusCode::OK);
        }
    }
    assert_eq!(rig.sends(), 7);
    assert_eq!(first["state"], "delivered");
}

#[tokio::test]
async fn work_confirmed_absence_after_resend_window_slows_readback() {
    let rig = rig(json!([agent("s1", "%3", "idle")])).await;
    rig.host.lock().unwrap().fail_send = true;
    let (_, receipt) = rig.send(&key(), "s1", "check").await;
    rig.state.devices.age_followups(15 * 60);
    rig.reconcile_due().await;
    let row = rig
        .state
        .devices
        .followup(receipt["id"].as_str().unwrap())
        .unwrap();
    assert!(row.next_check_at.unwrap() >= super::followup::now_unix() + 3 * 3600 - 2);
    assert_eq!(rig.attempts(), 1);
}

#[tokio::test]
async fn expired_absent_send_is_read_daily_and_keeps_its_alert_without_resending() {
    let rig = rig(json!([agent("s1", "%3", "idle")])).await;
    rig.host.lock().unwrap().fail_send = true;
    let (_, receipt) = rig.send(&key(), "s1", "check").await;
    let id = receipt["id"].as_str().unwrap();
    let day = 24 * 3600;
    rig.state.devices.age_followups(day - 60);
    rig.reconcile_due().await;
    let row = || rig.state.devices.followup(id).unwrap();
    assert_eq!(row().next_check_at, Some(row().updated_at + day));
    rig.state.devices.age_followups(120);
    rig.reconcile_due().await;
    let alert = row().outcome.alert.clone();
    assert!(alert.is_some());
    let wait = row().next_check_at.unwrap() - super::now_unix();
    assert!((day - 60..=day).contains(&wait), "{wait}");
    // Not asked again before then.
    let next = row().next_check_at;
    super::followup::reconcile(&rig.state).await;
    assert_eq!(row().next_check_at, next);
    // On its own schedule the day after, then no later than the last read.
    rig.state.devices.age_followups(day + 1);
    super::followup::reconcile(&rig.state).await;
    assert!(row().next_check_at > next.map(|at| at - day));
    assert!(!row().outcome.final_read);
    rig.state.devices.age_followups(3 * day + day / 2);
    super::followup::reconcile(&rig.state).await;
    assert_eq!(row().next_check_at, Some(row().updated_at + 6 * day));
    rig.state.devices.age_followups(day);
    super::followup::reconcile(&rig.state).await;
    assert!(row().outcome.final_read);
    assert_eq!(row().outcome.alert, alert);
    assert_eq!(stored(&rig, &receipt["id"])["state"], "unknown");
    assert_eq!(rig.attempts(), 1);
}

#[tokio::test]
async fn assigned_or_unreachable_followups_keep_intermediate_checks() {
    for assigned in [true, false] {
        let rig = rig(json!([agent("s1", "%3", "idle")])).await;
        rig.host.lock().unwrap().fail_send = true;
        let request = if assigned {
            instruction(&key(), "s1", 1, 1)
        } else {
            body(&key(), "s1", "check")
        };
        let (_, receipt) = call(
            &rig.app,
            "POST",
            "/api/device/followup",
            Some(&rig.token),
            Some(request),
        )
        .await;
        rig.state.devices.age_followups(15 * 60);
        rig.reconcile_due().await;
        rig.host.lock().unwrap().get_fails = !assigned;
        rig.state.devices.age_followups(24 * 3600);
        rig.reconcile_due().await;
        let row = rig
            .state
            .devices
            .followup(receipt["id"].as_str().unwrap())
            .unwrap();
        assert_eq!(row.work.is_some(), assigned);
        let wait = row.next_check_at.unwrap() - super::now_unix();
        assert!(wait > 0 && wait <= 8 * 3600, "{wait}");
        assert!(!row.outcome.final_read);
        assert_eq!(rig.attempts(), 1);
    }
}

#[tokio::test]
async fn work_issue_prefix_deduplicates_reworded_commands_but_not_mentions() {
    let rig = rig(json!([
        agent("s1", "%3", "idle"),
        agent("s2", "%4", "idle")
    ]))
    .await;
    assert_eq!(
        rig.send(&key(), "s1", "ABC-123 작업 진행").await.0,
        StatusCode::OK
    );
    assert_eq!(
        rig.send(&key(), "s2", "ABC-123 다시 수정해주세요").await.0,
        StatusCode::CONFLICT
    );
    assert_eq!(rig.attempts(), 1);
    assert_eq!(
        rig.send(&key(), "s2", "compare ABC-123 and ABC-456")
            .await
            .0,
        StatusCode::OK
    );
}

#[tokio::test]
async fn work_stays_owned_while_the_host_still_holds_an_unread_request() {
    let rig = rig(json!([
        agent("s1", "%3", "idle"),
        agent("s2", "%4", "idle")
    ]))
    .await;
    rig.host.lock().unwrap().deliver = false;
    let work = key();
    let send = |value| {
        call(
            &rig.app,
            "POST",
            "/api/device/followup",
            Some(&rig.token),
            Some(value),
        )
    };
    let (_, first) = send(instruction(&work, "s1", 1, 1)).await;
    assert_eq!(first["phase"], "handed_off", "{first}");
    // Its session is missing from one snapshot; the host would still
    // deliver the request when it returns.
    set_host(&rig.store, "online", json!([agent("s2", "%4", "idle")])).await;
    super::followup::reconcile(&rig.state).await;
    let now = rig.get(&first["id"]).await;
    assert_eq!(now["state"], "unknown", "{now}");
    assert_eq!(now["reason"], "session_ended", "{now}");
    assert!(now["handoff"].is_object(), "{now}");
    // Said after ten minutes, and as something that may still arrive.
    assert!(now["alert"].is_null(), "{now}");
    let mut row = rig
        .state
        .devices
        .followup(first["id"].as_str().unwrap())
        .unwrap();
    row.updated_at -= 11 * 60;
    row.next_check_at = None;
    rig.state.devices.put_followup(&row);
    super::followup::reconcile(&rig.state).await;
    let now = rig.get(&first["id"]).await;
    assert_eq!(now["alert"]["cause"], "unconfirmed", "{now}");
    assert_eq!(now["holds_work"], true, "{now}");
    let (status, refused) = send(instruction(&work, "s2", 2, 2)).await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert!(refused
        .to_string()
        .contains("revision 1, owner_epoch 1, still open"));
    // The host closing it unread is an end.
    for request in rig.host.lock().unwrap().requests.values_mut() {
        request.status = crate::collaboration::RequestStatus::Cancelled;
    }
    rig.state.devices.followups_due();
    super::followup::reconcile(&rig.state).await;
    assert_eq!(rig.get(&first["id"]).await["holds_work"], false);
    let (status, out) = send(instruction(&work, "s2", 2, 2)).await;
    assert!(status.is_success(), "{out}");
}

#[tokio::test]
async fn work_open_on_one_machine_is_not_continued_on_another_behind_the_same_name() {
    let rig = rig(json!([agent("s1", "%3", "idle")])).await;
    let work = key();
    let send = |value| {
        call(
            &rig.app,
            "POST",
            "/api/device/followup",
            Some(&rig.token),
            Some(value),
        )
    };
    assert_eq!(send(instruction(&work, "s1", 1, 1)).await.0, StatusCode::OK);
    rig.host.lock().unwrap().node = Some("node-other".into());
    set_host_node(&rig.store, "node-other", json!([agent("s1", "%3", "idle")])).await;
    let (_, out) = send(instruction(&work, "s1", 2, 1)).await;
    assert_eq!(out["reason"], "host_refused", "{out}");
    assert_eq!(rig.sends(), 1);
}

#[tokio::test]
async fn work_survives_an_older_tendd_rewriting_its_receipt() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("devices.sqlite3");
    let (runtime, _, _) = fleet(json!([
        agent("s1", "%3", "idle"),
        agent("s2", "%4", "idle")
    ]))
    .await;
    let work = key();
    let devices = Devices::open(Some(path.clone())).await.unwrap();
    let state = app_state(config(true), runtime.clone(), None, Some(devices));
    let app = router(state.clone());
    let (token, _) = pair_with(&app, "phone", Some("operate"), Some("operate")).await;
    let (_, out) = call(
        &app,
        "POST",
        "/api/device/followup",
        Some(&token),
        Some(instruction(&work, "s1", 1, 1)),
    )
    .await;
    let id = out["id"].as_str().unwrap().to_owned();
    // The older one drops `work`, ends the row and leaves the fence open.
    let mut row = state.devices.followup(&id).unwrap();
    row.state = super::followup::FollowupState::Failed;
    row.reason = Some(super::followup::Reason::HostRefused);
    let storage = state.devices.storage().unwrap().unwrap();
    storage.put_followup_as_older(&row).unwrap();
    let id = uuid::Uuid::parse_str(&work).unwrap();
    assert!(storage.work_head(id).unwrap().unwrap().active);
    drop((app, state, storage));

    let devices = Devices::open(Some(path)).await.unwrap();
    let storage = devices.storage().unwrap().unwrap();
    assert!(!storage.work_head(id).unwrap().unwrap().active);
    let state = app_state(config(true), runtime, None, Some(devices));
    let row = state.devices.followup(out["id"].as_str().unwrap()).unwrap();
    assert_eq!(super::followup::view(&row)["work"]["id"], work);
}

#[tokio::test]
async fn work_is_not_released_by_an_older_tendd_that_only_missed_the_session() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("devices.sqlite3");
    let (runtime, _, host) = fleet(json!([agent("s1", "%3", "idle")])).await;
    host.lock().unwrap().deliver = false;
    let work = key();
    let devices = Devices::open(Some(path.clone())).await.unwrap();
    let state = app_state(config(true), runtime, None, Some(devices));
    let app = router(state.clone());
    let (token, _) = pair_with(&app, "phone", Some("operate"), Some("operate")).await;
    let (_, out) = call(
        &app,
        "POST",
        "/api/device/followup",
        Some(&token),
        Some(instruction(&work, "s1", 1, 1)),
    )
    .await;
    assert_eq!(out["phase"], "handed_off", "{out}");
    let mut row = state.devices.followup(out["id"].as_str().unwrap()).unwrap();
    row.state = super::followup::FollowupState::Failed;
    row.reason = Some(super::followup::Reason::SessionEnded);
    let storage = state.devices.storage().unwrap().unwrap();
    storage.put_followup_as_older(&row).unwrap();
    drop((app, state, storage));

    let devices = Devices::open(Some(path)).await.unwrap();
    let storage = devices.storage().unwrap().unwrap();
    let id = uuid::Uuid::parse_str(&work).unwrap();
    assert!(storage.work_head(id).unwrap().unwrap().active);
}

#[tokio::test]
async fn work_whose_end_could_not_be_stored_is_held_until_it_is() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("devices.sqlite3");
    let (runtime, _, _) = fleet(json!([agent("s1", "%3", "idle")])).await;
    let devices = Devices::open(Some(path.clone())).await.unwrap();
    let state = app_state(config(true), runtime, None, Some(devices));
    let app = router(state.clone());
    let (token, _) = pair_with(&app, "phone", Some("operate"), Some("operate")).await;
    let (_, out) = call(
        &app,
        "POST",
        "/api/device/followup",
        Some(&token),
        Some(instruction(&key(), "s1", 1, 1)),
    )
    .await;
    let id = out["id"].as_str().unwrap();
    let blocker = rusqlite::Connection::open(&path).unwrap();
    blocker
        .execute_batch(
            "CREATE TRIGGER stop BEFORE UPDATE ON device_followups \
             BEGIN SELECT RAISE(ABORT, 'full'); END;",
        )
        .unwrap();
    let mut row = state.devices.followup(id).unwrap();
    row.outcome.closed = Some(crate::collaboration::RequestStatus::Cancelled);
    state.devices.put_followup(&row);
    assert!(state.devices.followup(id).unwrap().holds_work());
    super::followup::reconcile(&state).await;
    assert!(state.devices.followup(id).unwrap().holds_work());
    blocker.execute_batch("DROP TRIGGER stop").unwrap();
    super::followup::reconcile(&state).await;
    assert!(!state.devices.followup(id).unwrap().holds_work());
}
