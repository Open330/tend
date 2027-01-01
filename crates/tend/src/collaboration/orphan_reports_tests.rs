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

pub(crate) fn agent(pane: &str, session: &str) -> Participant {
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

pub(crate) fn scan() -> PaneScan {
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
                dead: None,
                exit: crate::subject_evidence::PaneExit::Unknown,
                window_id: None,
                work_id: None,
                agent_alias: None,
                agent_process: Some(true),
                resumed: vec!["main".into()],
                unnamed: Vec::new(),
            }],
        }],
    }
}

/// A record that reaches back a year, in which nothing but `seen` acted.
fn history(seen: &[(&str, time::Duration)]) -> SessionHistory {
    let now = OffsetDateTime::now_utc();
    let entry = |session: &str, ago: time::Duration| {
        crate::activity::ActivityEntry::StateTransition(crate::activity::StateTransitionEntry::new(
            crate::activity::StateTransitionInput {
                at: now - ago,
                kind: AgentKind::ClaudeCode,
                session_id: session.into(),
                pane: None,
                session_name: None,
                cwd: None,
                from: crate::AgentState::Working,
                to: crate::AgentState::Idle,
                state_entered_at: None,
            },
        ))
    };
    let mut entries: Vec<_> = (0..=365)
        .map(|day| entry("someone", time::Duration::days(day)))
        .collect();
    entries.extend(seen.iter().map(|(session, ago)| entry(session, *ago)));
    SessionHistory::from_entries(entries, now)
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
        .close_orphans(
            WEEK,
            None,
            registry,
            HostView {
                participants: &[agent("%9", "main")],
                panes: &panes(),
                history: Some(&history(&[])),
            },
        )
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
                    HostView {
                        participants,
                        panes: &panes(),
                        history: Some(&history(&[])),
                    },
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

    // An interruption that ended does not hold it; a wake in flight does.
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
    // The person's own follow-up below it, and one to them above it.
    let mut followed = child.clone();
    followed.id = "followed".into();
    followed.human_action = None;
    followed.from = agent("%8", "worker");
    followed.to = agent("%9", "main");
    followed.user_authorized = true;
    store
        .commit_request_rows(&[followed.clone()])
        .await
        .unwrap();
    assert_eq!(preview(&store, &registry).await.kept.decision, 1);
    followed.user_authorized = false;
    store
        .commit_request_rows(&[followed.clone()])
        .await
        .unwrap();
    assert_eq!(preview(&store, &registry).await.requests.len(), 1);
    let mut top = followed.clone();
    top.id = "top".into();
    top.parent_request_id = None;
    top.user_authorized = true;
    let mut middle = followed.clone();
    middle.id = "middle".into();
    middle.parent_request_id = Some("top".into());
    let mut row = store.requests.read().await[&id].clone();
    row.parent_request_id = Some("middle".into());
    store
        .commit_request_rows(&[top, middle, row.clone()])
        .await
        .unwrap();
    assert_eq!(preview(&store, &registry).await.kept.decision, 1);
    row.parent_request_id = None;
    store.commit_request_rows(&[row]).await.unwrap();
    assert_eq!(preview(&store, &registry).await.requests.len(), 1);

    // Answered by the person, on an item about another request too.
    let mut shared = child.clone();
    shared.id = "shared".into();
    shared.parent_request_id = Some("elsewhere".into());
    shared.system_ask = Some(crate::collaboration::system_asks::SystemAskState {
        covers: vec![id.clone()],
        ..Default::default()
    });
    shared.reply = serde_json::from_value(serde_json::json!({
        "status": "completed", "body": "wait", "at": "2026-01-01T00:00:00Z"
    }))
    .unwrap();
    store.commit_request_rows(&[shared.clone()]).await.unwrap();
    assert_eq!(preview(&store, &registry).await.kept.decision, 1);
    shared.reply = None;
    store.commit_request_rows(&[shared]).await.unwrap();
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

/// How many reports would close, and are kept for a sender that is there or
/// cannot be judged.
fn present(seen: &OrphanReports) -> (usize, usize, usize) {
    (
        seen.requests.len(),
        seen.kept.sender_present,
        seen.kept.sender_unknown,
    )
}

#[tokio::test]
async fn a_sender_that_is_there_or_cannot_be_judged_keeps_its_report() {
    let dir = tempfile::tempdir().unwrap();
    let store = load(&dir).await;
    report(&store, |_| {}).await;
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
}

/// Another session holds its slot and would be given the reply; with no pane
/// list that cannot be ruled out.
#[tokio::test]
async fn a_report_whose_slot_is_held_is_kept() {
    let dir = tempfile::tempdir().unwrap();
    let store = load(&dir).await;
    let id = report(&store, |_| {}).await;
    let mut row = store.requests.read().await[&id].clone();
    row.sender_follow = Some(SenderFollowState {
        slot: Some(RecipientSlot {
            server_started_at: None,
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
    // One holder is its successor; with several nobody can say which.
    let holder = |session: &str| {
        let mut holder = agent("%9", session);
        holder.alias = Some("builder".into());
        holder
    };
    // Its window counts as the same one only while the tmux server that holds
    // it is known to be older than the request.
    let started = |at: Option<i64>| {
        let mut panes = panes();
        for pane in &mut panes {
            pane.server_started_at = at;
        }
        panes
    };
    let restarted = OffsetDateTime::now_utc().unix_timestamp();
    for (participants, panes, expected) in [
        (vec![holder("worker-2")], started(Some(1)), (0, 1, 0)),
        (
            vec![holder("worker-2")],
            started(Some(restarted)),
            (0, 0, 1),
        ),
        (vec![holder("worker-2")], started(None), (0, 0, 1)),
        (
            vec![holder("worker-2"), holder("worker-3")],
            started(Some(1)),
            (0, 0, 1),
        ),
        (Vec::new(), Vec::new(), (0, 0, 1)),
    ] {
        let seen = store
            .close_orphans(
                WEEK,
                None,
                &registry,
                HostView {
                    participants: &participants,
                    panes: &panes,
                    history: Some(&history(&[])),
                },
            )
            .await
            .unwrap();
        assert_eq!(present(&seen), expected);
    }
}

/// Time in which nothing was recorded is not time in which nothing happened.
#[test]
fn a_record_reaches_back_only_to_its_last_long_gap() {
    let now = OffsetDateTime::now_utc();
    let since = |days: &[i64]| {
        let entries = days
            .iter()
            .map(|day| {
                crate::activity::ActivityEntry::StateTransition(
                    crate::activity::StateTransitionEntry::new(
                        crate::activity::StateTransitionInput {
                            at: now - time::Duration::days(*day),
                            kind: AgentKind::ClaudeCode,
                            session_id: "someone".into(),
                            pane: None,
                            session_name: None,
                            cwd: None,
                            from: crate::AgentState::Working,
                            to: crate::AgentState::Idle,
                            state_entered_at: None,
                        },
                    ),
                )
            })
            .collect();
        let history = SessionHistory::from_entries(entries, now);
        (now - history.since).whole_days()
    };
    // Written out of order, with rests of up to three days.
    assert_eq!(since(&[12, 0, 9, 3, 6]), 12);
    // Off from the tenth day back to the second.
    assert_eq!(since(&[30, 12, 10, 2, 1]), 2);
    // Off since the fifth day, or never on.
    assert_eq!(since(&[9, 7, 5]), 0);
    assert_eq!(since(&[]), 0);
}

/// The registry forgets a session once its pane is gone, so what it did
/// lately is read from the activity record.
#[tokio::test]
async fn a_sender_that_acted_lately_or_whose_past_is_not_recorded_keeps_its_report() {
    let dir = tempfile::tempdir().unwrap();
    let store = load(&dir).await;
    let registry = registry(scan()).await;
    report(&store, |_| {}).await;
    let days = time::Duration::days;
    let short = SessionHistory {
        since: OffsetDateTime::now_utc() - days(2),
        last: HashMap::new(),
    };
    for (history, expected) in [
        (
            Some(history(&[("worker", days(30)), ("worker", days(8))])),
            (1, 0, 0),
        ),
        (
            Some(history(&[("worker", days(30)), ("worker", days(6))])),
            (0, 1, 0),
        ),
        (Some(short), (0, 0, 1)),
        (None, (0, 0, 1)),
    ] {
        let seen = store
            .close_orphans(
                WEEK,
                None,
                &registry,
                HostView {
                    participants: &[],
                    panes: &panes(),
                    history: history.as_ref(),
                },
            )
            .await
            .unwrap();
        assert_eq!(
            (
                seen.requests.len(),
                seen.kept.sender_present,
                seen.kept.sender_unknown
            ),
            expected
        );
    }
}

/// An end recorded weeks ago does not say the session was not picked up
/// again without its id.
#[tokio::test]
async fn a_recorded_end_closes_nothing_while_an_unnamed_agent_could_be_the_sender() {
    let dir = tempfile::tempdir().unwrap();
    let store = load(&dir).await;
    report(&store, |_| {}).await;
    let ended = crate::subject_evidence::SubjectFact::new(
        crate::subject_evidence::FactKind::Ended,
        "worker",
        Some("%8"),
        Some("default"),
        None,
        OffsetDateTime::now_utc() - time::Duration::days(14),
    );
    let mut picked_up = scan();
    picked_up.outside.push(UnnamedAgent::process(
        7,
        Some("s"),
        Some(AgentKind::ClaudeCode),
        picked_up.at,
    ));
    for (scan, closable) in [(scan(), 1), (picked_up, 0)] {
        let registry = registry(scan).await;
        registry.subject_observations().record(ended.clone());
        let seen = preview(&store, &registry).await;
        assert_eq!(seen.requests.len(), closable);
        assert_eq!(seen.kept.sender_unknown, 1 - closable);
    }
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
            HostView {
                participants: &[agent("%9", "main")],
                panes: &panes(),
                history: Some(&history(&[])),
            },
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
        .close_orphans(
            86_399,
            None,
            &registry,
            HostView {
                participants: &[],
                panes: &panes(),
                history: None,
            },
        )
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
    let (panes, history) = (panes(), history(&[]));
    let view = HostView {
        participants: &[],
        panes: &panes,
        history: Some(&history),
    };
    let started = std::time::Instant::now();
    let seen = store
        .close_orphans(WEEK, None, &registry, view)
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
        .close_orphans(WEEK, Some(("copy test", &seen.revision)), &registry, view)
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
