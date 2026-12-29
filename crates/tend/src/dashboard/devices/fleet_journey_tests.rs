//! The owner's journey across Fleet, end to end in one process: a paired
//! device on the hub's dashboard → the hub's Fleet runtime → a relay → the
//! target host's real daemon (`ipc::Server` on a private socket, its own
//! mailbox and trust files, no dashboard) → the agent there, and back.
//!
//! Only the transport is a stand-in ([`relay`]): each command crosses as
//! the wire's `RelayRequest` (serialized and read back) and reaches the
//! daemon through the same `ipc::Client` call `tend relay` makes, with the
//! Fleet manager's refusal mapping. It can lose one answer after the host
//! acted, as a dropped connection does. Nothing touches the owner's tendd,
//! tmux or data: every socket and file lives in a temporary directory.
use super::followup_tests::{app_state, config};
use super::tests::{call, pair_with};
use crate::backend::{BackendCaps, HostKind, PaneBackend, SharedBackend};
use crate::collaboration::refusal::SendRefusal;
use crate::collaboration::CollaborationOrigin;
use crate::collaboration::{
    self, ApprovalDecision, CollaborationOptions, CollaborationRequest, CollaborationStore,
    HumanAction, MailboxScope, NewRequest, Participant, RequestMailbox, RequestStatus,
};
use crate::dashboard::server::{router, AppState};
use crate::event::{AgentEvent, AgentId, AgentKind};
use crate::fleet::{
    FleetCommandResult, FleetHostSnapshot, FleetOperation, FleetStore, NodeId, RelayRequest,
    RemoteSnapshot,
};
use crate::ipc::{Client, Server};
use crate::owner_attestation::{self as oa, TrustPaths};
use crate::state::{SharedStore, Store};
use crate::tmux::PaneInfo;
use axum::http::StatusCode;
use axum::Router;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::broadcast;

/// The target host's panes: the worker `s1`, a peer holding files, and the
/// agent that handed the peer its task.
const PANES: [(&str, &str); 3] = [("%1", "s1"), ("%2", "peer"), ("%3", "author")];

struct Panes(Vec<PaneInfo>);

impl PaneBackend for Panes {
    fn kind(&self) -> HostKind {
        HostKind::Tmux
    }
    fn list_panes(&self) -> Vec<PaneInfo> {
        self.0.clone()
    }
    fn resolve_pane(&self, pane_id: &str) -> Option<PaneInfo> {
        self.0.iter().find(|pane| pane.pane_id == pane_id).cloned()
    }
    fn capture_pane(&self, _: &str) -> Option<String> {
        None
    }
    fn pane_pid_map(&self) -> HashMap<u32, String> {
        HashMap::new()
    }
    fn current_pane(&self) -> Option<String> {
        None
    }
    fn focus_pane(&self, _: &str) -> bool {
        true
    }
    fn caps(&self) -> BackendCaps {
        BackendCaps::default()
    }
}

fn pane(id: &str, index: usize) -> PaneInfo {
    PaneInfo {
        dead: None,
        server_started_at: None,
        session_group: None,
        agent_program: None,
        worker_launch_id: None,
        worker_input_readiness: None,
        agent_role: None,
        agent_alias: None,
        workspace_id: None,
        work_id: None,
        pane_id: id.into(),
        session_id: "$1".into(),
        session: "work".into(),
        window_id: "@1".into(),
        window_name: "agents".into(),
        window_index: "0".into(),
        pane_index: index.to_string(),
        tty: String::new(),
        current_command: "claude".into(),
        title: String::new(),
        current_path: crate::test_paths::abs("/repo"),
        pane_pid: 0,
        socket: Some("default".into()),
    }
}

fn agent_origin(pane: &str) -> CollaborationOrigin {
    CollaborationOrigin {
        exact_session: false,
        pane: pane.into(),
        socket: Some("default".into()),
        console: false,
        agent_session_id: None,
    }
}

