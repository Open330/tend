//! One recovery episode replayed through the production store: an item the
//! daemon opened, closed stale because its recipient was confirmed gone
//! while the original request stayed interrupted, a restart and repeated
//! reconciles, then the recipient's return and an answered decision. The
//! derived [`RecoveryState`] must never read a stale link as answerable, no
//! pass may mint a duplicate item, and the held work is never expired,
//! resent or rebound.
use crate::collaboration::subject_check::GoneCause;
use crate::collaboration::system_asks::{self, Gone, Scope, SystemAskCloseReason, SystemAskCloser};
use crate::collaboration::{
    CollaborationOptions, CollaborationRequest, CollaborationStore, NewRequest, Participant,
    RecoveryKind, RecoveryState, RequestStatus,
};
use crate::event::{AgentEvent, AgentId};
use crate::{Agent, AgentKind, AgentState};
use std::collections::HashMap;
use time::OffsetDateTime;

/// A Codex worker row and its participant, as the recovery tests build them.
async fn actor(pane: &str, session: &str) -> (Participant, Agent) {
    let store = crate::state::Store::shared();
    store
        .apply(&AgentEvent::Started {
            id: AgentId {
                kind: AgentKind::Codex,
                session_id: session.into(),
                surface: None,
                pane: Some(pane.into()),
                tmux_socket: Some("default".into()),
                cwd: None,
            },
            at: OffsetDateTime::now_utc(),
        })
        .await;
    let mut agent = store.snapshot().await.remove(0);
    agent.state = AgentState::Working;
    let participant = serde_json::from_value(serde_json::json!({
        "launch_purpose":"worker", "agent_kind":"codex", "agent_session_id":session, "pane":pane, "socket":"default",
        "room":{"host":"tmux","socket":"default","window_id":"@1"}, "state":"working"
    }))
    .unwrap();
    (participant, agent)
}

async fn row(store: &CollaborationStore, id: &str) -> CollaborationRequest {
    store.requests.read().await.get(id).cloned().unwrap()
}

/// Recovery items the daemon minted for `parent`, oldest first.
async fn items(store: &CollaborationStore, parent: &str) -> Vec<CollaborationRequest> {
    let mut items: Vec<_> = store
        .requests
        .read()
        .await
        .values()
        .filter(|r| {
            r.from.agent_session_id == "tend:peer-recovery"
                && r.parent_request_id.as_deref() == Some(parent)
        })
        .cloned()
        .collect();
    items.sort_by_key(|r| r.created_at);
    items
}

/// The held work itself: what no recovery pass may change.
fn held(parent: &CollaborationRequest) -> impl PartialEq + std::fmt::Debug {
    (
        parent.status,
        parent.reply.clone(),
        parent.to.clone(),
        parent.claimed_at,
        parent.notified_at,
        parent.wake_delivery,
        parent.dispatch_id.clone(),
    )
}

/// Close `ask` as the subject check does once its recipient is confirmed
/// gone: the production settle pass with a `gone` entry, committed as is.
async fn close_confirmed_gone(store: &CollaborationStore, ask: &str, agents: &[Agent]) {
    let now = OffsetDateTime::now_utc();
    let gone = HashMap::from([(
        ask.to_owned(),
        Gone {
            cause: GoneCause::PaneGone,
            since: now - time::Duration::hours(1),
        },
    )]);
    let base = store.requests.read().await.clone();
    let mut view = system_asks::View {
        base: &base,
        overlay: HashMap::new(),
    };
    let settled = system_asks::settle(
        &mut view,
        agents,
        now,
        Scope::Managed,
        SystemAskCloser::Daemon,
        &gone,
    );
    assert_eq!(settled.len(), 1, "{settled:?}");
    assert_eq!(settled[0].subject_gone, Some(GoneCause::PaneGone));
    let changed: Vec<_> = view.overlay.into_values().collect();
    store.commit_request_rows(&changed).await.unwrap();
}

