//! A paired device approving a card on another Fleet host: this dashboard
//! signs as the device's Fleet hub and the host records the verified
//! decision (`decision_attested.rs`). The fake host verifies and records
//! exactly as a host's daemon does (`owner_attestation::verify`,
//! `check_approval`, `approval_record`, `reply_for_device`).
use super::followup_tests::{app_state, config};
use super::tests::{call, pair_with};
use crate::collaboration::{
    ApprovalDecision, CollaborationOptions, CollaborationStore, HumanAction, NewRequest,
    Participant, RequestStatus, RoomId,
};
use crate::dashboard::server::{router, AppState};
use crate::fleet::{FleetCommandResult, FleetOperation, FleetStore, HostAccessMode};
use crate::owner_attestation::{self as oa, TrustPaths};
use axum::http::StatusCode;
use axum::Router;
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};

struct Rig {
    state: AppState,
    app: Router,
    remote: Arc<CollaborationStore>,
    card: String,
    store: Arc<FleetStore>,
    target: TrustPaths,
    /// Fleet operations the host was asked.
    sent: Arc<Mutex<Vec<&'static str>>>,
    /// The node each Fleet command was pinned to (`None`: alias only).
    pins: Arc<Mutex<Vec<Option<crate::fleet::NodeId>>>>,
    /// mini's node.
    node: crate::fleet::NodeId,
    _dirs: (tempfile::TempDir, tempfile::TempDir),
}

async fn approval_card(remote: &CollaborationStore) -> String {
    let sender = Participant {
        server_started_at: None,
        agent_session_id: "s-1".into(),
        pane: "%1".into(),
        socket: Some("default".into()),
        room: RoomId {
            host: "tmux".into(),
            socket: Some("default".into()),
            window_id: "@1".into(),
        },
        ..Participant::operator_console()
    };
    remote
        .create(
            sender,
            Participant::operator_console(),
            NewRequest {
                body: "May I force-push the release branch?".into(),
                human_action: Some(HumanAction::Approval),
                ..NewRequest::default()
            },
        )
        .await
        .unwrap()
        .id
}

