use super::*;
use crate::backend::HostKind;
use crate::collaboration::sender_follow::SenderFollowState;
use crate::collaboration::{
    CollaborationOptions, CollaborationUpdate, HumanAction, NewRequest, PeerInterruption,
    RecipientSlot, WakeDeliveryState,
};
use crate::event::{AgentEvent, AgentId, AgentKind};
use crate::subject_evidence::{HostScan, PaneScan, ScannedPane, ServerAnswer, UnnamedAgent};

type Change = fn(&mut CollaborationRequest);

const WEEK: u64 = 7 * 86_400;

fn agent(pane: &str, session: &str) -> Participant {
    serde_json::from_value(serde_json::json!({
        "agent_kind": "claude_code", "agent_session_id": session,
        "pane": pane, "socket": "default",
        "room": {"host": "tmux", "socket": "default", "window_id": "@1"}, "state": "idle"
    }))
    .unwrap()
}

/// A pane inventory; its content matters only to slot successors.
fn panes() -> Vec<PaneInfo> {
    vec![serde_json::from_value(serde_json::json!({
        "pane_id": "%9", "session": "main", "window_id": "@1",
        "window_index": "0", "pane_index": "0", "tty": "",
        "current_command": "claude", "title": "", "pane_pid": 0,
        "socket": "default"
    }))
    .unwrap()]
}

fn scan() -> PaneScan {
    PaneScan {
        at: OffsetDateTime::now_utc(),
        processes_read: true,
        outside: Vec::new(),
        outside_resumed: Vec::new(),
        hosts: vec![HostScan {
            kind: HostKind::Tmux,
            complete: true,
            servers: vec![ServerAnswer {
                endpoint: "default".into(),
                running: true,
                incarnation: None,
            }],
            panes: vec![ScannedPane {
                pane_id: "%9".into(),
                endpoint: Some("default".into()),
                foreground: "claude".into(),
                agent_process: Some(true),
                resumed: vec!["main".into()],
                unnamed: Vec::new(),
            }],
        }],
    }
}

/// `main` lives in `%9`; the pane the sender had, `%8`, is gone.
async fn registry(scan: PaneScan) -> crate::state::Store {
    let registry = crate::state::Store::default();
    start(&registry, "%9", "main").await;
    registry.subject_observations().set_scan(scan);
    registry
}

async fn start(registry: &crate::state::Store, pane: &str, session: &str) {
    registry
        .apply(&AgentEvent::Started {
            id: AgentId {
                kind: AgentKind::ClaudeCode,
                session_id: session.into(),
                surface: None,
                pane: Some(pane.into()),
                tmux_socket: Some("default".into()),
                cwd: None,
            },
            at: OffsetDateTime::now_utc(),
        })
        .await;
}

async fn load(dir: &tempfile::TempDir) -> std::sync::Arc<CollaborationStore> {
    CollaborationStore::load(CollaborationOptions {
        path: Some(dir.path().join("requests.sqlite3")),
        ..CollaborationOptions::default()
    })
    .await
    .unwrap()
}

/// A report `worker` sent to `main` thirty days ago, which `main` claimed.
async fn report(store: &CollaborationStore, change: Change) -> String {
    let main = agent("%9", "main");
    let request = store
        .create(
            agent("%8", "worker"),
            main.clone(),
            NewRequest {
                kind: RequestKind::Question,
                expects_reply: true,
                body: "\n  Step 3 done, going on\nmore".into(),
                ..NewRequest::default()
            },
        )
        .await
        .unwrap();
    store.claim_by_id(&main, &request.id).await.unwrap();
    let mut row = store.requests.read().await[&request.id].clone();
    row.created_at = OffsetDateTime::now_utc() - time::Duration::days(30);
    row.claimed_at = Some(row.created_at);
    row.notified_at = None;
    change(&mut row);
    store.commit_request_rows(&[row]).await.unwrap();
    request.id
}

async fn preview(store: &CollaborationStore, registry: &crate::state::Store) -> OrphanReports {
    store
        .close_orphans(WEEK, None, registry, &[agent("%9", "main")], &panes())
        .await
        .unwrap()
}