/// The target host: its daemon, mailbox and trust, and nothing else.
struct Target {
    client: Client,
    mailbox: Arc<CollaborationStore>,
    trust: TrustPaths,
    node: NodeId,
    backend: Arc<Panes>,
    stop: broadcast::Sender<()>,
    serving: Option<tokio::task::JoinHandle<()>>,
    _dir: tempfile::TempDir,
}

impl Target {
    async fn start() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("tendd.sock");
        let trust = TrustPaths::in_dir(dir.path(), dir.path().join("host-id"));
        let node = crate::fleet::load_or_create_node_id(&trust.node_id).unwrap();
        // As tendd does at start: the person's one-time enrolment code.
        crate::trust_enrolment::ensure_code(&trust).unwrap();
        let store: SharedStore = Store::shared();
        for (pane, session) in PANES {
            store
                .apply(&AgentEvent::Started {
                    id: AgentId {
                        kind: AgentKind::ClaudeCode,
                        session_id: session.into(),
                        surface: None,
                        pane: Some(pane.into()),
                        tmux_socket: Some("default".into()),
                        cwd: Some(crate::test_paths::abs("/repo")),
                    },
                    at: time::OffsetDateTime::now_utc(),
                })
                .await;
        }
        let backend = Arc::new(Panes(
            PANES
                .iter()
                .enumerate()
                .map(|(index, (id, _))| pane(id, index))
                .collect(),
        ));
        let mailbox = CollaborationStore::in_memory(CollaborationOptions::default());
        let server = Server::new(socket.clone(), store)
            .with_backends(vec![Arc::clone(&backend) as SharedBackend])
            .with_collaboration(Arc::clone(&mailbox))
            .with_owner_trust(Some(trust.clone()));
        let (stop, rx) = broadcast::channel(1);
        let serving = tokio::spawn(async move { server.run(rx).await.unwrap() });
        let client = Client::new(socket);
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while client.hello(Duration::from_secs(1)).await.is_err() {
            assert!(
                std::time::Instant::now() < deadline,
                "the target never answered"
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        Self {
            client,
            mailbox,
            trust,
            node,
            backend,
            stop,
            serving: Some(serving),
            _dir: dir,
        }
    }

    /// The person enrols `hub` on this host with its one-time code, as
    /// `tend fleet trust-hub add` does on a host without a dashboard
    /// (`trusted_hub_add`: the daemon checks the caller is not an agent,
    /// tested in `ipc/tests/trusted_hubs.rs`, then runs exactly this).
    async fn enrol(
        &self,
        hub: &TrustPaths,
        code: &str,
    ) -> Result<(), crate::trust_enrolment::TrustError> {
        let node = crate::fleet::load_or_create_node_id(&hub.node_id).unwrap();
        let key = oa::HubKey::load_or_create(hub).unwrap().public_key();
        crate::trust_enrolment::add(
            &self.trust,
            crate::trust_enrolment::AddHub {
                node_id: node.to_string(),
                fingerprint: oa::fingerprint(&key),
                public_key: key,
                label: Some("hub".into()),
                replace: false,
            },
            crate::trust_enrolment::Authority::Code(code),
        )
        .await
        .map(drop)
    }

    /// The code the person reads with `cat` on this host.
    fn code(&self) -> String {
        std::fs::read_to_string(crate::trust_enrolment::code_path(&self.trust))
            .unwrap()
            .trim()
            .to_owned()
    }

    /// The hubs this host's relay reports in its hello, from the daemon's
    /// trust file, as `tend relay` reads it.
    fn trusted_hubs(&self) -> Vec<NodeId> {
        oa::TrustedHubs::load(&self.trust.trusted_hubs)
            .map(|trusted| trusted.hubs.into_iter().map(|hub| hub.node_id).collect())
            .unwrap_or_default()
    }

    /// The agent in `pane` asks the person to approve something.
    async fn ask_approval(&self, pane: &str, body: &str) -> CollaborationRequest {
        self.client
            .collaboration_send(
                &agent_origin(pane),
                "human",
                &NewRequest {
                    body: body.into(),
                    human_action: Some(HumanAction::Approval),
                    notify: Some(true),
                    ..NewRequest::default()
                },
            )
            .await
            .unwrap()
    }

    async fn peek(&self, id: &str) -> CollaborationRequest {
        self.mailbox
            .peek_for(&Participant::operator_console(), id)
            .await
            .unwrap()
    }

    async fn every_request(&self) -> Vec<CollaborationRequest> {
        self.mailbox
            .list_for(
                &Participant::operator_console(),
                RequestMailbox::All,
                MailboxScope::All,
            )
            .await
            .unwrap()
    }
}

impl Drop for Target {
    fn drop(&mut self) {
        let _ = self.stop.send(());
        if let Some(serving) = self.serving.take() {
            serving.abort();
        }
    }
}

/// What crossed the relay, and the one answer it is told to lose.
#[derive(Default)]
struct Wire {
    /// Every relayed operation, by name, in order.
    sent: Vec<&'static str>,
    /// The next operation of this name runs on the host, and its answer is
    /// lost on the way back.
    lose: Option<&'static str>,
    /// Commands the hub sent without pinning the host's node.
    unpinned: Vec<&'static str>,
}

type SharedWire = Arc<Mutex<Wire>>;

fn op_name(operation: &FleetOperation) -> &'static str {
    match operation {
        FleetOperation::Refresh => "refresh",
        FleetOperation::CollaborationGet { .. } => "get",
        FleetOperation::CollaborationSend { .. } => "send",
        FleetOperation::CollaborationFollowupAttested { .. } => "followup_attested",
        FleetOperation::DecisionApprovalAttested { .. } => "approval_attested",
        _ => "other",
    }
}

