//! `decision_decline` (`tend review decline`): the person declines an open
//! question from the terminal, live asker or not, as the operator console,
//! at the generation read; an agent is refused.

use super::*;
use crate::collaboration::{
    CollaborationOptions, CollaborationRequest, CollaborationStore, HumanAction, NewRequest,
    Participant, RequestKind, RequestStatus,
};
use crate::collaboration_audit::CollaborationAuditOperation;
use crate::decision_queue::DECISION_DECLINE_CAPABILITY;

/// A registry where `session` is a live agent in `pane`.
async fn live_agent(store: &SharedStore, session: &str, pane: &str) {
    store
        .apply(&AgentEvent::Started {
            id: AgentId {
                tmux_socket: None,
                kind: AgentKind::ClaudeCode,
                session_id: session.into(),
                surface: None,
                pane: Some(pane.into()),
                cwd: None,
            },
            at: OffsetDateTime::now_utc(),
        })
        .await;
}

async fn ask(mailbox: &CollaborationStore, pane: &str, body: &str) -> CollaborationRequest {
    let asker: Participant = serde_json::from_value(serde_json::json!({
        "launch_purpose": "worker", "agent_kind": "claude_code", "agent_session_id": "asker",
        "pane": pane, "socket": "default",
        "room": {"host": "tmux", "socket": "default", "window_id": "@1"}, "state": "idle"
    }))
    .unwrap();
    mailbox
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
        .unwrap()
}

#[tokio::test]
#[allow(clippy::too_many_lines)] // one daemon fixture: refusal, stale generation, note, default reply, audit
async fn a_person_declines_a_live_askers_question_at_the_generation_read() {
    use crate::adapters::proc_ancestry::{caller_in_ancestry, Caller};
    let dir = tempdir().unwrap();
    let sock = dir.path().join("tend-decline.sock");
    let store = Store::shared();
    // The asker is alive: Older keeps its questions, only a decline closes them.
    live_agent(&store, "asker", "%42").await;
    let mailbox = CollaborationStore::in_memory(CollaborationOptions::default());
    let first = ask(&mailbox, "%42", "deploy?").await;
    let second = ask(&mailbox, "%42", "merge?").await;
    let audit = CollaborationAuditLog::in_memory();
    let server = Server::new(sock.clone(), store)
        .with_collaboration(mailbox.clone())
        .with_collaboration_audit(audit.clone());
    let (tx, rx) = broadcast::channel(1);
    let handle = tokio::spawn(async move { server.run(rx).await.unwrap() });
    wait_for_socket(&sock).await;
    let client = Client::new(sock.clone());
    let hello = client
        .hello(std::time::Duration::from_secs(3))
        .await
        .unwrap();
    assert!(hello
        .capabilities
        .iter()
        .any(|c| c == DECISION_DECLINE_CAPABILITY));
    // An agent's declared origin is refused before anything is read.
    let refused = raw_call(
        &sock,
        &serde_json::json!({"protocol": crate::ipc::PROTOCOL_VERSION, "kind": "decision_decline",
            "request_id": first.id, "generation": first.generation(),
            "origin": {"pane": "%1", "socket": "default", "console": false}}),
    )
    .await;
    assert_eq!(refused["ok"], false, "{refused}");
    assert!(mailbox
        .row_for_test(&first.id)
        .await
        .unwrap()
        .needs_human_response());
    // An SSH terminal may decline too.
    if matches!(
        caller_in_ancestry(std::process::id()),
        None | Some(Caller::Agent | Caller::SshNoTerminal)
    ) {
        // tendd refuses a caller under an agent, which this run is: the
        // rest needs a person's terminal (CI is one).
        eprintln!("skipped the person's decline: this test runs under an agent");
        tx.send(()).unwrap();
        handle.await.unwrap();
        return;
    }

    // Read at one generation, the asker added to it since: nothing recorded.
    let generation = first.generation();
    let stale = client
        .decision_decline(&first.id, generation + 1, None)
        .await
        .unwrap_err();
    assert!(
        stale.to_string().contains("changed since it was read"),
        "{stale}"
    );
    assert!(mailbox
        .row_for_test(&first.id)
        .await
        .unwrap()
        .needs_human_response());

    // At the generation read: declined with the note, asker live or not.
    let receipt = client
        .decision_decline(&first.id, generation, Some("Not needed any more."))
        .await
        .unwrap();
    assert_eq!(receipt.request_id, first.id);
    assert_eq!(receipt.status, RequestStatus::Declined);
    let row = mailbox.row_for_test(&first.id).await.unwrap();
    assert_eq!(row.status, RequestStatus::Declined);
    let reply = row.reply.unwrap();
    assert_eq!(reply.status, RequestStatus::Declined);
    assert_eq!(reply.body, "Not needed any more.");
    // Once declined it stays declined.
    assert!(client
        .decision_decline(&first.id, generation, None)
        .await
        .is_err());

    // Without a note, the dashboard's standard words.
    client
        .decision_decline(&second.id, second.generation(), None)
        .await
        .unwrap();
    let reply = mailbox
        .row_for_test(&second.id)
        .await
        .unwrap()
        .reply
        .unwrap();
    assert_eq!(reply.body, crate::collaboration::DECLINED_WITHOUT_REASON);

    // Each attempt is in the ledger under its own operation, with its id.
    audit.flush().await;
    let entries = audit.entries().await;
    let declines: Vec<_> = entries
        .iter()
        .filter(|entry| entry.operation == CollaborationAuditOperation::DecisionDecline)
        .collect();
    assert_eq!(declines.len(), 4, "{entries:?}");
    assert!(declines
        .iter()
        .all(|entry| entry.represented_origin.console));
    let outcomes: Vec<_> = declines
        .iter()
        .map(|entry| (entry.request_id.as_deref().unwrap(), entry.ok))
        .collect();
    assert_eq!(
        outcomes,
        [
            (first.id.as_str(), false),
            (first.id.as_str(), true),
            (first.id.as_str(), false),
            (second.id.as_str(), true),
        ]
    );
    tx.send(()).unwrap();
    handle.await.unwrap();
}

/// The person declines; an agent does not, even with the console origin.
#[cfg(unix)]
#[tokio::test]
async fn an_agent_cannot_decline_a_question() {
    let dir = tempdir().unwrap();
    let sock = dir.path().join("tend-decline-agent.sock");
    let store = Store::shared();
    live_agent(&store, "asker", "%42").await;
    // This test process runs in %77, an agent's pane.
    live_agent(&store, "decliner", "%77").await;
    let backend =
        CountingPaneBackend::new(HostKind::Tmux, vec![pid_pane("%77", std::process::id())]);
    let mailbox = CollaborationStore::in_memory(CollaborationOptions::default());
    let question = ask(&mailbox, "%42", "deploy?").await;
    let server = Server::new(sock.clone(), store)
        .with_backends(vec![backend])
        .with_collaboration(mailbox.clone());
    let (tx, rx) = broadcast::channel(1);
    let handle = tokio::spawn(async move { server.run(rx).await.unwrap() });
    wait_for_socket(&sock).await;
    let client = Client::new(sock);
    let error = client
        .decision_decline(&question.id, question.generation(), None)
        .await
        .unwrap_err();
    assert!(
        error.to_string().contains("only the person declines"),
        "{error}"
    );
    let row = mailbox.row_for_test(&question.id).await.unwrap();
    assert!(row.needs_human_response() && row.reply.is_none());
    tx.send(()).unwrap();
    handle.await.unwrap();
}