/// `capable`: mini's relay verifies attested approvals. `trusted`: it
/// trusts this dashboard's hub key.
#[allow(clippy::too_many_lines)] // one fixture: keys, trust, host and its fake relay
async fn approval_rig(capable: bool, trusted: bool, mode: HostAccessMode) -> Rig {
    let (hub_dir, target_dir) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let hub = TrustPaths::in_dir(hub_dir.path(), hub_dir.path().join("host-id"));
    let hub_node = crate::fleet::load_or_create_node_id(&hub.node_id).unwrap();
    let hub_key = oa::HubKey::load_or_create(&hub).unwrap();
    let target = TrustPaths::in_dir(target_dir.path(), target_dir.path().join("host-id"));
    let target_node = crate::fleet::load_or_create_node_id(&target.node_id).unwrap();
    oa::TrustedHubs {
        hubs: vec![oa::TrustedHub {
            node_id: hub_node.clone(),
            public_key: hub_key.public_key(),
            label: "hub".into(),
            added_at: 0,
        }],
    }
    .save(&target.trusted_hubs)
    .unwrap();

    let remote = CollaborationStore::in_memory(CollaborationOptions::default());
    let card = approval_card(&remote).await;
    let store = Arc::new(FleetStore::new());
    let host = |alias: &str| -> crate::fleet::FleetHostSnapshot {
        serde_json::from_value(json!({
            "alias": alias, "local": false, "ssh_target": alias, "labels": {}, "annotations": {},
            "mode": "observe", "state": "online", "capabilities": [],
        }))
        .unwrap()
    };
    let mut here = host("here");
    here.local = true;
    let mut mini = host("mini");
    mini.mode = mode;
    let target_node_id = target_node.clone();
    mini.node_id = Some(target_node);
    mini.capabilities = vec![crate::fleet::FLEET_DEVICE_DECISIONS_CAPABILITY.into()];
    if capable {
        mini.capabilities.push(oa::FLEET_APPROVAL_CAPABILITY.into());
    }
    if trusted {
        mini.trusted_hubs = vec![hub_node];
    }
    store.upsert_host(here).await;
    store.upsert_host(mini).await;
    let (runtime, mut commands) = crate::fleet::FleetRuntime::new(Arc::clone(&store));
    let sent: Arc<Mutex<Vec<&'static str>>> = Arc::default();
    let pins: Arc<Mutex<Vec<Option<crate::fleet::NodeId>>>> = Arc::default();
    let (seen, host_store, paths) = (Arc::clone(&sent), Arc::clone(&remote), target.clone());
    let pinned = Arc::clone(&pins);
    tokio::spawn(async move {
        while let Some(command) = commands.recv().await {
            let console = Participant::operator_console();
            pinned.lock().unwrap().push(command.expected_node.clone());
            let result = match command.operation {
                FleetOperation::Refresh => {
                    seen.lock().unwrap().push("refresh");
                    Ok(FleetCommandResult::accepted("refreshed"))
                }
                FleetOperation::CollaborationGet { request_id, .. } => host_store
                    .peek_for(&console, &request_id)
                    .await
                    .map(FleetCommandResult::collaboration_request)
                    .map_err(|e| e.to_string()),
                FleetOperation::DecisionApprovalAttested { input, attestation } => {
                    seen.lock().unwrap().push("approval_attested");
                    match oa::verify(&attestation, &paths, time::OffsetDateTime::now_utc())
                        .and_then(|(claims, owner)| {
                            oa::check_approval(&claims, &input).map(|()| owner)
                        }) {
                        Err(refused) => Err(refused),
                        Ok(owner) => {
                            let status = input.status();
                            let (approval, submission) = oa::approval_record(&input, owner);
                            host_store
                                .reply_for_device(
                                    &console,
                                    &input.request_id,
                                    status,
                                    input.note.clone(),
                                    None,
                                    Some(approval),
                                    Some(input.generation),
                                    Some(submission),
                                )
                                .await
                                .map(FleetCommandResult::collaboration_request)
                                .map_err(|e| e.to_string())
                        }
                    }
                }
                other => Err(format!("unexpected {other:?}")),
            };
            let _ = command.reply.send(result);
        }
    });
    let mut state = app_state(config(true), runtime, None, None);
    state.owner_trust = Some(Arc::new(hub));
    let app = router(state.clone());
    Rig {
        state,
        app,
        remote,
        card,
        store,
        target,
        sent,
        pins,
        node: target_node_id,
        _dirs: (hub_dir, target_dir),
    }
}

impl Rig {
    async fn generation(&self) -> u64 {
        self.remote
            .peek_for(&Participant::operator_console(), &self.card)
            .await
            .unwrap()
            .generation()
    }

    async fn answer(&self, token: &str, body: Value) -> (StatusCode, Value) {
        call(
            &self.app,
            "POST",
            &format!("/api/decisions/requests/{}", self.card),
            Some(token),
            Some(body),
        )
        .await
    }

    async fn approve(&self, token: &str, decision: &str, key: &str) -> (StatusCode, Value) {
        let generation = self.generation().await;
        self.answer(
            token,
            json!({"answer": "", "host": "mini", "approval": decision,
                "submission": key, "generation": generation}),
        )
        .await
    }

    async fn reply(&self) -> Option<crate::collaboration::CollaborationReply> {
        self.remote
            .peek_for(&Participant::operator_console(), &self.card)
            .await
            .unwrap()
            .reply
    }

    fn sent(&self) -> Vec<&'static str> {
        self.sent.lock().unwrap().clone()
    }
}

fn key() -> String {
    uuid::Uuid::new_v4().to_string()
}