/// The host's Fleet snapshot, as its relay's hello and snapshot frame
/// build it: the daemon's agents, the panes, the Fleet capabilities the
/// daemon backs, and the hubs its trust file names.
async fn snapshot(target: &Target) -> FleetHostSnapshot {
    let hello = target.client.hello(Duration::from_secs(3)).await.unwrap();
    let daemon = |capability: &str| hello.capabilities.iter().any(|c| c == capability);
    let mut capabilities = vec![
        "collaboration".to_owned(),
        "collaboration_get".to_owned(),
        crate::fleet::FLEET_COLLABORATION_SESSION_CAPABILITY.to_owned(),
    ];
    if daemon(crate::decision_queue::DEVICE_DECISIONS_CAPABILITY) {
        capabilities.push(crate::fleet::FLEET_DEVICE_DECISIONS_CAPABILITY.to_owned());
    }
    if daemon(oa::DAEMON_FOLLOWUP_CAPABILITY) {
        capabilities.push(oa::FLEET_FOLLOWUP_CAPABILITY.to_owned());
    }
    if daemon(oa::DAEMON_APPROVAL_CAPABILITY) {
        capabilities.push(oa::FLEET_APPROVAL_CAPABILITY.to_owned());
    }
    let agents = target
        .client
        .snapshot_with_public_omissions()
        .await
        .unwrap();
    let mut host: FleetHostSnapshot = serde_json::from_value(json!({
        "alias": "mini", "local": false, "ssh_target": "mini", "labels": {}, "annotations": {},
        "mode": "control", "state": "online", "capabilities": capabilities,
    }))
    .unwrap();
    host.node_id = Some(target.node.clone());
    host.trusted_hubs = target.trusted_hubs();
    host.remote = Some(RemoteSnapshot {
        revision: 1,
        observed_at: time::OffsetDateTime::now_utc(),
        agents,
        panes: target.backend.list_panes(),
        sessions: Vec::new(),
        backends: Vec::new(),
        pipeline_runs: Vec::new(),
        owned_tasks: Vec::new(),
        projects: crate::home_board::ProjectObservation::default(),
    });
    host
}