#[allow(clippy::too_many_lines)] // One episode, end to end.
#[tokio::test]
async fn a_stale_recovery_link_survives_restart_without_reopening_replaying_or_duplicating() {
    let dir = tempfile::tempdir().unwrap();
    let options = CollaborationOptions {
        path: Some(dir.path().join("mailbox.json")),
        ..CollaborationOptions::default()
    };
    let store = CollaborationStore::load(options.clone()).await.unwrap();
    let (sender, mut coordinator) = actor("%1", "sender").await;
    let (recipient, mut peer) = actor("%2", "peer").await;
    let parent = store
        .create(
            sender.clone(),
            recipient.clone(),
            NewRequest {
                body: "review".into(),
                ..NewRequest::default()
            },
        )
        .await
        .unwrap();
    store.claim_by_id(&recipient, &parent.id).await.unwrap();
    // The coordinator cannot act, so the person is asked at once.
    coordinator.state = AgentState::Error;
    peer.state = AgentState::Stopped;
    let agents = [coordinator.clone(), peer.clone()];
    store.reconcile_peer_interruptions(&agents).await.unwrap();
    let interrupted = row(&store, &parent.id).await;
    let baseline = held(&interrupted);
    let first = items(&store, &parent.id).await;
    assert_eq!(first.len(), 1);
    let first = first.into_iter().next().unwrap();
    assert!(first.needs_human_response());
    assert_eq!(
        interrupted.recovery_state(Some(&first)),
        RecoveryState::Open
    );
    assert_eq!(interrupted.recovery_kind(), Some(RecoveryKind::Other));

    // Confirmed gone: the item closes stale while the request stays held.
    close_confirmed_gone(&store, &first.id, &agents).await;
    let closed = row(&store, &first.id).await;
    assert_eq!(closed.status, RequestStatus::Cancelled);
    assert!(closed.reply.is_none());
    let closure = closed.system_ask.as_ref().unwrap().closed.clone().unwrap();
    assert_eq!(closure.reason, SystemAskCloseReason::Stale);
    assert_eq!(closure.subject_gone, Some(GoneCause::PaneGone));
    let still = row(&store, &parent.id).await;
    assert!(still.peer_interrupted(), "the original stays interrupted");
    assert_eq!(held(&still), baseline);
    let link = still.interruption.as_ref().unwrap();
    assert_eq!(link.action_request_id.as_deref(), Some(first.id.as_str()));
    let stale = still.recovery_state(Some(&closed));
    assert_eq!(stale, RecoveryState::Closed);
    // An unresolved or mismatched target is unproven, never open.
    assert_eq!(still.recovery_state(None), RecoveryState::Unverified);
    assert_eq!(
        still.recovery_state(Some(&still)),
        RecoveryState::Unverified
    );

    // Restart, then reconcile while the recipient is still gone: the stale
    // link holds, nothing is reopened, re-minted, expired or replayed.
    drop(store);
    let store = CollaborationStore::load(options.clone()).await.unwrap();
    for _pass in 0..3 {
        store.reconcile_peer_interruptions(&agents).await.unwrap();
        store.sweep_system_asks(&agents).await.unwrap();
    }
    let changes = store.subscribe();
    store.reconcile_peer_interruptions(&agents).await.unwrap();
    assert!(
        !changes.has_changed().unwrap(),
        "a settled pass writes nothing"
    );
    assert_eq!(
        items(&store, &parent.id).await.len(),
        1,
        "no duplicate item"
    );
    assert!(store.pending_human_notifications().await.is_empty());
    let reloaded = row(&store, &parent.id).await;
    assert!(reloaded.peer_interrupted());
    assert_eq!(
        held(&reloaded),
        baseline,
        "held work is not expired or replayed"
    );
    let closed = row(&store, &first.id).await;
    assert_eq!(closed.status, RequestStatus::Cancelled);
    assert_ne!(reloaded.recovery_state(Some(&closed)), RecoveryState::Open);
    assert_eq!(reloaded.recovery_state(Some(&closed)), stale);

    // The recipient is live again and still failing: asked exactly once more.
    peer.state = AgentState::Error;
    let agents = [coordinator, peer];
    for _pass in 0..3 {
        store.reconcile_peer_interruptions(&agents).await.unwrap();
    }
    let all = items(&store, &parent.id).await;
    assert_eq!(all.len(), 2, "one re-ask, not one per pass");
    let second = all[1].clone();
    assert!(second.needs_human_response());
    let asked = row(&store, &parent.id).await;
    assert_eq!(
        asked
            .interruption
            .as_ref()
            .unwrap()
            .action_request_id
            .as_deref(),
        Some(second.id.as_str())
    );
    assert_eq!(asked.recovery_state(Some(&second)), RecoveryState::Open);
    assert_eq!(
        asked.recovery_state(Some(&row(&store, &first.id).await)),
        RecoveryState::Unverified,
        "the superseded item no longer matches the link"
    );

    // The person decides; the decision lands on the request, durably.
    store
        .reply(
            &second.to,
            &second.id,
            RequestStatus::Completed,
            "Wait; do not reassign".into(),
            vec![],
        )
        .await
        .unwrap();
    store.reconcile_peer_interruptions(&agents).await.unwrap();
    drop(store);
    let store = CollaborationStore::load(options).await.unwrap();
    for _pass in 0..3 {
        store.reconcile_peer_interruptions(&agents).await.unwrap();
    }
    let decided = row(&store, &parent.id).await;
    let answered = row(&store, &second.id).await;
    assert_eq!(
        decided
            .interruption
            .as_ref()
            .unwrap()
            .decision
            .as_ref()
            .unwrap()
            .body,
        "Wait; do not reassign"
    );
    assert_eq!(
        decided.recovery_state(Some(&answered)),
        RecoveryState::Answered
    );
    assert_eq!(held(&decided), baseline, "a decision restarts nothing");
    assert_eq!(
        items(&store, &parent.id).await.len(),
        2,
        "no item after the answer"
    );
    assert!(store.pending_human_notifications().await.is_empty());
    let (open, _) = store.open_human_requests(10).await.unwrap();
    assert!(open.is_empty(), "{open:?}");
}
