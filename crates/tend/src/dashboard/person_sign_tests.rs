//! Seen and "waiting outside" on another Fleet host's card, from the HTTP
//! routes: signed for a host that trusts this dashboard, plain otherwise. The
//! fake host verifies as a daemon does and, like a Mac, refuses every plain
//! request because it cannot tell that a person is behind the relay.
use super::devices::followup_tests::config;
use super::person_sign::Signer;
use super::server::{router, AppState};
use crate::collaboration::{
    CollaborationOptions, CollaborationStore, HumanAction, NewRequest, Participant, RequestStatus,
};
use crate::fleet::{FleetCommandResult, FleetOperation, FleetStore, NodeId};
use crate::owner_attestation::{self as oa, person, TrustPaths};
use axum::body::{to_bytes, Body};
use axum::http::{header, HeaderMap, Request, StatusCode};
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tower::ServiceExt as _;

const NOT_A_PERSON: &str =
    "only the person marks an FYI seen: run this from your own terminal, not from an agent";

struct Rig {
    state: AppState,
    remote: Arc<CollaborationStore>,
    /// What the host was asked to do, reads left out.
    sent: Arc<Mutex<Vec<&'static str>>>,
    dirs: (tempfile::TempDir, tempfile::TempDir),
}

/// The host's daemon: the operations of these tests, on its real store.
async fn answer(
    operation: FleetOperation,
    remote: &CollaborationStore,
    paths: &TrustPaths,
    used: &person::SpentIds,
    sent: &Mutex<Vec<&'static str>>,
) -> Result<FleetCommandResult, String> {
    let note = |what| sent.lock().unwrap().push(what);
    match operation {
        FleetOperation::Refresh => {
            note("refresh");
            Ok(FleetCommandResult::accepted("refreshed"))
        }
        FleetOperation::DecisionQueue { .. } => {
            let rows = remote.open_human_requests(100).await.unwrap().0;
            let items: Vec<Value> = rows
                .iter()
                .map(|row| {
                    json!({"kind": "human_request", "request_id": row.id,
                        "generation": row.generation(), "body": row.body,
                        "from_session_id": "s-1", "from_pane": "%1",
                        "created_at": "2026-12-01T00:00:00Z"})
                })
                .collect();
            Ok(FleetCommandResult::decision_queue(
                serde_json::from_value(json!({ "items": items })).unwrap(),
            ))
        }
        FleetOperation::DecisionSeen { .. } | FleetOperation::DecisionOutside { .. } => {
            note("plain");
            Err(NOT_A_PERSON.into())
        }
        FleetOperation::PersonCleanupAttested {
            action,
            attestation,
        } => {
            note("signed");
            let now = time::OffsetDateTime::now_utc();
            let claims = oa::verify_person(&attestation, paths, now)?;
            let action = person::check(&claims, &action)?;
            used.spend(&claims, now)?;
            let by = Some(claims.actor.clone());
            let device = claims.from_device();
            match action {
                person::PersonAction::Seen {
                    request_id,
                    surface,
                } => remote
                    .mark_seen_as(&request_id, &surface, by, device)
                    .await
                    .map(|seen| FleetCommandResult::person_cleanup(Some(seen))),
                person::PersonAction::Outside {
                    request_id,
                    generation,
                    waiting,
                } => remote
                    .set_waiting_outside_as(&request_id, generation, waiting, device)
                    .await
                    .map(|()| FleetCommandResult::person_cleanup(None)),
            }
            .map_err(|error| error.to_string())
        }
        other => Err(format!("not in this test: {other:?}")),
    }
}