/// The relay's answer to one request, as `tend relay` gives it and the
/// Fleet manager maps it: a definite mailbox refusal keeps its type, any
/// other failure reads `remote request_failed: …`.
#[allow(clippy::too_many_lines)] // one arm per relayed operation, as relay.rs
async fn answer(target: &Target, request: RelayRequest) -> Result<FleetCommandResult, String> {
    let failed = |error: String| format!("remote request_failed: {error}");
    // `collaboration_origin` in relay.rs: the pane's own socket.
    let console = |pane: &crate::topology::PaneKey| CollaborationOrigin {
        exact_session: false,
        pane: pane.pane_id.clone(),
        socket: matches!(
            pane.window.session.endpoint.host,
            HostKind::Tmux | HostKind::Rmux
        )
        .then(|| pane.window.session.endpoint.socket.clone()),
        console: true,
        agent_session_id: None,
    };
    // `required_capabilities` in relay.rs: each daemon connection must
    // list what the request needs, or nothing is sent.
    let mut required = Vec::new();
    match &request {
        RelayRequest::CollaborationGet { device: true, .. } => {
            required.push(crate::collaboration::redact::DEVICE_REDACTION_CAPABILITY);
        }
        RelayRequest::CollaborationFollowupAttested { .. } => {
            required.push(oa::DAEMON_FOLLOWUP_CAPABILITY);
        }
        RelayRequest::DecisionApprovalAttested { .. } => {
            required.push(oa::DAEMON_APPROVAL_CAPABILITY);
        }
        _ => {}
    }
    let client = required
        .into_iter()
        .fold(target.client.clone(), |client, capability| {
            client.requiring(capability)
        });
    match request {
        RelayRequest::CollaborationGet {
            pane,
            collaboration_request_id,
            peek,
            device,
            ..
        } => {
            let origin = console(&pane);
            let read = if device {
                client
                    .collaboration_peek_for_device(&origin, &collaboration_request_id)
                    .await
            } else if peek {
                client
                    .collaboration_peek(&origin, &collaboration_request_id)
                    .await
            } else {
                client
                    .collaboration_get(&origin, &collaboration_request_id)
                    .await
            };
            read.map(FleetCommandResult::collaboration_request)
                .map_err(|error| failed(format!("reading collaboration request: {error}")))
        }
        RelayRequest::CollaborationFollowupAttested {
            pane,
            input,
            attestation,
            ..
        } => {
            // `exact_backend` in relay.rs: the whole pane key, not its id.
            let kind = target.backend.kind();
            if pane.window.session.endpoint.host != kind
                || !target
                    .backend
                    .list_panes()
                    .iter()
                    .any(|known| crate::topology::PaneKey::from_pane(kind, known) == pane)
            {
                return Err(failed(
                    "exact pane target is stale or no longer exists".into(),
                ));
            }
            match client
                .collaboration_followup_attested_or_refusal(&console(&pane), &input, &attestation)
                .await
            {
                Ok(Ok(request)) => Ok(FleetCommandResult::collaboration_request(request)),
                Ok(Err((refusal, message))) => {
                    let message = format!(
                        "sending collaboration request: {}",
                        refusal.fleet_message(&message)
                    );
                    Err(match SendRefusal::from_relay_code(refusal.relay_code()) {
                        Some(refusal) => refusal.fleet_error(&message),
                        None => failed(message),
                    })
                }
                Err(error) => Err(failed(error.to_string())),
            }
        }
        RelayRequest::DecisionApprovalAttested {
            input, attestation, ..
        } => client
            .collaboration_approval_attested(
                &crate::decision_queue::operator_origin(),
                &input,
                &attestation,
            )
            .await
            .map(FleetCommandResult::collaboration_request)
            .map_err(|error| failed(error.to_string())),
        other => Err(failed(format!("not relayed in this test: {other:?}"))),
    }
}