#[tokio::test]
async fn an_operate_device_approves_a_card_on_another_host_as_the_owner() {
    let rig = approval_rig(true, true, HostAccessMode::Control).await;
    let (token, _) = pair_with(&rig.app, "phone", Some("operate"), Some("operate")).await;
    let submission = key();
    let generation = rig.generation().await;
    let (status, out) = rig.approve(&token, "approved", &submission).await;
    assert_eq!(status, StatusCode::OK, "{out}");
    assert_eq!(out["receipt"]["state"], "recorded");
    assert_eq!(out["verified"], true);

    let reply = rig.reply().await.expect("recorded on the host");
    assert_eq!(reply.status, RequestStatus::Completed);
    assert_eq!(reply.body, "Approved.");
    let approval = reply.operator_approval.as_ref().unwrap();
    assert_eq!(approval.decision, ApprovalDecision::Approved);
    let stamp = approval.attested.as_ref().expect("verified on the host");
    let device = rig.state.devices.list()[0].clone();
    assert_eq!(stamp.device_id, device.id);
    assert_eq!(stamp.attestation_id, submission);
    let submitted = reply.submission.as_ref().unwrap();
    assert_eq!(submitted.actor, format!("device:{}", device.id));

    // The same decision again (a retry after a lost answer) is the same
    // receipt, under a fresh signature.
    let (status, again) = rig
        .answer(
            &token,
            json!({"answer": "", "host": "mini", "approval": "approved",
                "submission": submission, "generation": generation}),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{again}");
    assert_eq!(again["receipt"]["state"], "recorded");
    assert_eq!(rig.sent(), ["approval_attested", "approval_attested"]);
}

#[tokio::test]
async fn a_decline_is_recorded_with_its_reason() {
    let rig = approval_rig(true, true, HostAccessMode::Control).await;
    let (token, _) = pair_with(&rig.app, "phone", Some("operate"), Some("operate")).await;
    let generation = rig.generation().await;
    let (status, out) = rig
        .answer(
            &token,
            json!({"answer": "Not on a Friday.", "host": "mini", "approval": "declined",
                "submission": key(), "generation": generation}),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{out}");
    let reply = rig.reply().await.unwrap();
    assert_eq!(reply.status, RequestStatus::Declined);
    assert!(reply.body.contains("Not on a Friday."), "{}", reply.body);
    assert_eq!(
        reply.operator_approval.unwrap().decision,
        ApprovalDecision::Declined
    );
}

#[tokio::test]
async fn devices_without_operate_and_observe_only_hosts_keep_the_refusal() {
    let rig = approval_rig(true, true, HostAccessMode::Control).await;
    let (decide, _) = pair_with(&rig.app, "tablet", Some("decide"), Some("decide")).await;
    let (status, out) = rig.approve(&decide, "approved", &key()).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{out}");
    assert!(out["error"].as_str().unwrap().contains("operate"), "{out}");

    let observe = approval_rig(true, true, HostAccessMode::Observe).await;
    let (token, _) = pair_with(&observe.app, "phone", Some("operate"), Some("operate")).await;
    let (status, out) = observe.approve(&token, "approved", &key()).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{out}");
    assert!(out["error"].as_str().unwrap().contains("observe-only"));
    assert!(rig.reply().await.is_none() && observe.reply().await.is_none());
    assert!(rig.sent().is_empty() && observe.sent().is_empty());
}

#[tokio::test]
async fn an_older_or_untrusting_host_is_told_what_to_do_and_nothing_is_sent() {
    let older = approval_rig(false, true, HostAccessMode::Control).await;
    let (token, _) = pair_with(&older.app, "phone", Some("operate"), Some("operate")).await;
    let (status, out) = older.approve(&token, "approved", &key()).await;
    assert_eq!(status, StatusCode::CONFLICT, "{out}");
    assert!(out["error"]
        .as_str()
        .unwrap()
        .contains("upgrade tend on mini"));
    assert!(older.sent().is_empty());

    let untrusting = approval_rig(true, false, HostAccessMode::Control).await;
    let (token, _) = pair_with(&untrusting.app, "phone", Some("operate"), Some("operate")).await;
    let (status, out) = untrusting.approve(&token, "approved", &key()).await;
    assert_eq!(status, StatusCode::CONFLICT, "{out}");
    assert!(out["error"].as_str().unwrap().contains("trust-hub add"));
    // It looked once more before refusing; nothing was signed or sent.
    assert_eq!(untrusting.sent(), ["refresh"]);
    assert!(untrusting.reply().await.is_none());
}

#[tokio::test]
async fn a_hub_removed_from_the_hosts_trust_is_refused_there() {
    let rig = approval_rig(true, true, HostAccessMode::Control).await;
    let (token, _) = pair_with(&rig.app, "phone", Some("operate"), Some("operate")).await;
    oa::TrustedHubs::default()
        .save(&rig.target.trusted_hubs)
        .unwrap();
    let (status, out) = rig.approve(&token, "approved", &key()).await;
    assert_eq!(status, StatusCode::CONFLICT, "{out}");
    assert!(out["error"]
        .as_str()
        .unwrap()
        .contains("nothing was recorded"));
    assert!(rig.reply().await.is_none());
    let _ = &rig.store;
}

#[tokio::test]
async fn a_plain_answer_or_a_missing_key_is_not_an_approval() {
    let rig = approval_rig(true, true, HostAccessMode::Control).await;
    let (token, _) = pair_with(&rig.app, "phone", Some("operate"), Some("operate")).await;
    let (status, out) = rig
        .answer(&token, json!({"answer": "yes go ahead", "host": "mini"}))
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{out}");
    assert!(out["error"]
        .as_str()
        .unwrap()
        .contains("approve or decline"));
    let (status, out) = rig
        .answer(
            &token,
            json!({"answer": "", "host": "mini", "approval": "approved"}),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{out}");
    assert!(rig.reply().await.is_none());
    assert!(!rig.sent().contains(&"approval_attested"));
}

#[tokio::test]
async fn an_answer_at_the_host_first_wins() {
    let rig = approval_rig(true, true, HostAccessMode::Control).await;
    let (token, _) = pair_with(&rig.app, "phone", Some("operate"), Some("operate")).await;
    let generation = rig.generation().await;
    rig.remote
        .reply_as_operator(
            &Participant::operator_console(),
            &rig.card,
            RequestStatus::Completed,
            "Approved at the desk.".into(),
            None,
            None,
            None,
        )
        .await
        .unwrap();
    let (status, out) = rig
        .answer(
            &token,
            json!({"answer": "", "host": "mini", "approval": "declined",
                "submission": key(), "generation": generation}),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{out}");
    assert_eq!(rig.reply().await.unwrap().body, "Approved at the desk.");
}

#[tokio::test]
async fn declined_true_on_an_approval_card_is_an_attested_decline() {
    let rig = approval_rig(true, true, HostAccessMode::Control).await;
    let (token, _) = pair_with(&rig.app, "phone", Some("operate"), Some("operate")).await;
    let generation = rig.generation().await;
    let (status, out) = rig
        .answer(
            &token,
            json!({"answer": "Wait for the freeze to end.", "host": "mini", "declined": true,
                "submission": key(), "generation": generation}),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{out}");
    let reply = rig.reply().await.unwrap();
    assert_eq!(reply.status, RequestStatus::Declined);
    let approval = reply.operator_approval.unwrap();
    assert_eq!(approval.decision, ApprovalDecision::Declined);
    assert!(approval.attested.is_some());
}

#[tokio::test]
async fn a_racing_local_answer_and_device_decision_have_exactly_one_winner() {
    for _ in 0..8 {
        let rig = approval_rig(true, true, HostAccessMode::Control).await;
        let (token, _) = pair_with(&rig.app, "phone", Some("operate"), Some("operate")).await;
        let generation = rig.generation().await;
        let (remote, card) = (Arc::clone(&rig.remote), rig.card.clone());
        let local = tokio::spawn(async move {
            remote
                .reply_as_operator(
                    &Participant::operator_console(),
                    &card,
                    RequestStatus::Completed,
                    "Approved at the desk.".into(),
                    None,
                    None,
                    None,
                )
                .await
                .is_ok()
        });
        let (status, out) = rig
            .answer(
                &token,
                json!({"answer": "", "host": "mini", "approval": "declined",
                    "submission": key(), "generation": generation}),
            )
            .await;
        let local_won = local.await.unwrap();
        let device_won = status == StatusCode::OK;
        assert!(
            local_won ^ device_won,
            "exactly one: local {local_won}, device {status} {out}"
        );
        let reply = rig.reply().await.unwrap();
        if device_won {
            assert_eq!(reply.status, RequestStatus::Declined);
            assert!(reply.operator_approval.unwrap().attested.is_some());
        } else {
            assert_eq!(reply.body, "Approved at the desk.");
            assert_eq!(status, StatusCode::CONFLICT, "{out}");
        }
    }
}

#[tokio::test]
async fn a_devices_reads_and_writes_on_another_host_are_pinned_to_its_node() {
    let rig = approval_rig(true, true, HostAccessMode::Control).await;
    let (token, _) = pair_with(&rig.app, "phone", Some("operate"), Some("operate")).await;
    let generation = rig.generation().await;
    // A plain answer (read, refused) and a declined:true decline (read,
    // then the attested write): every command names mini's node.
    let _ = rig
        .answer(&token, json!({"answer": "sure", "host": "mini"}))
        .await;
    let (status, out) = rig
        .answer(
            &token,
            json!({"answer": "", "host": "mini", "declined": true,
                "submission": key(), "generation": generation}),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{out}");
    let pins = rig.pins.lock().unwrap().clone();
    assert!(pins.len() >= 3, "{pins:?}");
    assert!(
        pins.iter().all(|pin| pin.as_ref() == Some(&rig.node)),
        "{pins:?}"
    );
}

/// What the clients read: an operate device learns it approves another
/// host's card here (`remote_approvals`, the host's `owner_approvals`), a
/// decide-only device does not, and the host's history names the device
/// and hub that made the decision.
#[tokio::test]
async fn clients_learn_where_a_device_approves_and_history_names_it() {
    let rig = approval_rig(true, true, HostAccessMode::Control).await;
    let (operate, _) = pair_with(&rig.app, "phone", Some("operate"), Some("operate")).await;
    let (decide, _) = pair_with(&rig.app, "tablet", Some("decide"), Some("decide")).await;
    // A relay that filters external cards, so a device reads its queue.
    let mut mini = rig
        .store
        .snapshot_selected(None)
        .await
        .hosts
        .into_iter()
        .find(|host| host.alias == "mini")
        .unwrap();
    mini.capabilities.extend([
        crate::fleet::FLEET_DECISION_EXTERNAL_FILTER_CAPABILITY.into(),
        crate::fleet::FLEET_DECISION_QUEUE_CAPABILITY.into(),
        crate::fleet::FLEET_DEVICE_REDACTION_CAPABILITY.into(),
    ]);
    rig.store.upsert_host(mini).await;
    let (status, out) = call(&rig.app, "GET", "/api/decisions", Some(&operate), None).await;
    assert_eq!(status, StatusCode::OK, "{out}");
    assert_eq!(out["remote_approvals"], true);
    let mini = out["hosts"]
        .as_array()
        .unwrap()
        .iter()
        .find(|host| host["alias"] == "mini")
        .cloned()
        .unwrap();
    assert_eq!(mini["owner_approvals"], true, "{mini}");
    let (_, out) = call(&rig.app, "GET", "/api/decisions", Some(&decide), None).await;
    assert_eq!(out["remote_approvals"], false);
    // The app's Home and Your turn say the same.
    for route in ["/api/device/home", "/api/decisions/turn"] {
        let (status, out) = call(&rig.app, "GET", route, Some(&operate), None).await;
        assert_eq!(status, StatusCode::OK, "{route}: {out}");
        assert_eq!(out["remote_approvals"], true, "{route}");
        let mini = out["decision_hosts"]
            .as_array()
            .unwrap()
            .iter()
            .find(|host| host["alias"] == "mini")
            .cloned()
            .unwrap();
        assert_eq!(mini["owner_approvals"], true, "{route}: {mini}");
    }

    let (status, out) = rig.approve(&operate, "approved", &key()).await;
    assert_eq!(status, StatusCode::OK, "{out}");
    let request = rig
        .remote
        .peek_for(&Participant::operator_console(), &rig.card)
        .await
        .unwrap();
    let stamp = request
        .reply
        .as_ref()
        .and_then(|reply| reply.operator_approval.as_ref())
        .and_then(|approval| approval.attested.as_deref())
        .cloned()
        .unwrap();
    let history = crate::decision_queue::assemble_history(Vec::new(), &[request], 10);
    let shown = serde_json::to_value(&history.items[0]).unwrap();
    assert_eq!(
        shown["verified_by"],
        json!({"device": stamp.device_label, "hub": stamp.hub_label, "hub_node_id": stamp.hub_node})
    );
}
