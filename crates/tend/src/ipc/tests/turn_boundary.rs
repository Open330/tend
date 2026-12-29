use super::*;

/// The hook path end to end over real IPC: an agent sends user-authorized
/// work to a human primary, a paneless exact-session hook (a Codex shared
/// app-server) is offered it without consuming it, and the model's own claim
/// is what takes it.
#[tokio::test]
async fn a_paneless_hook_is_offered_user_authorized_work_and_the_model_claims_it() {
    use collaboration::turn_offer::TurnBoundaryEvent;
    let dir = tempdir().unwrap();
    let socket = dir.path().join("turn-boundary.sock");
    let store = Store::shared();
    add_collaboration_agent(&store, "%1", "sender", AgentKind::Codex).await;
    add_collaboration_agent(&store, "%2", "human", AgentKind::ClaudeCode).await;
    let backend: SharedBackend = Arc::new(CollaborationTestBackend {
        panes: vec![
            collaboration_test_pane("%1", "0"),
            collaboration_test_pane("%2", "1"),
        ],
    });
    let mailbox = CollaborationStore::in_memory(CollaborationOptions::default());
    let server = Server::new(socket.clone(), store)
        .with_backends(vec![backend])
        .with_collaboration(mailbox.clone());
    let (shutdown, rx) = broadcast::channel(1);
    let serving = tokio::spawn(async move { server.run(rx).await.unwrap() });
    wait_for_socket(&socket).await;
    let client = Client::new(socket);
    let sender = CollaborationOrigin {
        exact_session: false,
        pane: "%1".into(),
        socket: Some("default".into()),
        console: false,
        agent_session_id: None,
    };
    let sent = client
        .collaboration_send(
            &sender,
            "%2",
            &collaboration::NewRequest {
                body: "plan the playbook import".into(),
                user_authorized: true,
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert!(sent.user_authorized);
    assert_eq!(sent.status, collaboration::RequestStatus::Queued);

    let hook = CollaborationOrigin {
        exact_session: true,
        pane: String::new(),
        socket: None,
        console: false,
        agent_session_id: Some("human".into()),
    };
    let offers = client
        .collaboration_turn_boundary_offer(&hook, TurnBoundaryEvent::Stop)
        .await
        .unwrap();
    assert_eq!(offers.len(), 1);
    assert_eq!(offers[0]["request_id"], sent.id.as_str());
    assert_eq!(offers[0]["body"], "plan the playbook import");
    assert_eq!(
        client
            .collaboration_peek(&sender, &sent.id)
            .await
            .unwrap()
            .status,
        collaboration::RequestStatus::Queued,
        "an offer must not consume the request"
    );

    let claimed = client.collaboration_claim(&hook, &sent.id).await.unwrap();
    assert_eq!(claimed[0].status, collaboration::RequestStatus::Claimed);
    assert_eq!(claimed[0].body, "plan the playbook import");

    // A protected request goes through the same socket, but only its ID
    // reaches a capable prompt hook. A different live session gets nothing.
    mailbox.set_hook_transport(true);
    check_protected_notice(&client, &sender, &hook).await;

    let unbound = CollaborationOrigin {
        agent_session_id: Some("no-such-session".into()),
        ..hook
    };
    assert!(client
        .collaboration_turn_boundary_offer(&unbound, TurnBoundaryEvent::Stop)
        .await
        .is_err());

    let _ = shutdown.send(());
    serving.await.unwrap();
}

async fn check_protected_notice(
    client: &Client,
    sender: &CollaborationOrigin,
    hook: &CollaborationOrigin,
) {
    use collaboration::turn_offer::TurnBoundaryEvent;
    let held = client
        .collaboration_send(
            sender,
            "%2",
            &collaboration::NewRequest {
                body: "private task".into(),
                notify: Some(true),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let other = CollaborationOrigin {
        agent_session_id: Some("sender".into()),
        ..hook.clone()
    };
    assert!(client
        .collaboration_turn_boundary_offer(&other, TurnBoundaryEvent::PromptSubmit)
        .await
        .unwrap()
        .is_empty());
    let notices = client
        .collaboration_turn_boundary_offer(hook, TurnBoundaryEvent::PromptSubmit)
        .await
        .unwrap();
    assert_eq!(
        notices,
        vec![serde_json::json!({"offer":"protected_pending", "request_id":held.id})]
    );
    assert_eq!(
        client
            .collaboration_peek(sender, &held.id)
            .await
            .unwrap()
            .status,
        collaboration::RequestStatus::Queued
    );
}

#[tokio::test]
async fn parallel_prompt_over_ipc_is_an_anonymous_hint_for_only_the_later_turn() {
    use collaboration::turn_offer::TurnBoundaryEvent;
    let dir = tempdir().unwrap();
    let socket = dir.path().join("prompt.sock");
    let store = Store::shared();
    let mailbox = CollaborationStore::in_memory(CollaborationOptions::default());
    for (pane, session, prompt) in [
        ("%1", "earlier", "ABC-123 investigate private data"),
        ("%2", "later", "ABC-123 fix it"),
    ] {
        add_collaboration_agent(&store, pane, session, AgentKind::Codex).await;
        store
            .apply(&AgentEvent::PromptSubmitted {
                id: AgentId {
                    kind: AgentKind::Codex,
                    session_id: session.into(),
                    surface: None,
                    pane: Some(pane.into()),
                    tmux_socket: Some("default".into()),
                    cwd: Some(crate::test_paths::abs("/repo")),
                },
                prompt: prompt.into(),
                at: OffsetDateTime::now_utc(),
            })
            .await;
    }
    let (shutdown, serving) = wait_test_server(&socket, &store, &mailbox).await;
    let client = Client::new(socket);
    for session in ["earlier", "later"] {
        let hook = CollaborationOrigin {
            exact_session: true,
            pane: String::new(),
            socket: None,
            console: false,
            agent_session_id: Some(session.into()),
        };
        let offers = client
            .collaboration_turn_boundary_offer(&hook, TurnBoundaryEvent::PromptSubmit)
            .await
            .unwrap();
        if session == "later" {
            assert_eq!(offers, vec![serde_json::json!({"offer":"parallel_prompt"})]);
        } else {
            assert!(offers.is_empty());
        }
        assert!(client
            .collaboration_turn_boundary_offer(&hook, TurnBoundaryEvent::Stop)
            .await
            .unwrap()
            .is_empty());
    }
    let _ = shutdown.send(());
    serving.await.unwrap();
}