/// Carry the hub's Fleet commands to `target` until the runtime closes.
fn relay(
    target: Arc<Target>,
    store: Arc<FleetStore>,
    mut commands: crate::fleet::FleetCommandReceiver,
    wire: SharedWire,
) {
    tokio::spawn(async move {
        while let Some(command) = commands.recv().await {
            let name = op_name(&command.operation);
            {
                let mut wire = wire.lock().unwrap();
                wire.sent.push(name);
                if command.expected_node.is_none() {
                    wire.unpinned.push(name);
                }
            }
            // The Fleet manager refuses a command pinned to another machine.
            if command
                .expected_node
                .as_ref()
                .is_some_and(|node| *node != target.node)
            {
                let _ = command.reply.send(Err(format!(
                    "host '{}' is now another machine; nothing was sent",
                    command.host
                )));
                continue;
            }
            // An exact read, or an attested command, goes only to a relay
            // whose hello offers it (the Fleet manager's own gates).
            let needed = match &command.operation {
                FleetOperation::CollaborationGet { .. } => Some("collaboration_get"),
                FleetOperation::CollaborationFollowupAttested { .. } => {
                    Some(oa::FLEET_FOLLOWUP_CAPABILITY)
                }
                FleetOperation::DecisionApprovalAttested { .. } => {
                    Some(oa::FLEET_APPROVAL_CAPABILITY)
                }
                _ => None,
            };
            if let Some(needed) = needed {
                let hello = snapshot(&target).await;
                if !hello.capabilities.iter().any(|c| c == needed) {
                    let _ = command.reply.send(Err(format!(
                        "host 'mini' does not offer {needed}; upgrade tend on that host; nothing was sent"
                    )));
                    continue;
                }
            }
            let id = uuid::Uuid::new_v4().to_string();
            let request = match command.operation {
                FleetOperation::Refresh => {
                    store.upsert_host(snapshot(&target).await).await;
                    let _ = command
                        .reply
                        .send(Ok(FleetCommandResult::accepted("refreshed")));
                    continue;
                }
                FleetOperation::CollaborationGet {
                    pane,
                    request_id,
                    peek,
                    device,
                } => RelayRequest::CollaborationGet {
                    request_id: id,
                    pane,
                    collaboration_request_id: request_id,
                    peek,
                    device,
                },
                FleetOperation::CollaborationFollowupAttested {
                    pane,
                    input,
                    attestation,
                } => RelayRequest::CollaborationFollowupAttested {
                    request_id: id,
                    pane,
                    input,
                    attestation,
                },
                FleetOperation::DecisionApprovalAttested { input, attestation } => {
                    RelayRequest::DecisionApprovalAttested {
                        request_id: id,
                        input,
                        attestation,
                    }
                }
                other => {
                    let _ = command
                        .reply
                        .send(Err(format!("not relayed in this test: {other:?}")));
                    continue;
                }
            };
            // Across the wire and back, as the relay reads it.
            let request: RelayRequest =
                serde_json::from_str(&serde_json::to_string(&request).unwrap()).unwrap();
            let result = answer(&target, request).await;
            let lost = {
                let mut wire = wire.lock().unwrap();
                (wire.lose == Some(name)).then(|| wire.lose.take())
            };
            let _ = command.reply.send(if lost.is_some() {
                Err("remote command timed out after 20 seconds".into())
            } else {
                result
            });
        }
    });
}

/// The hub: a dashboard with a Fleet hub key, one paired `operate` device,
/// and its Fleet runtime wired through [`relay`] to `target`.
struct Hub {
    state: AppState,
    app: Router,
    token: String,
    trust: TrustPaths,
    target: Arc<Target>,
    wire: SharedWire,
    audit: PathBuf,
    _dir: tempfile::TempDir,
}