async fn rig(capable: bool, trusted: bool) -> Rig {
    let (hub_dir, host_dir) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let hub = TrustPaths::in_dir(hub_dir.path(), hub_dir.path().join("host-id"));
    let hub_node = crate::fleet::load_or_create_node_id(&hub.node_id).unwrap();
    let paths = TrustPaths::in_dir(host_dir.path(), host_dir.path().join("host-id"));
    let node: NodeId = crate::fleet::load_or_create_node_id(&paths.node_id).unwrap();
    let trust = oa::TrustedHub {
        node_id: hub_node.clone(),
        public_key: oa::HubKey::load_or_create(&hub).unwrap().public_key(),
        label: "hub".into(),
        added_at: 0,
    };
    let hubs = if trusted { vec![trust] } else { Vec::new() };
    oa::TrustedHubs { hubs }.save(&paths.trusted_hubs).unwrap();

    let mut capabilities = vec![
        crate::fleet::FLEET_DECISION_QUEUE_CAPABILITY,
        crate::fleet::FLEET_DECISION_EXTERNAL_FILTER_CAPABILITY,
        crate::fleet::FLEET_DEVICE_REDACTION_CAPABILITY,
        crate::fleet::FLEET_DEVICE_DECISIONS_CAPABILITY,
        crate::fleet::FLEET_DECISION_SEEN_CAPABILITY,
        crate::collaboration::outside::CAPABILITY,
    ];
    if capable {
        capabilities.push(person::FLEET_CAPABILITY);
    }
    let store = Arc::new(FleetStore::new());
    let host = json!({
        "alias": "mac", "local": false, "ssh_target": "mac", "labels": {}, "annotations": {},
        "mode": "control", "state": "online", "capabilities": capabilities, "node_id": node,
        "trusted_hubs": if trusted { vec![hub_node] } else { Vec::new() },
    });
    store
        .upsert_host(serde_json::from_value(host).unwrap())
        .await;
    let (runtime, mut commands) = crate::fleet::FleetRuntime::new(store);
    let remote = CollaborationStore::in_memory(CollaborationOptions::default());
    let sent: Arc<Mutex<Vec<&'static str>>> = Arc::default();
    let (host_store, log) = (Arc::clone(&remote), Arc::clone(&sent));
    let used = person::SpentIds::new(time::OffsetDateTime::now_utc());
    tokio::spawn(async move {
        while let Some(command) = commands.recv().await {
            let result = answer(command.operation, &host_store, &paths, &used, &log).await;
            let _ = command.reply.send(result);
        }
    });
    let mut state = super::devices::followup_tests::app_state(config(true), runtime, None, None);
    state.owner_trust = Some(Arc::new(hub));
    Rig {
        state,
        remote,
        sent,
        dirs: (hub_dir, host_dir),
    }
}

impl Rig {
    async fn card(&self, fyi: bool) -> String {
        let from = Participant {
            agent_session_id: "s-1".into(),
            pane: "%1".into(),
            console: false,
            ..Participant::operator_console()
        };
        let request = NewRequest {
            body: "The nightly build is green.".into(),
            human_action: Some(HumanAction::Information),
            fyi,
            ..NewRequest::default()
        };
        let to = Participant::operator_console();
        self.remote.create(from, to, request).await.unwrap().id
    }

    async fn post(&self, bearer: &str, path: &str, body: &Value) -> (StatusCode, String) {
        let request = Request::post(path)
            .header(header::CONTENT_TYPE, "application/json")
            .header(header::AUTHORIZATION, format!("Bearer {bearer}"))
            .body(Body::from(body.to_string()))
            .unwrap();
        let response = router(self.state.clone()).oneshot(request).await.unwrap();
        let status = response.status();
        let bytes = to_bytes(response.into_body(), 1 << 20).await.unwrap();
        (status, String::from_utf8(bytes.to_vec()).unwrap())
    }

    async fn seen(&self, bearer: &str, id: &str) -> (StatusCode, String) {
        let body = json!({"request_id": id, "host": "mac"});
        self.post(bearer, "/api/decisions/seen", &body).await
    }

    async fn status(&self, id: &str) -> RequestStatus {
        let console = Participant::operator_console();
        self.remote.peek_for(&console, id).await.unwrap().status
    }

    fn sent(&self) -> Vec<&'static str> {
        std::mem::take(&mut *self.sent.lock().unwrap())
    }

    fn operator(&self) -> String {
        self.state.config.token.clone().unwrap()
    }
}

#[tokio::test]
async fn seen_is_signed_for_a_host_that_trusts_this_dashboard() {
    let rig = rig(true, true).await;
    let id = rig.card(true).await;
    let (status, body) = rig.seen(&rig.operator(), &id).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(rig.sent(), ["signed"]);
    assert_eq!(rig.status(&id).await, RequestStatus::Completed);

    // A phone that may only decide clears an FYI too, as on its own host.
    let app = router(rig.state.clone());
    let (phone, _) = super::devices::pair_for_test(&app, "decide").await;
    let id = rig.card(true).await;
    let (status, body) = rig.seen(&phone, &id).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(rig.sent(), ["signed"]);
    assert_eq!(rig.status(&id).await, RequestStatus::Completed);
}

