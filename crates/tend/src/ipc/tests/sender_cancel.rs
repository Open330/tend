//! A duplicate's cancellation through the daemon, with the recipient's pane
//! really read.
use super::*;
use crate::collaboration::sender_cancel::SenderCancel;
use crate::collaboration::{
    CollaborationOptions, NewRequest, RequestKind, RequestStatus, WorkMode,
};

/// The recipient's pane, showing `screen`.
struct Screen {
    pane: Option<PaneInfo>,
    screen: &'static str,
}

impl PaneBackend for Screen {
    fn kind(&self) -> HostKind {
        HostKind::Tmux
    }
    fn list_panes(&self) -> Vec<PaneInfo> {
        std::iter::once(collaboration_test_pane("%1", "0"))
            .chain(self.pane.clone())
            .collect()
    }
    fn resolve_pane(&self, pane_id: &str) -> Option<PaneInfo> {
        self.list_panes().into_iter().find(|p| p.pane_id == pane_id)
    }
    fn capture_pane(&self, pane_id: &str) -> Option<String> {
        (pane_id == "%2").then(|| self.screen.to_owned())
    }
    fn pane_pid_map(&self) -> HashMap<u32, String> {
        HashMap::new()
    }
    fn current_pane(&self) -> Option<String> {
        None
    }
    fn focus_pane(&self, _pane_id: &str) -> bool {
        true
    }
    fn caps(&self) -> BackendCaps {
        BackendCaps::default()
    }
}

const EMPTY: &str = "\u{1b}[39m\u{2022} Done.\n\n\u{203a} \u{1b}[2mAsk Codex to do anything\u{1b}[0m\n\n  ? for shortcuts\n";
const DRAFT: &str = "\u{1b}[39m\u{2022} Done.\n\n\u{203a} half typed\n\n  ? for shortcuts\n";

async fn idle_agent(store: &SharedStore, pane: &str, session: &str) {
    let id = AgentId {
        kind: AgentKind::Codex,
        session_id: session.into(),
        surface: None,
        pane: Some(pane.into()),
        tmux_socket: Some("default".into()),
        cwd: Some(crate::test_paths::abs("/repo")),
    };
    let at = OffsetDateTime::now_utc() - time::Duration::hours(1);
    store
        .apply(&AgentEvent::PromptSubmitted {
            id: id.clone(),
            prompt: "go".into(),
            at,
        })
        .await;
    store
        .apply(&AgentEvent::TurnStopped {
            id,
            response: Some("done".into()),
            recap: None,
            ai_title: None,
            last_input: None,
            background: None,
            idle_confirmed: true,
            at,
        })
        .await;
}

/// Type one of two requests, then cancel it as the other's duplicate over
/// the socket; whether it was cancelled.
async fn cancel_with(backend: Screen, daemon_up_before_the_claim: bool) -> bool {
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("cancel.sock");
    let store = Store::shared();
    idle_agent(&store, "%1", "sender").await;
    idle_agent(&store, "%2", "peer").await;
    let mailbox = CollaborationStore::in_memory(CollaborationOptions::default());
    let mut server = Server::new(socket.clone(), store)
        .with_backends(vec![Arc::new(backend)])
        .with_collaboration(mailbox.clone());
    server.hook_spool = None;
    if daemon_up_before_the_claim {
        server.started_at -= time::Duration::hours(2);
    }
    let (stop, rx) = broadcast::channel(1);
    let serving = tokio::spawn(async move { server.run(rx).await.unwrap() });
    wait_for_socket(&socket).await;

    let participant = |pane: &str, session: &str| -> crate::collaboration::Participant {
        serde_json::from_value(serde_json::json!({
            "agent_kind": "codex", "agent_session_id": session, "pane": pane,
            "socket": "default", "launch_purpose": "worker", "state": "idle",
            "room": {"host": "tmux", "socket": "default", "window_id": "@1"},
            "cwd": crate::test_paths::abs("/repo")
        }))
        .unwrap()
    };
    let recipient = participant("%2", "peer");
    let mut ids = Vec::new();
    for path in ["/repo/a", "/repo/b"] {
        let request = NewRequest {
            kind: RequestKind::Task,
            body: "build".into(),
            expects_reply: true,
            work_mode: WorkMode::Execute,
            paths: vec![crate::test_paths::abs(path)],
            ..NewRequest::default()
        };
        let sent = mailbox
            .create(participant("%1", "sender"), recipient.clone(), request)
            .await
            .unwrap();
        ids.push(sent.id);
    }
    mailbox
        .prepare_direct_wake(&recipient, &ids[0])
        .await
        .unwrap()
        .expect("prepared");
    mailbox
        .mark_wake_notified(&ids[0], OffsetDateTime::now_utc())
        .await
        .unwrap();
    let mut row = mailbox.row_for_test(&ids[0]).await.unwrap();
    row.claimed_at = row.claimed_at.map(|at| at - time::Duration::minutes(5));
    row.notified_at = row.notified_at.map(|at| at - time::Duration::minutes(5));
    mailbox.put_rows_for_test(&[row]).await;

    let result = Client::new(socket)
        .collaboration_cancel_by_sender(
            &pane_origin("%1"),
            &ids[0],
            &SenderCancel {
                duplicate_of: Some(ids[1].clone()),
                ..SenderCancel::default()
            },
        )
        .await;
    let status = mailbox.row_for_test(&ids[0]).await.unwrap().status;
    assert_eq!(result.is_ok(), status == RequestStatus::Cancelled);
    if let Err(error) = &result {
        assert!(error.to_string().contains("cannot be cancelled"), "{error}");
    }
    let _ = stop.send(());
    serving.await.unwrap();
    result.is_ok()
}

fn codex_pane() -> PaneInfo {
    PaneInfo {
        current_command: "codex".into(),
        ..collaboration_test_pane("%2", "1")
    }
}

#[tokio::test]
async fn a_duplicate_is_cancelled_only_with_the_recipients_prompt_seen_empty() {
    let showing = |screen| Screen {
        pane: Some(codex_pane()),
        screen,
    };
    assert!(cancel_with(showing(EMPTY), true).await);
    assert!(!cancel_with(showing(DRAFT), true).await);
    // Another program in the foreground, or no such pane.
    let shell = PaneInfo {
        current_command: "zsh".into(),
        ..codex_pane()
    };
    for pane in [Some(shell), None] {
        let backend = Screen {
            pane,
            screen: EMPTY,
        };
        assert!(!cancel_with(backend, true).await);
    }
    // The daemon came up after the claim: it may have missed the turn.
    assert!(!cancel_with(showing(EMPTY), false).await);
}