impl Hub {
    async fn new(target: Target, enrolled: bool) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let trust = TrustPaths::in_dir(dir.path(), dir.path().join("host-id"));
        oa::HubKey::load_or_create(&trust).unwrap();
        if enrolled {
            let code = target.code();
            target.enrol(&trust, &code).await.unwrap();
            // The code is spent: the same code enrols nothing again.
            assert!(target.enrol(&trust, &code).await.is_err());
            assert_ne!(target.code(), code);
            // The dashboardless host lists the hub over its own socket.
            let listing = target.client.trusted_hubs_list().await.unwrap();
            assert_eq!(listing["hubs"].as_array().unwrap().len(), 1, "{listing}");
            assert!(!listing.to_string().contains(&target.code()));
        }
        let target = Arc::new(target);
        let store = Arc::new(FleetStore::new());
        let (runtime, commands) = crate::fleet::FleetRuntime::new(Arc::clone(&store));
        store.upsert_host(snapshot(&target).await).await;
        let here: FleetHostSnapshot = serde_json::from_value(json!({
            "alias": "here", "local": true, "ssh_target": "here", "labels": {},
            "annotations": {}, "mode": "control", "state": "online", "capabilities": [],
        }))
        .unwrap();
        store.upsert_host(here).await;
        let wire = SharedWire::default();
        relay(Arc::clone(&target), store, commands, Arc::clone(&wire));
        let audit = dir.path().join("decisions.jsonl");
        let mut state = app_state(config(true), runtime, Some(audit.clone()), None);
        state.owner_trust = Some(Arc::new(trust.clone()));
        let app = router(state.clone());
        let (token, _) = pair_with(&app, "phone", Some("operate"), Some("operate")).await;
        Self {
            state,
            app,
            token,
            trust,
            target,
            wire,
            audit,
            _dir: dir,
        }
    }

    fn hub_node(&self) -> NodeId {
        crate::fleet::load_or_create_node_id(&self.trust.node_id).unwrap()
    }

    fn device_id(&self) -> String {
        self.state.devices.list()[0].id.clone()
    }

    fn sent(&self, name: &str) -> usize {
        self.wire
            .lock()
            .unwrap()
            .sent
            .iter()
            .filter(|sent| **sent == name)
            .count()
    }

    fn lose_next(&self, name: &'static str) {
        self.wire.lock().unwrap().lose = Some(name);
    }

    /// The device decides an approval card on `mini`.
    async fn decide(
        &self,
        card: &str,
        decision: &str,
        submission: &str,
        generation: u64,
    ) -> (StatusCode, Value) {
        call(
            &self.app,
            "POST",
            &format!("/api/decisions/requests/{card}"),
            Some(&self.token),
            Some(json!({"answer": "", "host": "mini", "approval": decision,
                "submission": submission, "generation": generation})),
        )
        .await
    }

    async fn followup(&self, key: &str, session: &str, text: &str) -> (StatusCode, Value) {
        call(
            &self.app,
            "POST",
            "/api/device/followup",
            Some(&self.token),
            Some(json!({"host": "mini", "session_id": session, "text": text,
                "idempotency_key": key})),
        )
        .await
    }

    /// The follow-up as the dashboard holds it now.
    fn stored(&self, id: &Value) -> Value {
        super::followup::view(&self.state.devices.followup(id.as_str().unwrap()).unwrap())
    }

    /// Advance every open follow-up once, after any wait is over.
    async fn reconcile_due(&self) {
        self.state.devices.followups_due();
        super::followup::reconcile(&self.state).await;
    }

    fn audit_text(&self) -> String {
        std::fs::read_to_string(&self.audit).expect("the hub wrote its audit")
    }

    /// Every command to `mini` named its node (a re-paired alias is never
    /// written to).
    fn assert_all_pinned(&self) {
        let wire = self.wire.lock().unwrap();
        assert!(wire.unpinned.is_empty(), "unpinned: {:?}", wire.unpinned);
        assert!(!wire.sent.is_empty());
    }
}

fn key() -> String {
    uuid::Uuid::new_v4().to_string()
}