#[tokio::test]
async fn a_gone_senders_report_is_previewed_then_closed_with_its_reason_and_asks_nobody() {
    let dir = tempfile::tempdir().unwrap();
    let store = load(&dir).await;
    let registry = registry(scan()).await;
    let id = report(&store, |_| {}).await;
    let before = store.requests.read().await.clone();
    let changes = store.subscribe();

    let seen = preview(&store, &registry).await;
    assert_eq!(seen.requests.len(), 1);
    assert_eq!(seen.requests[0].request_id, id);
    assert_eq!(seen.requests[0].opening, "Step 3 done, going on");
    assert_eq!(seen.requests[0].causes, [GoneCause::PaneGone]);
    assert!(!seen.closed);
    assert_eq!(
        *store.requests.read().await,
        before,
        "a preview writes nothing"
    );
    assert!(!changes.has_changed().unwrap());

    let participants = [agent("%9", "main")];
    let close = |reason: &'static str, revision: String| {
        let (store, registry, participants) = (&store, &registry, &participants);
        async move {
            store
                .close_orphans(
                    WEEK,
                    Some((reason, &revision)),
                    registry,
                    participants,
                    &panes(),
                )
                .await
        }
    };
    assert!(close(" ", seen.revision.clone()).await.is_err());
    assert!(close("old reports", "orphans_other".into()).await.is_err());
    assert_eq!(*store.requests.read().await, before);

    let done = close("old reports", seen.revision.clone()).await.unwrap();
    assert!(done.closed);
    assert_eq!(done.requests, seen.requests);
    // The same revision closes nothing further.
    assert!(close("old reports", seen.revision).await.is_err());

    // Durable, with the reason, no reply, and nothing for a person.
    drop(store);
    let store = load(&dir).await;
    let row = store.requests.read().await[&id].clone();
    assert_eq!(row.status, RequestStatus::Cancelled);
    assert!(row.reply.is_none() && !row.reply_wake_owed());
    let retirement = row.retirement.unwrap();
    assert_eq!(retirement.reason, "old reports");
    assert!(retirement.evidence.contains("worker is gone (pane gone)"));
    assert_eq!(store.requests.read().await.len(), before.len());

    // A late reply is kept without reopening it, waking or asking anyone.
    store
        .reply(
            &agent("%9", "main"),
            &id,
            RequestStatus::Completed,
            "late".into(),
            Vec::new(),
        )
        .await
        .unwrap();
    assert_eq!(store.report_gone_sender(&id).await.unwrap(), None);
    let requests = store.requests.read().await;
    assert_eq!(requests[&id].status, RequestStatus::Cancelled);
    assert_eq!(requests[&id].late_replies.len(), 1);
    assert!(!requests[&id].reply_wake_owed());
    assert_eq!(requests.len(), before.len());
}

/// The same report answered late opens an item for a person, which is why
/// answering old ones in bulk was no way out.
#[tokio::test]
async fn answering_it_instead_would_ask_a_person() {
    let dir = tempfile::tempdir().unwrap();
    let store = load(&dir).await;
    let id = report(&store, |_| {}).await;
    store
        .reply(
            &agent("%9", "main"),
            &id,
            RequestStatus::Completed,
            "noted".into(),
            Vec::new(),
        )
        .await
        .unwrap();
    let mut row = store.requests.read().await[&id].clone();
    row.reply.as_mut().unwrap().at -= time::Duration::minutes(5);
    store.commit_request_rows(&[row]).await.unwrap();
    assert!(store.report_gone_sender(&id).await.unwrap().is_some());
}

#[tokio::test]
async fn a_decision_an_assignment_or_anything_not_quiet_is_never_closed() {
    fn interruption(request: &CollaborationRequest, active: bool) -> PeerInterruption {
        PeerInterruption {
            request_id: request.id.clone(),
            reason: "approval_required".into(),
            active,
            observed_at: request.created_at,
            reset_at: None,
            action_request_id: None,
            decision: None,
            healthy_since: None,
            reason_since: None,
        }
    }
    let kept_by_rule: [(&str, Change, Kept); 8] = [
        (
            "human action",
            |r| r.human_action = Some(HumanAction::Choice),
            Kept {
                decision: 1,
                ..Kept::default()
            },
        ),
        (
            "person's word",
            |r| r.user_authorized = true,
            Kept {
                decision: 1,
                ..Kept::default()
            },
        ),
        (
            "sent by the person",
            |r| r.from = Participant::console(r.from.room.clone()),
            Kept {
                decision: 1,
                ..Kept::default()
            },
        ),
        (
            "task",
            |r| r.kind = RequestKind::Task,
            Kept {
                assignment: 1,
                ..Kept::default()
            },
        ),
        (
            "dispatched",
            |r| r.dispatch_id = Some("d".into()),
            Kept {
                assignment: 1,
                ..Kept::default()
            },
        ),
        // Not counted: other commands end these, or they are in progress.
        (
            "execute",
            |r| r.work_mode = WorkMode::Execute,
            Kept::default(),
        ),
        (
            "interrupted",
            |r| r.interruption = Some(interruption(r, true)),
            Kept::default(),
        ),
        (
            "recent update",
            |r| {
                r.updates.push(CollaborationUpdate {
                    sequence: 1,
                    author: r.to.clone(),
                    body: "still on it".into(),
                    at: OffsetDateTime::now_utc(),
                    key: None,
                    question: false,
                    answers: None,
                });
            },
            Kept::default(),
        ),
    ];
    for (name, change, kept) in kept_by_rule {
        let dir = tempfile::tempdir().unwrap();
        let store = load(&dir).await;
        report(&store, change).await;
        let seen = preview(&store, &registry(scan()).await).await;
        assert!(seen.requests.is_empty(), "{name}");
        assert_eq!(seen.kept, kept, "{name}");
    }

    // An interruption that ended does not hold it, nor does a wake that is
    // no longer in flight.
    let dir = tempfile::tempdir().unwrap();
    let store = load(&dir).await;
    let id = report(&store, |r| r.interruption = Some(interruption(r, false))).await;
    let registry = registry(scan()).await;
    assert_eq!(preview(&store, &registry).await.requests.len(), 1);
    let mut row = store.requests.read().await[&id].clone();
    row.wake_delivery = Some(WakeDeliveryState::PromptWritten);
    store.commit_request_rows(&[row]).await.unwrap();
    assert!(preview(&store, &registry).await.requests.is_empty());
}