#[tokio::test]
async fn waiting_outside_is_signed_for_a_host_that_trusts_this_dashboard() {
    let rig = rig(true, true).await;
    let id = rig.card(false).await;
    let board = super::home::scoped_board(&rig.state, 100, "owner", false, None).await;
    let card = crate::home_board::cards(&board, "needs_you")
        .find(|card| card["entry"]["request_id"] == id.as_str())
        .unwrap_or_else(|| panic!("no card for {id}: {board}"));
    let recheck = (time::OffsetDateTime::now_utc() + Duration::from_secs(86_400))
        .format(&time::format_description::well_known::Rfc3339)
        .unwrap();
    let change = json!({"authority": card["authority"], "generation": card["entry"]["generation"],
        "waiting": {"note": "asked the vendor", "recheck_at": recheck}});
    let (status, body) = rig
        .post(&rig.operator(), "/api/decisions/outside", &change)
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
    assert_eq!(rig.sent(), ["signed"]);
    let console = Participant::operator_console();
    let row = rig.remote.peek_for(&console, &id).await.unwrap();
    assert!(row.waiting_outside(time::OffsetDateTime::now_utc()));
}

#[tokio::test]
async fn an_untrusting_or_older_host_gets_the_plain_request() {
    let untrusting = rig(true, false).await;
    let id = untrusting.card(true).await;
    let (status, body) = untrusting.seen(&untrusting.operator(), &id).await;
    assert_eq!(status, StatusCode::BAD_GATEWAY, "{body}");
    assert!(body.contains("tend fleet trust-hub add"), "{body}");
    // It looked once more before giving up on a signature.
    assert_eq!(untrusting.sent(), ["refresh", "plain"]);
    assert_eq!(untrusting.status(&id).await, RequestStatus::Queued);

    let older = rig(false, true).await;
    let id = older.card(true).await;
    let (status, body) = older.seen(&older.operator(), &id).await;
    assert_eq!(status, StatusCode::BAD_GATEWAY, "{body}");
    assert!(!body.contains("trust-hub"), "{body}");
    assert_eq!(older.sent(), ["plain"]);
}

/// A host that stopped trusting this dashboard since its last snapshot
/// refuses, and the refusal is final: no plain retry.
#[tokio::test]
async fn a_refused_signature_is_not_retried_unsigned() {
    let rig = rig(true, true).await;
    let id = rig.card(true).await;
    let trusted = rig.dirs.1.path().join("trusted-hubs.json");
    oa::TrustedHubs::default().save(&trusted).unwrap();
    let (status, body) = rig.seen(&rig.operator(), &id).await;
    assert_eq!(status, StatusCode::BAD_GATEWAY, "{body}");
    assert!(body.contains("does not trust hub"), "{body}");
    assert_eq!(rig.sent(), ["signed"]);
    assert_eq!(rig.status(&id).await, RequestStatus::Queued);
}

#[tokio::test]
async fn nobody_signs_without_a_person() {
    let rig = rig(true, true).await;
    // No credential, a wrong one, and a dashboard that has no token.
    let headers = HeaderMap::new();
    assert!(Signer::of(&rig.state, &headers, None).is_none());
    let mut wrong = HeaderMap::new();
    wrong.insert(header::AUTHORIZATION, "Bearer nope".parse().unwrap());
    assert!(Signer::of(&rig.state, &wrong, None).is_none());
    let mut open = rig.state.clone();
    let mut config = (*open.config).clone();
    config.token = None;
    open.config = Arc::new(config);
    assert!(Signer::of(&open, &headers, None).is_none());

    // A paired phone is a person; a remote MCP client is an agent.
    let app = router(rig.state.clone());
    let (phone, id) = super::devices::pair_for_test(&app, "operate").await;
    let mut device = rig
        .state
        .devices
        .authenticate(Some(&format!("Bearer {phone}")))
        .unwrap();
    assert!(Signer::of(&rig.state, &headers, Some(&device)).is_some());
    device.client = Some("client".into());
    assert!(Signer::of(&rig.state, &headers, Some(&device)).is_none());

    // Removed between the request and the signature: nothing is sent.
    device.client = None;
    let signer = Signer::of(&rig.state, &headers, Some(&device));
    let fyi = rig.card(true).await;
    let path = format!("/api/devices/{id}/remove");
    let (status, body) = rig.post(&rig.operator(), &path, &json!({})).await;
    assert!(status.is_success(), "{body}");
    let action = person::PersonAction::Seen {
        request_id: fyi.clone(),
        surface: "ios".into(),
    };
    let attempt = super::person_sign::send(&rig.state, "mac", &action, signer.as_ref()).await;
    let super::person_sign::Attempt::Signed(Err(error)) = attempt else {
        panic!("a removed device was signed for");
    };
    assert!(error.contains("no longer paired"), "{error}");
    assert!(rig.sent().is_empty());
    assert_eq!(rig.status(&fyi).await, RequestStatus::Queued);
}