/// The acceptance journey: a trusted host without a dashboard takes one
/// approval from a paired device, the answer is lost on the way back, the
/// device retries, and the agent reads exactly one verified decision on
/// its own request.
#[tokio::test]
async fn a_trusted_dashboardless_host_records_one_approval_across_a_lost_answer() {
    let hub = Hub::new(Target::start().await, true).await;
    let target = Arc::clone(&hub.target);
    let card = target
        .ask_approval("%1", "May I force-push the release branch?")
        .await;
    let generation = card.generation();
    let submission = key();

    // The host records it; its answer never reaches the hub.
    hub.lose_next("approval_attested");
    let (status, out) = hub
        .decide(&card.id, "approved", &submission, generation)
        .await;
    assert_eq!(status, StatusCode::BAD_GATEWAY, "{out}");
    let first = target
        .peek(&card.id)
        .await
        .reply
        .expect("it landed on the host");

    // The device asks again with the same key: the same decision, proven.
    let (status, out) = hub
        .decide(&card.id, "approved", &submission, generation)
        .await;
    assert_eq!(status, StatusCode::OK, "{out}");
    assert_eq!(out["receipt"]["state"], "recorded", "{out}");
    assert_eq!(out["verified"], true);
    assert_eq!(hub.sent("approval_attested"), 2, "both reached the host");

    // The agent reads its own request: one decision, verified, by the device.
    let seen = target
        .client
        .collaboration_get(&agent_origin("%1"), &card.id)
        .await
        .unwrap();
    assert_eq!(seen.status, RequestStatus::Completed);
    let reply = seen.reply.expect("the decision is on the agent's request");
    let approval = reply.operator_approval.as_ref().unwrap();
    assert_eq!(approval.decision, ApprovalDecision::Approved);
    let stamp = approval.attested.as_ref().expect("verified on the host");
    assert_eq!(stamp.request_id, card.id);
    assert_eq!(stamp.attestation_id, submission);
    assert_eq!(stamp.hub_node, hub.hub_node());
    assert_eq!(stamp.device_id, hub.device_id());
    assert_eq!(
        reply.submission.as_ref().unwrap().actor,
        format!("device:{}", hub.device_id())
    );
    // The retry changed nothing the first decision recorded.
    assert_eq!(reply.at, first.at);
    assert_eq!(reply.submission, first.submission);
    let verified_at = |reply: &collaboration::CollaborationReply| {
        reply
            .operator_approval
            .as_ref()
            .and_then(|approval| approval.attested.as_ref())
            .map(|stamp| stamp.verified_at)
    };
    assert_eq!(verified_at(&reply), verified_at(&first));
    assert!(verified_at(&first).is_some());
    // One result: nothing else was created on the host for it.
    let every = target.every_request().await;
    assert_eq!(every.len(), 1, "{every:?}");

    // A different decision with a fresh key is not a second result.
    let (status, out) = hub.decide(&card.id, "declined", &key(), generation).await;
    assert_eq!(status, StatusCode::CONFLICT, "{out}");
    let now = target.peek(&card.id).await.reply.unwrap();
    assert_eq!(now.operator_approval, reply.operator_approval);
    assert_eq!(verified_at(&now), verified_at(&first));
    hub.assert_all_pinned();
}

/// A host that never enrolled this hub records nothing and the device is
/// told why, whether the hub already knows it is untrusted or still
/// believes an old trust list.
#[tokio::test]
async fn an_unenrolled_host_records_no_approval_and_says_why() {
    let hub = Hub::new(Target::start().await, false).await;
    let target = Arc::clone(&hub.target);
    let card = target
        .ask_approval("%1", "May I drop the staging DB?")
        .await;

    let (status, out) = hub
        .decide(&card.id, "approved", &key(), card.generation())
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{out}");
    let error = out["error"].as_str().unwrap();
    assert!(
        error.contains("does not trust this dashboard") && error.contains("trust-hub add"),
        "{error}"
    );
    // It looked again before refusing; nothing was signed or sent.
    assert_eq!(hub.sent("refresh"), 1);
    assert_eq!(hub.sent("approval_attested"), 0);

    // A hub snapshot that still lists this hub (the host's trust changed
    // since): the host's daemon refuses the signature, nothing is stored.
    let mut stale = snapshot(&target).await;
    stale.trusted_hubs = vec![hub.hub_node()];
    hub.state
        .fleet
        .as_ref()
        .unwrap()
        .store
        .upsert_host(stale)
        .await;
    let (status, out) = hub
        .decide(&card.id, "approved", &key(), card.generation())
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{out}");
    let error = out["error"].as_str().unwrap();
    assert!(
        error.contains("did not accept")
            && error.contains("does not trust hub")
            && error.contains("nothing was recorded"),
        "{error}"
    );
    assert_eq!(hub.sent("approval_attested"), 1);

    let now = target.peek(&card.id).await;
    assert!(now.reply.is_none(), "no approval recorded: {now:?}");
    assert!(!now.status.is_terminal());
    assert_eq!(target.every_request().await.len(), 1);
    hub.assert_all_pinned();
}