#[tokio::test]
async fn what_hangs_below_it_decides_too() {
    let dir = tempfile::tempdir().unwrap();
    let store = load(&dir).await;
    let registry = registry(scan()).await;
    let id = report(&store, |_| {}).await;
    let mut child = store.requests.read().await[&id].clone();
    child.id = "child".into();
    child.parent_request_id = Some(id.clone());
    child.from.agent_session_id = "tend:peer-recovery".into();
    child.to = Participant::console(child.from.room.clone());
    child.human_action = Some(HumanAction::Choice);

    // Tend's question about it, still open.
    child.status = RequestStatus::Queued;
    store.commit_request_rows(&[child.clone()]).await.unwrap();
    assert_eq!(preview(&store, &registry).await.kept.open_follow_on, 1);
    // Withdrawn unanswered: nobody decided anything.
    child.status = RequestStatus::Cancelled;
    store.commit_request_rows(&[child.clone()]).await.unwrap();
    assert_eq!(preview(&store, &registry).await.requests.len(), 1);
    // Answered by the person.
    child.status = RequestStatus::Completed;
    child.reply = serde_json::from_value(serde_json::json!({
        "status": "completed", "body": "continue", "at": "2026-01-01T00:00:00Z"
    }))
    .unwrap();
    store.commit_request_rows(&[child]).await.unwrap();
    assert_eq!(preview(&store, &registry).await.kept.decision, 1);
}

#[tokio::test]
async fn a_sender_that_is_there_or_cannot_be_judged_keeps_its_report() {
    let dir = tempfile::tempdir().unwrap();
    let store = load(&dir).await;
    let id = report(&store, |_| {}).await;
    let present = |seen: &OrphanReports| {
        (
            seen.requests.len(),
            seen.kept.sender_present,
            seen.kept.sender_unknown,
        )
    };

    // Live again, or resumed and not prompted yet.
    let live = registry(scan()).await;
    start(&live, "%8", "worker").await;
    assert_eq!(present(&preview(&store, &live).await), (0, 1, 0));
    let mut resumed = scan();
    resumed.outside_resumed.push("worker".into());
    let resumed = registry(resumed).await;
    assert_eq!(present(&preview(&store, &resumed).await), (0, 1, 0));

    // Stopped just now: it may be resumed.
    live.apply(&AgentEvent::SessionEnded {
        id: AgentId {
            kind: AgentKind::ClaudeCode,
            session_id: "worker".into(),
            surface: None,
            pane: Some("%8".into()),
            tmux_socket: Some("default".into()),
            cwd: None,
        },
        at: OffsetDateTime::now_utc(),
    })
    .await;
    assert_eq!(present(&preview(&store, &live).await), (0, 1, 0));

    // No scan, a stale, partial or unread one, or an agent no session id
    // names: it could be the sender.
    let none = crate::state::Store::default();
    assert_eq!(present(&preview(&store, &none).await), (0, 0, 1));
    let spoil: [fn(&mut PaneScan); 4] = [
        |scan| scan.at -= time::Duration::minutes(10),
        |scan| scan.hosts[0].complete = false,
        |scan| scan.processes_read = false,
        |scan| {
            scan.outside.push(UnnamedAgent::process(
                7,
                Some("s"),
                Some(AgentKind::ClaudeCode),
                scan.at - time::Duration::days(2),
            ));
        },
    ];
    for (n, spoil) in spoil.into_iter().enumerate() {
        let mut scan = scan();
        spoil(&mut scan);
        let registry = registry(scan).await;
        assert_eq!(present(&preview(&store, &registry).await), (0, 0, 1), "{n}");
    }

    // Another session holds its slot and would be given the reply; with no
    // pane list that cannot be ruled out.
    let mut row = store.requests.read().await[&id].clone();
    row.sender_follow = Some(SenderFollowState {
        slot: Some(RecipientSlot {
            room: row.from.room.clone(),
            workspace_id: None,
            work_id: None,
            role: None,
            alias: Some("builder".into()),
        }),
        ..SenderFollowState::default()
    });
    store.commit_request_rows(&[row]).await.unwrap();
    let registry = registry(scan()).await;
    assert_eq!(present(&preview(&store, &registry).await), (1, 0, 0));
    let mut successor = agent("%9", "worker-2");
    successor.alias = Some("builder".into());
    let seen = store
        .close_orphans(WEEK, None, &registry, &[successor], &panes())
        .await
        .unwrap();
    assert_eq!(present(&seen), (0, 1, 0));
    let seen = store
        .close_orphans(WEEK, None, &registry, &[], &[])
        .await
        .unwrap();
    assert_eq!(present(&seen), (0, 0, 1));
}