/// A follow-up from the device to `s1` while a peer holds files under the
/// same folder: the host's real overlap check refuses it, the hub waits,
/// and once the peer finishes it is delivered exactly once, verified.
#[tokio::test]
async fn a_followup_held_by_an_overlap_is_delivered_exactly_once_after_release() {
    let hub = Hub::new(Target::start().await, true).await;
    let target = Arc::clone(&hub.target);
    // `author` hands `peer` an execute task on the repo's `src`.
    let held = target
        .client
        .collaboration_send(
            &agent_origin("%3"),
            "pane:%2",
            &NewRequest {
                kind: collaboration::RequestKind::Task,
                work_mode: collaboration::WorkMode::Execute,
                expects_reply: true,
                body: "refactor src".into(),
                paths: vec!["src".into()],
                ..NewRequest::default()
            },
        )
        .await
        .unwrap();

    let same = key();
    let (status, out) = hub.followup(&same, "s1", "commit and open a PR").await;
    assert_eq!(status, StatusCode::ACCEPTED, "{out}");
    assert_eq!(out["phase"], "waiting_on_conflict", "{out}");
    assert!(
        !out.to_string().contains(&held.id),
        "the device never sees the holder: {out}"
    );
    let audit = hub.audit_text();
    assert!(
        audit.contains("device_followup_waiting_on_conflict"),
        "{audit}"
    );
    assert!(!audit.contains(&held.id), "{audit}");

    // Still held when its wait is over: refused again, nothing stored.
    hub.reconcile_due().await;
    assert_eq!(hub.stored(&out["id"])["phase"], "waiting_on_conflict");
    assert_eq!(hub.sent("followup_attested"), 2);
    let to_s1 = |requests: &[CollaborationRequest]| {
        requests
            .iter()
            .filter(|request| request.to.agent_session_id == "s1")
            .cloned()
            .collect::<Vec<_>>()
    };
    assert!(to_s1(&target.every_request().await).is_empty());
    // The same key asks for the same follow-up, not another.
    let (_, again) = hub.followup(&same, "s1", "commit and open a PR").await;
    assert_eq!(again["id"], out["id"]);

    // The peer finishes: the hold ends.
    target
        .client
        .collaboration_claim(&agent_origin("%2"), &held.id)
        .await
        .unwrap();
    target
        .client
        .collaboration_reply(
            &agent_origin("%2"),
            &held.id,
            RequestStatus::Completed,
            "done",
            &[],
        )
        .await
        .unwrap();

    // Offered again: the host takes it, handed off to `s1`.
    hub.reconcile_due().await;
    let now = hub.stored(&out["id"]);
    assert_eq!(now["state"], "accepted", "{now}");
    assert_eq!(now["phase"], "handed_off", "{now}");
    let delivered = to_s1(&target.every_request().await);
    assert_eq!(delivered.len(), 1, "exactly once: {delivered:?}");
    let request = &delivered[0];
    assert_eq!(request.dispatch_id.as_deref(), out["id"].as_str());
    assert!(
        request.body.ends_with("commit and open a PR"),
        "{}",
        request.body
    );
    let owner = request
        .verified_owner()
        .expect("the owner's verified command");
    assert_eq!(owner.hub_node, hub.hub_node());
    assert_eq!(owner.device_id, hub.device_id());

    // `s1` takes it: the hub reads that back as delivered, and it stays so.
    target
        .client
        .collaboration_claim(&agent_origin("%1"), &request.id)
        .await
        .unwrap();
    hub.reconcile_due().await;
    assert_eq!(hub.stored(&out["id"])["state"], "delivered");
    for _ in 0..3 {
        hub.reconcile_due().await;
    }
    let now = hub.stored(&out["id"]);
    assert_eq!(now["state"], "delivered", "{now}");
    assert_eq!(
        hub.sent("followup_attested"),
        3,
        "two refusals, one hand-off, nothing after"
    );
    assert_eq!(to_s1(&target.every_request().await).len(), 1);
    hub.assert_all_pinned();
    assert_eq!(hub.stored(&out["id"])["provenance"], "verified");
}