#[tokio::test]
async fn a_set_that_changed_since_the_preview_closes_nothing_and_a_day_is_the_least() {
    let dir = tempfile::tempdir().unwrap();
    let store = load(&dir).await;
    let registry = registry(scan()).await;
    let first = report(&store, |_| {}).await;
    let seen = preview(&store, &registry).await;
    report(&store, |_| {}).await;
    let refused = store
        .close_orphans(
            WEEK,
            Some(("old", &seen.revision)),
            &registry,
            &[agent("%9", "main")],
            &panes(),
        )
        .await
        .unwrap_err()
        .to_string();
    assert!(refused.contains("changed since the preview"), "{refused}");
    assert_eq!(
        store.requests.read().await[&first].status,
        RequestStatus::Claimed
    );
    assert!(store
        .close_orphans(86_399, None, &registry, &[], &panes())
        .await
        .is_err());
}

/// Rows that qualify on a copy of a real mailbox, judged as if every
/// sender were gone. Prints counts only. Writes only to the copy.
///
/// `TEND_ORPHAN_DB=/path/to/copy.sqlite3 cargo test -p tend --lib -- --ignored orphans_on_a_copy --nocapture`
#[tokio::test]
#[ignore = "needs a copy of a mailbox"]
async fn orphans_on_a_copy() {
    let path = std::path::PathBuf::from(std::env::var("TEND_ORPHAN_DB").unwrap());
    let expected: HashSet<String> = std::env::var("TEND_ORPHAN_IDS")
        .map(|ids| ids.split_whitespace().map(str::to_owned).collect())
        .unwrap_or_default();
    let load = || {
        CollaborationStore::load(CollaborationOptions {
            path: Some(path.clone()),
            ..CollaborationOptions::default()
        })
    };
    let store = load().await.unwrap();
    let mut scan = scan();
    scan.hosts[0].panes.clear();
    let endpoints: HashSet<String> = store
        .requests
        .read()
        .await
        .values()
        .filter_map(|r| {
            let socket = r.from.socket.as_deref()?;
            Some(crate::backend::pane_endpoint_identity(
                Some(&r.from.pane),
                socket,
            ))
        })
        .collect();
    scan.hosts[0].servers = endpoints
        .into_iter()
        .map(|endpoint| ServerAnswer {
            endpoint,
            running: true,
            incarnation: None,
        })
        .collect();
    let registry = crate::state::Store::default();
    registry.subject_observations().set_scan(scan);
    let started = std::time::Instant::now();
    let seen = store
        .close_orphans(WEEK, None, &registry, &[], &panes())
        .await
        .unwrap();
    let ids: HashSet<String> = seen.requests.iter().map(|r| r.request_id.clone()).collect();
    println!(
        "preview {:?}: close {} more {} kept {:?}; expected {} of which found {}",
        started.elapsed(),
        ids.len(),
        seen.more,
        seen.kept,
        expected.len(),
        expected.intersection(&ids).count(),
    );
    let before = store.requests.read().await.clone();
    store
        .close_orphans(
            WEEK,
            Some(("copy test", &seen.revision)),
            &registry,
            &[],
            &panes(),
        )
        .await
        .unwrap();
    drop(store);
    let store = load().await.unwrap();
    let after = store.requests.read().await;
    let changed: HashSet<String> = after
        .iter()
        .filter(|(id, row)| before.get(*id) != Some(*row))
        .map(|(id, _)| id.clone())
        .collect();
    let human = |rows: &HashMap<String, CollaborationRequest>| {
        rows.values().filter(|r| r.needs_human_response()).count()
    };
    println!(
        "closed: rows {} -> {}, changed {} (all in the preview: {}), open human items {} -> {}",
        before.len(),
        after.len(),
        changed.len(),
        changed == ids,
        human(&before),
        human(&after),
    );
    assert_eq!(changed, ids);
    assert_eq!(before.len(), after.len());
}
