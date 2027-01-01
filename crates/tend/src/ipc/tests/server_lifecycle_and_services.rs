use super::*;

#[tokio::test]
async fn subscribe_streams_transitions_to_client() {
    let dir = tempdir().unwrap();
    let sock = dir.path().join("tend-sub.sock");
    let store = Store::shared();
    let server = Server::new(sock.clone(), store.clone());
    let (tx, rx) = broadcast::channel(1);
    let handle = tokio::spawn(async move { server.run(rx).await.unwrap() });
    for _ in 0..50 {
        if sock.exists() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }

    // Open subscription before any events fire.
    let client = Client::new(sock.clone());
    let mut stream = client.subscribe().await.expect("subscribe");

    // Drive a state transition: Started → Idle (initial).
    let id = AgentId {
        tmux_socket: None,
        kind: AgentKind::ClaudeCode,
        session_id: "sub-test".into(),
        surface: None,
        pane: Some("%9".into()),
        cwd: None,
    };
    store
        .apply(&AgentEvent::Started {
            id: id.clone(),
            at: OffsetDateTime::now_utc(),
        })
        .await;

    // Then Idle → Working via PromptSubmitted.
    store
        .apply(&AgentEvent::PromptSubmitted {
            id: id.clone(),
            prompt: "hi".into(),
            at: OffsetDateTime::now_utc(),
        })
        .await;

    // Stream should deliver both transitions in order.
    let t1 = tokio::time::timeout(std::time::Duration::from_secs(2), stream.recv())
        .await
        .expect("first transition arrives within timeout")
        .expect("recv ok")
        .expect("transition present");
    assert_eq!(t1.from, AgentState::Starting);
    assert_eq!(t1.to, AgentState::Idle);

    let t2 = tokio::time::timeout(std::time::Duration::from_secs(2), stream.recv())
        .await
        .expect("second transition arrives within timeout")
        .expect("recv ok")
        .expect("transition present");
    assert_eq!(t2.from, AgentState::Idle);
    assert_eq!(t2.to, AgentState::Working);

    // Drop the stream to close the connection, then shut down.
    drop(stream);
    tx.send(()).unwrap();
    let _ = handle.await;
}

#[tokio::test]
async fn pipeline_done_is_atomic_and_opens_downstream_over_ipc() {
    let dir = tempdir().unwrap();
    let sock = dir.path().join("tend-pipeline.sock");
    let pipeline_runs = PipelineRunStore::in_memory();
    let server =
        Server::new(sock.clone(), Store::shared()).with_pipeline_runs(pipeline_runs.clone());
    let (tx, rx) = broadcast::channel(1);
    let handle = tokio::spawn(async move { server.run(rx).await.unwrap() });
    for _ in 0..50 {
        if sock.exists() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }

    let desired = |alias: &str, after: Vec<String>| crate::pipeline::DesiredAgent {
        alias: alias.to_string(),
        program: "codex".to_string(),
        role: None,
        task: None,
        prompt: None,
        options: Vec::new(),
        direction: None,
        after,
        purpose: crate::collaboration::LaunchPurpose::Primary,
    };
    let identity = WorkIdentity::new("ws", "WORK-1");
    let client = Client::new(sock.clone());
    let run = client
        .pipeline_register(&PipelineRunRegistration {
            identity: identity.clone(),
            pipeline: "chain".to_string(),
            desired: vec![
                desired("plan", Vec::new()),
                desired("impl", vec!["plan".to_string()]),
            ],
            cwd: PathBuf::from("/tmp"),
            window_id: Some("@1".to_string()),
            observed: Vec::new(),
            invalidate: Vec::new(),
        })
        .await
        .unwrap();
    let root = client
        .pipeline_claim(&identity, run.generation)
        .await
        .unwrap();
    assert_eq!(root.len(), 1);
    assert_eq!(root[0].agent.alias, "plan");

    client
        .pipeline_done(&identity, "plan", run.generation)
        .await
        .unwrap();
    let downstream = client
        .pipeline_claim(&identity, run.generation)
        .await
        .unwrap();
    assert_eq!(downstream.len(), 1);
    assert_eq!(downstream[0].agent.alias, "impl");

    let invalidated = client
        .pipeline_invalidate(&identity, "plan", run.generation)
        .await
        .unwrap();
    assert!(client
        .pipeline_done(&identity, "plan", run.generation)
        .await
        .is_err());
    assert_eq!(
        invalidated.aliases["impl"].status,
        PipelineAliasStatus::Pending
    );

    tx.send(()).unwrap();
    handle.await.unwrap();
}

#[tokio::test]
async fn not_connected_when_socket_missing() {
    // ENOENT path: tempdir exists but the socket file doesn't.
    let dir = tempdir().unwrap();
    let sock = dir.path().join("does-not-exist.sock");
    let client = Client::new(sock.clone());
    let err = client
        .call(&serde_json::json!({ "protocol": PROTOCOL_VERSION, "kind": "snapshot" }))
        .await
        .expect_err("expected NotConnected when socket does not exist");
    match err {
        RuntimeError::NotConnected(p) => assert_eq!(p, sock),
        other => panic!("expected NotConnected, got {other:?}"),
    }
}

#[tokio::test]
async fn not_connected_when_socket_is_stale_file() {
    // Stale-file path: a regular file exists at the socket path but
    // nothing is listening. On Linux, connect(2) returns ECONNREFUSED for
    // a non-socket path; `tokio` may also surface ENOTSOCK. We accept any
    // mapping into NotConnected — the user-visible behaviour is the same.
    let dir = tempdir().unwrap();
    let sock = dir.path().join("stale.sock");
    std::fs::write(&sock, b"").unwrap();
    let client = Client::new(sock.clone());
    let res = client
        .call(&serde_json::json!({ "protocol": PROTOCOL_VERSION, "kind": "snapshot" }))
        .await;
    // If the platform returns a kind we don't remap (e.g. ENOTSOCK on
    // some libc), the call still errors — just not necessarily with
    // NotConnected. Only assert the friendly mapping when we got it.
    if let Err(RuntimeError::NotConnected(p)) = &res {
        assert_eq!(p, &sock);
    }
    // Either way, the call must not succeed.
    assert!(res.is_err());
}

#[tokio::test]
async fn shutdown_cancels_all_subscription_kinds_without_drain_timeout() {
    let dir = tempdir().unwrap();
    let sock = dir.path().join("subscriptions.sock");
    let (fleet, _commands) = FleetRuntime::new(Arc::new(crate::fleet::FleetStore::new()));
    let server = Server::new(sock.clone(), Store::shared()).with_fleet(fleet);
    let (shutdown, receiver) = broadcast::channel(1);
    let task = tokio::spawn(server.run(receiver));
    wait_for_socket(&sock).await;

    // Keep each client alive through shutdown. No state changes or
    // keepalive writes should be necessary to release these handlers.
    let mut clients = Vec::new();
    for kind in [
        "subscribe",
        "subscribe_agent_changes",
        "fleet_subscribe",
        "collaboration_subscribe",
        "decision_subscribe",
        "ask_subscribe",
        "pipeline_subscribe",
    ] {
        let mut stream = Stream::connect(&sock).await.unwrap();
        let request = serde_json::json!({"protocol": PROTOCOL_VERSION, "kind": kind});
        stream
            .write_all(&encode_line(&request, PROTOCOL_VERSION).unwrap())
            .await
            .unwrap();
        let mut reader = BufReader::new(stream);
        let mut ack = String::new();
        tokio::time::timeout(Duration::from_secs(1), reader.read_line(&mut ack))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&ack).unwrap()["ok"],
            true,
            "{kind}: {ack}"
        );
        clients.push(reader);
    }
    shutdown.send(()).unwrap();
    tokio::time::timeout(Duration::from_secs(1), task)
        .await
        .expect("subscriptions must not consume the five-second drain deadline")
        .unwrap()
        .unwrap();
    for mut client in clients {
        let mut line = String::new();
        assert_eq!(client.read_line(&mut line).await.unwrap(), 0);
    }
}

#[tokio::test]
async fn stream_takeover_after_shutdown_does_not_poll_the_pump() {
    let (shutdown, mut receiver) = watch::channel(false);
    shutdown.send_replace(true);
    let result = until_server_shutdown(&mut receiver, async {
        panic!("a stream admitted after shutdown must not start");
    })
    .await;
    assert!(result.is_none());
}

// Fills a socket send buffer through `OwnedWriteHalf::try_write`; a named
// pipe has no non-blocking write to fill it with.
#[cfg(unix)]
#[tokio::test]
async fn shutdown_cancels_a_backpressured_subscription_ack() {
    let (server, _client) = Stream::pair().await.unwrap();
    let (_reader, mut writer) = server.into_split();
    writer.writable().await.unwrap();
    let bytes = vec![0_u8; 65536];
    let mut written = 0;
    loop {
        match writer.try_write(&bytes) {
            Ok(n) => written += n,
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => break,
            Err(error) => panic!("fill socket: {error}"),
        }
    }
    assert!(written > 0);
    let (stop, mut stopping) = watch::channel(false);
    let mut ack = Box::pin(write_subscription_ack(&mut writer, b"{}\n", &mut stopping));
    assert!(tokio::time::timeout(Duration::from_millis(30), &mut ack)
        .await
        .is_err());
    stop.send_replace(true);
    assert!(!tokio::time::timeout(Duration::from_secs(1), ack)
        .await
        .unwrap()
        .unwrap());
}

// Fills a socket send buffer through `OwnedWriteHalf::try_write`; a named
// pipe has no non-blocking write to fill it with.
#[cfg(unix)]
#[tokio::test]
async fn shutdown_cancels_a_backpressured_subscription_write() {
    let (server, _client) = Stream::pair().await.unwrap();
    let (_reader, writer) = server.into_split();
    // Fill the send buffer while the peer deliberately reads nothing.
    let bytes = vec![0_u8; 65536];
    writer.writable().await.unwrap();
    let mut written = 0;
    loop {
        match writer.try_write(&bytes) {
            Ok(n) => written += n,
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => break,
            Err(error) => panic!("fill socket: {error}"),
        }
    }
    assert!(written > 0, "the test must fill the actual socket buffer");
    let (changes, receiver) = watch::channel(0_u64);
    let (shutdown, mut shutdown_rx) = watch::channel(false);
    changes.send_replace(1);
    let mut pump = Box::pin(until_server_shutdown(
        &mut shutdown_rx,
        stream_revision_updates(writer, receiver, PROTOCOL_VERSION),
    ));
    assert!(tokio::time::timeout(Duration::from_millis(30), &mut pump)
        .await
        .is_err());
    shutdown.send_replace(true);
    assert!(tokio::time::timeout(Duration::from_secs(1), pump)
        .await
        .expect("blocked stream write must be cancellable")
        .is_none());
}

/// `Server::run` must wait for in-flight handlers to finish before
/// returning. Otherwise, an ingest landing during shutdown could
/// call `Store::apply` *after* the snapshotter's final flush, losing
/// the event on next restart.
///
/// We exercise this by piping a slow request through a handler:
/// fire shutdown while the handler is mid-read, then verify
/// `server.run` returns only after the handler has finished applying
/// its event (visible in the store snapshot).
#[tokio::test]
async fn shutdown_drains_in_flight_handlers_before_returning() {
    let dir = tempdir().unwrap();
    let sock = dir.path().join("tend-drain.sock");
    let store = Store::shared();
    let server = Server::new(sock.clone(), store.clone());
    let (tx, rx) = broadcast::channel(1);

    let server_handle = tokio::spawn(server.run(rx));

    for _ in 0..50 {
        if sock.exists() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }

    // Open a raw stream and write the request *header* but withhold
    // the trailing newline so the handler is stuck inside
    // `read_line`. This simulates an in-flight handler at the moment
    // shutdown lands.
    let mut stream = Stream::connect(&sock).await.unwrap();
    let req = serde_json::json!({
        "protocol": PROTOCOL_VERSION,
        "kind": "ingest",
        "event": {
            "type": "started",
            "id": {
                "kind": "claude_code",
                "session_id": "drain-test",
                "pane": "%9",
                "cwd": null,
            },
            "at": "2026-04-28T00:00:00Z",
        },
    });
    let bytes = serde_json::to_vec(&req).unwrap();
    // Note: no trailing '\n' yet.
    stream.write_all(&bytes).await.unwrap();
    stream.flush().await.unwrap();

    // Yield to give the spawned handler a chance to enter `read_line`.
    tokio::time::sleep(std::time::Duration::from_millis(20)).await;

    // Fire shutdown. Server stops accepting; existing handler is
    // still blocked on its read.
    tx.send(()).unwrap();

    // Finish the admitted request after shutdown. The handler must apply
    // it and close the connection itself rather than waiting for a new
    // request; the client deliberately remains open while reading EOF.
    stream.write_all(b"\n").await.unwrap();
    stream.flush().await.unwrap();
    // Read the single response so we know the apply landed before
    // we drop the stream — this also gives the handler enough time
    // to write its reply.
    let mut response_buf = Vec::new();
    let _ = tokio::time::timeout(
        std::time::Duration::from_secs(1),
        tokio::io::AsyncReadExt::read_to_end(&mut stream, &mut response_buf),
    )
    .await;
    drop(stream);

    // `server.run` must wait for the handler to finish before
    // returning. The bounded timeout here is the test's deadline,
    // not the production drain timeout — we expect this to complete
    // in milliseconds.
    let outcome = tokio::time::timeout(std::time::Duration::from_secs(2), server_handle)
        .await
        .expect("server.run did not return after handler finished")
        .expect("server task panicked");
    outcome.expect("server.run returned an error");

    // The drained handler must have applied its event before
    // server.run returned. If we'd returned without waiting, the
    // store could be empty and we'd race the assertion.
    let snap = store.snapshot().await;
    assert_eq!(snap.len(), 1, "drained handler must have applied event");
    assert_eq!(snap[0].session_id, "drain-test");
}

/// In-memory daemon state for driving one `handle` without a `Server`.
pub(super) fn handler_context(
    collaboration: Arc<CollaborationStore>,
    reviews: crate::review::ReviewStore,
) -> crate::ipc::dispatch::ServerCtx {
    crate::ipc::dispatch::ServerCtx {
        #[cfg(feature = "dashboard")]
        home_state: None,
        started_at: time::OffsetDateTime::now_utc(),
        hook_spool: None,
        store: Store::shared(),
        backend: default_backend(),
        backends: vec![default_backend()],
        sessions: PtySessionBackend::shared(),
        collaboration,
        collaboration_audit: CollaborationAuditLog::in_memory(),
        ask: crate::ask::AskStore::in_memory(crate::ask::AskOptions::default()),
        agent_directory: Arc::default(),
        automation: AutomationStore::in_memory(crate::automation::AutomationConfig::default()),
        activity_path: None,
        restart: None,
        fleet: None,
        pipeline_runs: PipelineRunStore::in_memory(),
        reviews,
        work_store: Arc::new(tokio::sync::Mutex::new(
            crate::dashboard::work_store::WorkStore::memory(),
        )),
        work_up: WorkUpManager::new(PathBuf::from("/tmp/tend-disconnect-test.sock")),
        work_queue: crate::ipc::work_queue::QueueRuntime::new(
            crate::work_queue::WorkQueueStore::in_memory(),
            3,
        )
        .0,
        mux_snapshots: crate::mux_snapshot_control::MuxSnapshotControl::new(PathBuf::from(
            "/tmp/tend-disconnect-test.sock",
        )),
        config_path: None,
        dashboard_url: crate::dashboard_link::DashboardLink::default(),
        swap: None,
        owner_trust: None,
        spent_attestations: Arc::new(crate::owner_attestation::person::SpentIds::new(
            time::OffsetDateTime::now_utc(),
        )),
    }
}

#[tokio::test]
async fn client_disconnect_before_response_is_clean_handler_exit() {
    let (server_stream, mut client_stream) = Stream::pair().await.unwrap();
    let (_stopping_tx, stopping_rx) = watch::channel(false);
    let ctx = handler_context(
        CollaborationStore::in_memory(CollaborationOptions::default()),
        crate::review::ReviewStore::in_memory(),
    );
    let handle = tokio::spawn(handle(server_stream, ctx, stopping_rx));

    let req = serde_json::json!({
        "protocol": PROTOCOL_VERSION,
        "kind": "snapshot",
    });
    let mut bytes = serde_json::to_vec(&req).unwrap();
    bytes.push(b'\n');
    client_stream.write_all(&bytes).await.unwrap();
    client_stream.flush().await.unwrap();
    drop(client_stream);

    let outcome = tokio::time::timeout(std::time::Duration::from_secs(1), handle)
        .await
        .expect("handler should exit promptly")
        .expect("handler task panicked");
    outcome.expect("client disconnect should not be treated as a handler failure");
}

#[tokio::test]
async fn shutdown_closes_idle_connections_and_all_local_subscriptions_promptly() {
    let dir = tempdir().unwrap();
    let socket = dir.path().join("shutdown-streams.sock");
    let server = Server::new(socket.clone(), Store::shared());
    let (stop, receiver) = broadcast::channel(1);
    let task = tokio::spawn(server.run(receiver));
    wait_for_socket(&socket).await;
    let mut connections = Vec::new();
    for kind in [
        "subscribe",
        "subscribe_agent_changes",
        "pipeline_subscribe",
        "ask_subscribe",
        "collaboration_subscribe",
    ] {
        let stream = Stream::connect(&socket).await.unwrap();
        let mut reader = BufReader::new(stream);
        let mut bytes =
            serde_json::to_vec(&serde_json::json!({"protocol": PROTOCOL_VERSION, "kind": kind}))
                .unwrap();
        bytes.push(b'\n');
        reader.get_mut().write_all(&bytes).await.unwrap();
        let mut ack = String::new();
        reader.read_line(&mut ack).await.unwrap();
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&ack).unwrap()["ok"],
            true,
            "{kind}"
        );
        connections.push(reader);
    }
    // A persistent client has completed its request and is now idle.
    let mut idle = BufReader::new(Stream::connect(&socket).await.unwrap());
    idle.get_mut()
        .write_all(
            format!("{{\"protocol\":{PROTOCOL_VERSION},\"kind\":\"snapshot\"}}\n").as_bytes(),
        )
        .await
        .unwrap();
    let mut ack = String::new();
    idle.read_line(&mut ack).await.unwrap();
    connections.push(idle);
    stop.send(()).unwrap();
    tokio::time::timeout(Duration::from_secs(1), task)
        .await
        .expect("subscriptions must close without waiting for the five-second drain timeout")
        .unwrap()
        .unwrap();
    for mut reader in connections {
        let mut line = String::new();
        assert_eq!(reader.read_line(&mut line).await.unwrap(), 0);
    }
}

#[tokio::test]
async fn shutdown_abandons_an_in_flight_session_wait() {
    // `read_session_wait` parks a `spawn_blocking` thread for as long as
    // the client asked for — up to 30s. `spawn_blocking` cannot be
    // cancelled and `JoinSet::abort_all` only drops the join handle, so a
    // handler that kept awaiting it held the drain for the full
    // `HANDLER_DRAIN_TIMEOUT` on the way out. The macOS app keeps one of
    // these open per live terminal, which turned every tendd restart into
    // a five-second blackout: long enough that the app's own three-second
    // socket timeout fired first and reported the restart as a failure.
    if !std::path::Path::new("/bin/sh").exists() {
        return;
    }
    let dir = tempdir().unwrap();
    let socket = dir.path().join("shutdown-session-wait.sock");
    let sessions = PtySessionBackend::shared();
    // Silent and long-lived, so the wait can only end by being abandoned.
    let session = sessions
        .spawn_session(SpawnSession {
            command: "/bin/sh".into(),
            args: vec!["-c".into(), "sleep 30".into()],
            env: Vec::new(),
            cwd: None,
            name: None,
            cols: Some(80),
            rows: Some(24),
        })
        .unwrap();
    let server = Server::new(socket.clone(), Store::shared()).with_sessions(sessions.clone());
    let (stop, receiver) = broadcast::channel(1);
    let task = tokio::spawn(server.run(receiver));
    wait_for_socket(&socket).await;

    let mut waiting = BufReader::new(Stream::connect(&socket).await.unwrap());
    let mut bytes = serde_json::to_vec(&serde_json::json!({
        "protocol": PROTOCOL_VERSION,
        "kind": "read_session_wait",
        "session_id": session.id,
        "offset": 0,
        "timeout_ms": 20_000,
    }))
    .unwrap();
    bytes.push(b'\n');
    waiting.get_mut().write_all(&bytes).await.unwrap();
    // Let the handler reach the blocking wait before the signal lands.
    tokio::time::sleep(Duration::from_millis(150)).await;

    stop.send(()).unwrap();
    tokio::time::timeout(Duration::from_secs(1), task)
        .await
        .expect("a session wait must not hold the drain for its client's timeout")
        .unwrap()
        .unwrap();
    let mut line = String::new();
    assert_eq!(
        waiting.read_line(&mut line).await.unwrap(),
        0,
        "the abandoned wait must close the connection, not answer it"
    );
    let _ = sessions.terminate(&session.id);
}

#[cfg(unix)]
#[tokio::test]
async fn a_second_server_leaves_a_running_daemons_socket_alone() {
    let dir = tempdir().unwrap();
    let sock = dir.path().join("tend-claimed.sock");
    let server = Server::new(sock.clone(), Store::shared());
    let (tx, rx) = broadcast::channel(1);
    let handle = tokio::spawn(async move { server.run(rx).await.unwrap() });
    wait_for_socket(&sock).await;
    let bound = transport::endpoint_identity(&sock);

    // However the probe reads the first daemon — a full backlog refuses
    // like an orphan on macOS — its claim keeps the second one out.
    let (_tx2, rx2) = broadcast::channel(1);
    let second = Server::new(sock.clone(), Store::shared()).run(rx2).await;
    assert!(matches!(second, Err(RuntimeError::SocketInUse(_))));
    assert_eq!(transport::endpoint_identity(&sock), bound);
    Client::new(sock.clone())
        .hello(Duration::from_secs(2))
        .await
        .unwrap();

    tx.send(()).unwrap();
    handle.await.unwrap();
    assert!(!sock.exists(), "the daemon removes the socket it bound");
    assert!(
        !dir.path().join("tend-claimed.sock.lock").exists(),
        "and its claim"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn a_removed_socket_file_is_bound_again() {
    let dir = tempdir().unwrap();
    let sock = dir.path().join("tend-unlinked.sock");
    let server =
        Server::new(sock.clone(), Store::shared()).with_endpoint_check(Duration::from_millis(20));
    let (tx, rx) = broadcast::channel(1);
    let handle = tokio::spawn(async move { server.run(rx).await.unwrap() });
    wait_for_socket(&sock).await;

    std::fs::remove_file(&sock).unwrap();
    wait_for_socket(&sock).await;
    Client::new(sock.clone())
        .hello(Duration::from_secs(2))
        .await
        .unwrap();

    // A file someone else put at the path is not the daemon's to delete.
    tx.send(()).unwrap();
    handle.await.unwrap();
    let server =
        Server::new(sock.clone(), Store::shared()).with_endpoint_check(Duration::from_secs(60));
    let (tx, rx) = broadcast::channel(1);
    let handle = tokio::spawn(async move { server.run(rx).await.unwrap() });
    wait_for_socket(&sock).await;
    std::fs::remove_file(&sock).unwrap();
    std::fs::write(&sock, b"not a socket").unwrap();
    tx.send(()).unwrap();
    handle.await.unwrap();
    assert_eq!(std::fs::read(&sock).unwrap(), b"not a socket");
}

#[tokio::test]
async fn handler_budget_is_reserved_before_accepting_connections() {
    let dir = tempdir().unwrap();
    let sock = dir.path().join("tend-budget.sock");
    let store = Store::shared();
    let server = Server::new(sock.clone(), store).with_handler_limit(1);
    let (tx, rx) = broadcast::channel(1);
    let handle = tokio::spawn(async move { server.run(rx).await.unwrap() });
    wait_for_socket(&sock).await;

    let mut holder = Stream::connect(&sock).await.unwrap();
    holder.write_all(b"{").await.unwrap();
    holder.flush().await.unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;

    let mut second = Stream::connect(&sock).await.unwrap();
    let req = serde_json::json!({
        "protocol": PROTOCOL_VERSION,
        "kind": "snapshot",
    });
    let mut bytes = serde_json::to_vec(&req).unwrap();
    bytes.push(b'\n');
    second.write_all(&bytes).await.unwrap();
    second.flush().await.unwrap();
    let mut reader = BufReader::new(second);
    let mut line = String::new();

    let early = tokio::time::timeout(
        std::time::Duration::from_millis(100),
        reader.read_line(&mut line),
    )
    .await;
    assert!(
        early.is_err(),
        "server accepted a connection while no handler permit was available",
    );

    drop(holder);
    line.clear();
    let n = tokio::time::timeout(
        std::time::Duration::from_secs(2),
        reader.read_line(&mut line),
    )
    .await
    .expect("queued connection should be served after permit is released")
    .expect("read response");
    assert!(n > 0, "queued connection closed without a response");
    let resp: serde_json::Value = serde_json::from_str(line.trim()).unwrap();
    assert_eq!(resp["ok"], true);

    tx.send(()).unwrap();
    handle.await.unwrap();
}

#[tokio::test]
#[allow(clippy::too_many_lines)] // one IPC lifecycle verifies acceptance, closure and audit
async fn worker_spawn_release_is_console_scoped_and_audits_owner_and_operator_attempts() {
    use collaboration::{
        WorkerSpawnAcquisition, WorkerSpawnAction, WorkerSpawnPhase, WorkerSpawnSpec,
    };
    let dir = tempdir().unwrap();
    let socket = dir.path().join("worker-release.sock");
    let store = Store::shared();
    add_collaboration_agent(&store, "%1", "owner", AgentKind::ClaudeCode).await;
    add_collaboration_agent(&store, "%2", "other", AgentKind::ClaudeCode).await;
    let mailbox = CollaborationStore::in_memory(CollaborationOptions::default());
    let audit = CollaborationAuditLog::in_memory();
    let backend: SharedBackend = Arc::new(CollaborationTestBackend {
        panes: vec![
            collaboration_test_pane("%1", "0"),
            collaboration_test_pane("%2", "1"),
        ],
    });
    let server = Server::new(socket.clone(), store)
        .with_backends(vec![backend])
        .with_collaboration(mailbox)
        .with_collaboration_audit(audit.clone());
    let (stop, rx) = broadcast::channel(1);
    let serving = tokio::spawn(async move { server.run(rx).await.unwrap() });
    wait_for_socket(&socket).await;
    let client = Client::new(socket);
    let spec = WorkerSpawnSpec {
        agent_kind: AgentKind::Codex,
        role: None,
        launch_role: "reviewer".into(),
    };
    let mut console = pane_origin("%2");
    console.console = true;
    for owner_release in [true, false] {
        let WorkerSpawnAcquisition::LaunchToken { ticket } = client
            .collaboration_worker_acquire(&pane_origin("%1"), &spec)
            .await
            .unwrap()
        else {
            panic!("capacity not released")
        };
        let reservation = format!("reservation:{}", ticket.launch_id);
        let request = collaboration::NewRequest {
            body: "save before Begin".into(),
            dispatch_id: Some(uuid::Uuid::new_v4().to_string()),
            ..Default::default()
        };
        assert!(client
            .collaboration_send(&pane_origin("%2"), &reservation, &request)
            .await
            .is_err());
        let saved = client
            .collaboration_send(&ticket.origin, &reservation, &request)
            .await
            .unwrap();
        assert!(saved.to.pane.is_empty());
        let repeat = client
            .collaboration_send(&ticket.origin, &reservation, &request)
            .await
            .unwrap();
        assert_eq!(saved.id, repeat.id);
        client
            .collaboration_worker_spawn(&ticket, &WorkerSpawnAction::Begin)
            .await
            .unwrap();
        client
            .collaboration_worker_spawn(
                &ticket,
                &WorkerSpawnAction::Uncertain {
                    detail: "create result unknown".into(),
                },
            )
            .await
            .unwrap();
        assert!(client
            .collaboration_worker_spawn_release(
                &pane_origin("%2"),
                &ticket.launch_id,
                "not a console"
            )
            .await
            .is_err());
        if owner_release {
            client
                .collaboration_worker_spawn(
                    &ticket,
                    &WorkerSpawnAction::Release {
                        reason: "owner verified no effects and stopped launcher".into(),
                    },
                )
                .await
                .unwrap();
        } else {
            client
                .collaboration_worker_spawn_release(
                    &console,
                    &ticket.launch_id,
                    "operator verified no effects and stopped launcher",
                )
                .await
                .unwrap();
        }
        assert!(client
            .collaboration_worker_spawns()
            .await
            .unwrap()
            .iter()
            .any(|r| r.launch_id == ticket.launch_id && r.phase == WorkerSpawnPhase::Failed));
        let expired = client
            .collaboration_get(&ticket.origin, &saved.id)
            .await
            .unwrap();
        assert_eq!(expired.status, collaboration::RequestStatus::Expired);
    }
    let entries = audit.entries().await;
    let releases: Vec<_> = entries
        .iter()
        .filter(|e| e.operation == CollaborationAuditOperation::WorkerSpawnRelease)
        .collect();
    assert_eq!(releases.len(), 4);
    assert_eq!(releases.iter().filter(|e| e.ok).count(), 2);
    assert!(releases
        .iter()
        .all(|e| e.target.is_some() && e.release_reason.is_some()));
    stop.send(()).unwrap();
    serving.await.unwrap();
}

#[tokio::test]
async fn worker_capacity_is_shared_by_independent_ipc_clients() {
    use collaboration::{WorkerSpawnAcquisition, WorkerSpawnAction, WorkerSpawnSpec};
    let dir = tempdir().unwrap();
    let socket = dir.path().join("worker-capacity.sock");
    let store = Store::shared();
    add_collaboration_agent(&store, "%1", "first-caller", AgentKind::ClaudeCode).await;
    add_collaboration_agent(&store, "%2", "second-caller", AgentKind::ClaudeCode).await;
    let mailbox = CollaborationStore::in_memory(CollaborationOptions::default());
    let (stop, serving) = wait_test_server(&socket, &store, &mailbox).await;
    // Distinct clients/connections model two separate MCP server processes;
    // neither can rely on a local mutex or the other's cached room view.
    let first = Client::new(socket.clone());
    let second = Client::new(socket);
    assert!(first
        .hello(Duration::from_secs(2))
        .await
        .unwrap()
        .capabilities
        .iter()
        .any(|c| c == collaboration::WORKER_SPAWN_CAPABILITY));
    let provider = WorkerSpawnSpec {
        agent_kind: AgentKind::Codex,
        role: None,
        launch_role: "reviewer".into(),
    };
    let role = WorkerSpawnSpec {
        role: Some("reviewer".into()),
        ..provider.clone()
    };
    let first_origin = pane_origin("%1");
    let mut second_origin = pane_origin("%2");
    second_origin.socket = Some("/tmp/tmux-1000/default".into());
    let (a, b) = tokio::join!(
        first.collaboration_worker_acquire(&first_origin, &provider),
        second.collaboration_worker_acquire(&second_origin, &role),
    );
    let outcomes = [a.unwrap(), b.unwrap()];
    let tickets = outcomes
        .iter()
        .filter_map(|o| match o {
            WorkerSpawnAcquisition::LaunchToken { ticket } => Some(ticket),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(tickets.len(), 1);
    let pending = outcomes
        .iter()
        .find_map(|o| match o {
            WorkerSpawnAcquisition::Pending { launch_id, .. } => Some(launch_id),
            _ => None,
        })
        .unwrap();
    assert_eq!(pending, &tickets[0].launch_id);
    first
        .collaboration_worker_spawn(tickets[0], &WorkerSpawnAction::Begin)
        .await
        .unwrap();
    assert!(second
        .collaboration_worker_spawn(tickets[0], &WorkerSpawnAction::Begin)
        .await
        .is_err());
    first
        .collaboration_worker_spawn(tickets[0], &WorkerSpawnAction::Renew)
        .await
        .unwrap();
    stop.send(()).unwrap();
    serving.await.unwrap();
}

#[tokio::test]
async fn the_worker_inventory_lists_only_sessions_that_are_workers() {
    let dir = tempdir().unwrap();
    let socket = dir.path().join("workers.sock");
    let store = Store::shared();
    add_collaboration_agent(&store, "%1", "primary", AgentKind::ClaudeCode).await;
    add_collaboration_agent(&store, "%2", "worker", AgentKind::Codex).await;
    let mailbox = collaboration::CollaborationStore::in_memory(
        collaboration::CollaborationOptions::default(),
    );
    let (stop, serving) = wait_test_server(&socket, &store, &mailbox).await;
    let client = Client::new(socket.clone());
    assert!(client
        .collaboration_workers(3600)
        .await
        .unwrap()
        .workers
        .is_empty());

    client
        .collaboration_purpose(&pane_origin("%2"), collaboration::LaunchPurpose::Worker)
        .await
        .unwrap();
    client
        .collaboration_send(
            &pane_origin("%1"),
            "pane:%2",
            &NewRequest {
                body: "review".into(),
                ..NewRequest::default()
            },
        )
        .await
        .unwrap();
    let inventory = client.collaboration_workers(3600).await.unwrap();
    assert_eq!(inventory.workers.len(), 1, "{inventory:?}");
    let worker = &inventory.workers[0];
    assert_eq!(worker.agent_session_id, "worker");
    assert_eq!(worker.queued_requests, 1);
    assert_eq!(inventory.idle_threshold_secs, 3600);
    stop.send(()).unwrap();
    serving.await.unwrap();
}

#[tokio::test]
async fn a_wait_cut_short_by_a_restart_is_answered_and_retried_until_the_reply() {
    let dir = tempdir().unwrap();
    let socket = dir.path().join("wait-restart.sock");
    let store = Store::shared();
    add_collaboration_agent(&store, "%1", "sender", AgentKind::Codex).await;
    add_collaboration_agent(&store, "%2", "recipient", AgentKind::ClaudeCode).await;
    let mailbox = collaboration::CollaborationStore::in_memory(
        collaboration::CollaborationOptions::default(),
    );
    let (stop, serving) = wait_test_server(&socket, &store, &mailbox).await;
    let client = Client::new(socket.clone());
    let request = client
        .collaboration_send(
            &pane_origin("%1"),
            "pane:%2",
            &NewRequest {
                task_contract: None,
                supersedes_request_id: None,
                body: "review".into(),
                ..NewRequest::default()
            },
        )
        .await
        .unwrap();
    client
        .collaboration_claim(&pane_origin("%2"), &request.id)
        .await
        .unwrap();

    let waiting = client.clone();
    let id = request.id.clone();
    let waiter = tokio::spawn(async move {
        waiting
            .collaboration_wait(&pane_origin("%1"), &id, 20)
            .await
    });
    tokio::time::sleep(Duration::from_millis(200)).await;

    // The interrupted wait is answered, so shutdown does not have to burn
    // the drain budget aborting it.
    let stopped = std::time::Instant::now();
    stop.send(()).unwrap();
    serving.await.unwrap();
    assert!(
        stopped.elapsed() < HANDLER_DRAIN_TIMEOUT,
        "shutdown waited {:?} on the wait handler",
        stopped.elapsed()
    );
    assert!(!waiter.is_finished(), "the wait must ride out the restart");

    let (stop, serving) = wait_test_server(&socket, &store, &mailbox).await;
    let recipient: collaboration::Participant =
        serde_json::from_value(serde_json::to_value(&request.to).unwrap()).unwrap();
    mailbox
        .reply(
            &recipient,
            &request.id,
            RequestStatus::Completed,
            "real reply".into(),
            vec![],
        )
        .await
        .unwrap();
    let observed = tokio::time::timeout(Duration::from_secs(10), waiter)
        .await
        .expect("the retried wait sees the reply")
        .unwrap()
        .expect("the wait succeeds after the restart");
    assert_eq!(observed.status, RequestStatus::Completed);
    assert_eq!(observed.reply.unwrap().body, "real reply");
    stop.send(()).unwrap();
    serving.await.unwrap();
}

#[tokio::test]
async fn retries_stop_at_the_original_deadline_and_an_unreached_daemon_fails_at_once() {
    let dir = tempdir().unwrap();
    let socket = dir.path().join("wait-deadline.sock");
    let store = Store::shared();
    add_collaboration_agent(&store, "%1", "sender", AgentKind::Codex).await;
    add_collaboration_agent(&store, "%2", "recipient", AgentKind::ClaudeCode).await;
    let mailbox = collaboration::CollaborationStore::in_memory(
        collaboration::CollaborationOptions::default(),
    );
    let (stop, serving) = wait_test_server(&socket, &store, &mailbox).await;
    let client = Client::new(socket.clone());
    let request = client
        .collaboration_send(
            &pane_origin("%1"),
            "pane:%2",
            &NewRequest {
                task_contract: None,
                supersedes_request_id: None,
                body: "review".into(),
                ..NewRequest::default()
            },
        )
        .await
        .unwrap();
    let waiting = client.clone();
    let id = request.id.clone();
    let started = std::time::Instant::now();
    let waiter =
        tokio::spawn(async move { waiting.collaboration_wait(&pane_origin("%1"), &id, 2).await });
    tokio::time::sleep(Duration::from_millis(200)).await;
    stop.send(()).unwrap();
    serving.await.unwrap();
    // The daemon never comes back: the wait gives up near its own
    // deadline instead of retrying forever or resetting the budget.
    let outcome = waiter.await.unwrap();
    assert!(outcome.is_err(), "{outcome:?}");
    assert!(
        started.elapsed() < Duration::from_secs(4),
        "gave up after {:?}",
        started.elapsed()
    );

    // A daemon this wait never reached is down, not restarting.
    let started = std::time::Instant::now();
    let missing = Client::new(dir.path().join("missing.sock"));
    let error = missing
        .collaboration_wait(&pane_origin("%1"), &request.id, 30)
        .await
        .unwrap_err();
    assert!(matches!(error, RuntimeError::NotConnected(_)), "{error}");
    assert!(started.elapsed() < Duration::from_secs(1));
}

#[cfg(unix)]
#[tokio::test]
async fn a_wait_retries_when_the_daemon_closes_right_after_hello() {
    let dir = tempdir().unwrap();
    let socket = dir.path().join("closing-after-hello.sock");
    let listener = tokio::net::UnixListener::bind(&socket).unwrap();
    let accepted = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let counter = Arc::clone(&accepted);
    let closing = tokio::spawn(async move {
        loop {
            let (stream, _) = listener.accept().await.unwrap();
            counter.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            let (reader, mut writer) = stream.into_split();
            let mut reader = BufReader::new(reader);
            let mut line = String::new();
            reader.read_line(&mut line).await.unwrap();
            // Answer hello, then stop without reading the request: the
            // client's write of the wait itself is what fails.
            let _ = writer.write_all(b"{\"ok\":true}\n").await;
        }
    });
    let started = std::time::Instant::now();
    let error = Client::new(socket)
        .collaboration_wait(&pane_origin("%1"), "req", 2)
        .await
        .unwrap_err();
    assert!(
        started.elapsed() >= Duration::from_secs(1),
        "gave up after {:?} on {error}",
        started.elapsed()
    );
    assert!(accepted.load(std::sync::atomic::Ordering::SeqCst) >= 2);
    closing.abort();
}

#[cfg(unix)]
#[tokio::test]
async fn a_connection_closed_without_an_answer_is_disconnected_not_bad_json() {
    let dir = tempdir().unwrap();
    let socket = dir.path().join("closing.sock");
    let listener = tokio::net::UnixListener::bind(&socket).unwrap();
    let closing = tokio::spawn(async move {
        for answer_hello in [false, true] {
            let (stream, _) = listener.accept().await.unwrap();
            let (reader, mut writer) = stream.into_split();
            let mut reader = BufReader::new(reader);
            let mut line = String::new();
            reader.read_line(&mut line).await.unwrap();
            if answer_hello {
                writer.write_all(b"{\"ok\":true}\n").await.unwrap();
                line.clear();
                reader.read_line(&mut line).await.unwrap();
            }
            // Close without answering.
        }
    });
    let client = Client::new(socket);
    let request = serde_json::json!({"protocol": PROTOCOL_VERSION, "kind": "status"});
    for _ in 0..2 {
        let error = client.call(&request).await.unwrap_err();
        assert!(matches!(error, RuntimeError::Disconnected), "{error}");
    }
    closing.await.unwrap();
}

/// Legacy strict-match path: a client that never sends `hello` and
/// pins a mismatched `protocol` on a snapshot request gets the
/// "protocol mismatch" error. Negotiation is opt-in; pre-`hello`
/// connections keep the old behaviour.
#[tokio::test]
async fn rejects_wrong_protocol_without_hello() {
    let dir = tempdir().unwrap();
    let sock = dir.path().join("tend-test.sock");
    let store = Store::shared();
    let server = Server::new(sock.clone(), store);
    let (tx, rx) = broadcast::channel(1);
    let handle = tokio::spawn(async move { server.run(rx).await.unwrap() });
    wait_for_socket(&sock).await;

    let resp = raw_call(
        &sock,
        &serde_json::json!({ "protocol": 999, "kind": "snapshot" }),
    )
    .await;
    assert_eq!(resp["ok"], false);
    assert!(resp["error"]
        .as_str()
        .unwrap()
        .contains("protocol mismatch"));

    tx.send(()).unwrap();
    handle.await.unwrap();
}

/// `hello` returns the supported protocol range and the capability
/// tag list, and echoes the requested `protocol` back in the
/// response envelope.
#[tokio::test]
async fn hello_returns_capabilities_and_negotiated_protocol() {
    let dir = tempdir().unwrap();
    let sock = dir.path().join("tend-hello.sock");
    let store = Store::shared();
    let server = Server::new(sock.clone(), store);
    let (tx, rx) = broadcast::channel(1);
    let handle = tokio::spawn(async move { server.run(rx).await.unwrap() });
    wait_for_socket(&sock).await;

    let resp = raw_call(
        &sock,
        &serde_json::json!({
            "protocol": PROTOCOL_VERSION,
            "kind": "hello",
            "client": "tend-test/0.0.0",
        }),
    )
    .await;
    assert_eq!(resp["ok"], true);
    assert_eq!(resp["protocol"], i64::from(PROTOCOL_VERSION));
    assert_eq!(resp["min_protocol"], i64::from(MIN_PROTOCOL_VERSION));
    assert_eq!(resp["max_protocol"], i64::from(PROTOCOL_VERSION));
    let caps: Vec<&str> = resp["capabilities"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap())
        .collect();
    assert!(caps.contains(&"waiting_choice"));
    assert!(caps.contains(&"needs_choice"));
    assert!(caps.contains(&"rate_limited"));
    assert!(caps.contains(&"collaboration_wait"));
    assert!(caps.contains(&"fleet_raw_capture_v1"));
    assert!(caps.contains(&"session_bytes_v1"));
    assert!(caps.contains(&"work_control_v1"));
    assert!(caps.contains(&"session_attachment_identity_v1"));
    assert!(caps.contains(&"session_wait_v1"));
    assert!(caps.contains(&"collaboration_subscribe"));
    assert!(caps.contains(&"decision_subscribe_v1"));
    assert!(caps.contains(&"pipeline_subscribe"));
    assert!(caps.contains(&"ask_subscribe"));
    assert!(caps.contains(&"ask_one_turn_credential_v1"));
    assert!(caps.contains(&"ask_status_v1"));
    assert!(caps.contains(&"ask_conversations_v1"));
    assert!(caps.contains(&"ask_send_new_v1"));
    assert!(caps.contains(&"ask_providers_v1"));
    assert!(caps.contains(&"ask_agy_v1"));
    assert!(caps.contains(&"ask_provider_default_v1"));
    assert!(caps.contains(&"work_compose_v1"));
    assert!(caps.contains(&"ask_one_shot_v1"));
    assert!(!caps.contains(&RESTART_CAPABILITY));
    assert!(!caps.contains(&STOP_CAPABILITY));
    assert!(resp["generation"].is_null());

    tx.send(()).unwrap();
    handle.await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn swap_requests_go_to_the_service_off_the_reactor() {
    let swap = FakeSwap::new(true);
    let (_dir, client, tx, handle) =
        swap_server(Some(Arc::clone(&swap) as Arc<dyn crate::swap_api::SwapJobs>)).await;
    assert!(advertises_swap(
        &client.hello(Duration::from_secs(2)).await.unwrap()
    ));

    let overrides = crate::swap_api::SwapOverrides::default();
    let first = client.swap_job_start("key-1", &overrides).await.unwrap();
    assert!(!first.existing);
    // A lost acknowledgement: the same key again, or a status by key,
    // finds the same job.
    let again = client.swap_job_start("key-1", &overrides).await.unwrap();
    assert_eq!(
        (again.job_id.as_str(), again.existing),
        (first.job_id.as_str(), true)
    );
    let by_key = client
        .swap_job_status(&crate::swap_api::JobRef::Key("key-1".into()))
        .await
        .unwrap();
    assert_eq!(by_key.job_id, first.job_id);
    assert!(client.swap_plan(&overrides).await.unwrap().executable);

    tx.send(()).unwrap();
    handle.await.unwrap();
}

/// A halted service is not advertised and takes no job, yet its jobs
/// stay readable.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_halted_swap_service_still_answers_status() {
    let swap = FakeSwap::new(true);
    let (_dir, client, tx, handle) =
        swap_server(Some(Arc::clone(&swap) as Arc<dyn crate::swap_api::SwapJobs>)).await;
    let overrides = crate::swap_api::SwapOverrides::default();
    let accepted = client.swap_job_start("key", &overrides).await.unwrap();
    swap.healthy
        .store(false, std::sync::atomic::Ordering::SeqCst);

    let hello = client.hello(Duration::from_secs(2)).await.unwrap();
    assert!(!advertises_swap(&hello));
    // A halted service can still be told to stop a job.
    assert!(hello
        .capabilities
        .iter()
        .any(|c| c == SWAP_CANCEL_CAPABILITY));
    assert!(client
        .swap_job_cancel(&crate::swap_api::JobRef::Id(accepted.job_id.clone()))
        .await
        .is_ok());
    assert!(client.swap_job_start("next", &overrides).await.is_err());
    let status = client
        .swap_job_status(&crate::swap_api::JobRef::Id(accepted.job_id.clone()))
        .await
        .unwrap();
    assert_eq!(status.job_id, accepted.job_id);
    let plan = client.swap_plan(&overrides).await.unwrap();
    assert!(!plan.executable);
    assert!(plan.unavailable.is_some());

    tx.send(()).unwrap();
    handle.await.unwrap();
}

/// Health answers in every state: ready, halted, a service that never
/// opened (its reason, and no cancel offered), none at all, and a check
/// too slow to wait for.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn swap_health_answers_in_every_state() {
    let swap = FakeSwap::new(true);
    let (_dir, client, tx, handle) =
        swap_server(Some(Arc::clone(&swap) as Arc<dyn crate::swap_api::SwapJobs>)).await;
    let hello = client.hello(Duration::from_secs(2)).await.unwrap();
    assert!(hello
        .capabilities
        .iter()
        .any(|c| c == SWAP_HEALTH_CAPABILITY));
    let ready = client.swap_health().await.unwrap();
    assert_eq!(ready.readiness, crate::swap_api::SwapReadiness::Ready);
    swap.healthy
        .store(false, std::sync::atomic::Ordering::SeqCst);
    let halted = client.swap_health().await.unwrap();
    assert_eq!(halted.readiness, crate::swap_api::SwapReadiness::Halted);
    tx.send(()).unwrap();
    handle.await.unwrap();

    let unopened: Arc<dyn crate::swap_api::SwapJobs> = Arc::new(
        crate::swap_api::UnopenedSwap::new("schema 9, this build reads 2".into(), 2),
    );
    let (_dir, client, tx, handle) = swap_server(Some(unopened)).await;
    let hello = client.hello(Duration::from_secs(2)).await.unwrap();
    assert!(hello
        .capabilities
        .iter()
        .any(|c| c == SWAP_HEALTH_CAPABILITY));
    assert!(!hello
        .capabilities
        .iter()
        .any(|c| c == SWAP_CANCEL_CAPABILITY));
    let health = client.swap_health().await.unwrap();
    assert_eq!(
        health.readiness,
        crate::swap_api::SwapReadiness::Unavailable
    );
    assert!(health.reason.unwrap().contains("schema 9"));
    tx.send(()).unwrap();
    handle.await.unwrap();

    let (_dir, client, tx, handle) = swap_server(None).await;
    assert!(client.swap_health().await.is_err());
    tx.send(()).unwrap();
    handle.await.unwrap();

    let mut slow = FakeSwap::new(true);
    Arc::get_mut(&mut slow).unwrap().slow_health = true;
    let (_dir, client, tx, handle) =
        swap_server(Some(slow as Arc<dyn crate::swap_api::SwapJobs>)).await;
    let started = std::time::Instant::now();
    let error = client.swap_health().await.unwrap_err().to_string();
    assert!(error.contains("did not answer"), "{error}");
    assert!(started.elapsed() < Duration::from_secs(3));
    tx.send(()).unwrap();
    handle.await.unwrap();
}

/// `swap_health` says when the account module is off, as a field, and
/// only then; hello advertises that it does.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn swap_health_says_when_the_account_module_is_off() {
    let off: Arc<dyn crate::swap_api::SwapJobs> = Arc::new(
        crate::swap_api::UnopenedSwap::module_off("the account module is not enabled".into(), 2),
    );
    let response = crate::ipc::swap::swap_health_response(Some(&off)).await;
    let swap = response.swap.expect("health answers");
    assert_eq!(swap["module_off"], serde_json::Value::Bool(true));
    assert_eq!(swap["readiness"], "unavailable");

    let failed: Arc<dyn crate::swap_api::SwapJobs> = Arc::new(crate::swap_api::UnopenedSwap::new(
        "schema 9, this build reads 2".into(),
        2,
    ));
    let response = crate::ipc::swap::swap_health_response(Some(&failed)).await;
    assert_eq!(
        response.swap.expect("health answers")["module_off"],
        serde_json::Value::Bool(false)
    );

    let ready = FakeSwap::new(true);
    let (_dir, client, tx, handle) = swap_server(Some(
        Arc::clone(&ready) as Arc<dyn crate::swap_api::SwapJobs>
    ))
    .await;
    let hello = client.hello(Duration::from_secs(2)).await.unwrap();
    assert!(hello
        .capabilities
        .iter()
        .any(|c| c == SWAP_HEALTH_MODULE_CAPABILITY));
    let response = crate::ipc::swap::swap_health_response(Some(
        &(ready as Arc<dyn crate::swap_api::SwapJobs>),
    ))
    .await;
    assert_eq!(
        response.swap.expect("health answers")["module_off"],
        serde_json::Value::Bool(false)
    );
    tx.send(()).unwrap();
    handle.await.unwrap();
}

/// No service: nothing advertised, every swap request refused — no
/// other path is taken.
#[tokio::test]
async fn without_a_swap_service_every_swap_request_is_refused() {
    let (_dir, client, tx, handle) = swap_server(None).await;
    let hello = client.hello(Duration::from_secs(2)).await.unwrap();
    assert!(!advertises_swap(&hello));
    assert!(!hello
        .capabilities
        .iter()
        .any(|c| c == SWAP_CANCEL_CAPABILITY));
    let overrides = crate::swap_api::SwapOverrides::default();
    let refused = client.swap_job_start("key", &overrides).await.unwrap_err();
    assert!(refused.to_string().contains("unavailable"), "{refused}");
    assert!(client
        .swap_job_status(&crate::swap_api::JobRef::Key("key".into()))
        .await
        .is_err());
    tx.send(()).unwrap();
    handle.await.unwrap();
}

/// A health check that cannot answer in time is not advertised, and
/// `hello` does not wait for it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_slow_swap_health_check_is_not_advertised() {
    let swap = Arc::new(FakeSwap {
        healthy: std::sync::atomic::AtomicBool::new(true),
        slow_health: true,
        jobs: std::sync::Mutex::new(Vec::new()),
    });
    let (_dir, client, tx, handle) =
        swap_server(Some(swap as Arc<dyn crate::swap_api::SwapJobs>)).await;
    let started = std::time::Instant::now();
    let hello = client.hello(Duration::from_secs(5)).await.unwrap();
    assert!(!advertises_swap(&hello));
    assert!(started.elapsed() < Duration::from_millis(1500));
    tx.send(()).unwrap();
    handle.await.unwrap();
}

#[tokio::test]
async fn ask_subscription_wakes_on_store_revision_without_polling() {
    let dir = tempdir().unwrap();
    let sock = dir.path().join("tend-ask-subscribe.sock");
    let ask = crate::ask::AskStore::in_memory(crate::ask::AskOptions::default());
    let server = Server::new(sock.clone(), Store::shared()).with_ask(Arc::clone(&ask));
    let (tx, rx) = broadcast::channel(1);
    let handle = tokio::spawn(async move { server.run(rx).await.unwrap() });
    wait_for_socket(&sock).await;

    let mut updates = Client::new(sock.clone()).ask_subscribe().await.unwrap();
    let next_agent = if ask.agent().await == "claude" {
        "codex"
    } else {
        "claude"
    };
    ask.set_agent(next_agent).await.unwrap();
    let revision = tokio::time::timeout(Duration::from_secs(1), updates.recv())
        .await
        .expect("ask revision should be pushed")
        .unwrap()
        .expect("stream should remain open");
    assert_eq!(revision, 1);

    tx.send(()).unwrap();
    handle.await.unwrap();
}

#[tokio::test]
async fn ask_status_reports_the_explicit_runtime_grant() {
    let dir = tempdir().unwrap();
    let sock = dir.path().join("tend-ask-status.sock");
    let store = Store::shared();
    let ask = crate::ask::AskStore::in_memory(crate::ask::AskOptions {
        permission_mode: crate::config::AskPermissionMode::Plan,
        ..crate::ask::AskOptions::default()
    });
    let server = Server::new(sock.clone(), store).with_ask(ask);
    let (tx, rx) = broadcast::channel(1);
    let handle = tokio::spawn(async move { server.run(rx).await.unwrap() });
    wait_for_socket(&sock).await;

    let status = raw_call(
        &sock,
        &serde_json::json!({"protocol": crate::ipc::PROTOCOL_VERSION, "kind": "ask_status"}),
    )
    .await;
    assert_eq!(status["ask_permission_mode"], "plan");
    assert!(status["ask_runtime_id"].as_str().is_some());
    let rejected = raw_call(
        &sock,
        &serde_json::json!({
            "protocol": crate::ipc::PROTOCOL_VERSION, "kind": "ask_send_checked",
            "runtime_id": uuid::Uuid::nil(), "provider": "claude", "prompt": "Check the status"
        }),
    )
    .await;
    assert_eq!(rejected["ok"], false);
    assert!(rejected["error"]
        .as_str()
        .unwrap()
        .contains("daemon changed"));

    let client = Client::new(sock);
    assert!(!client.ask_status().await.unwrap());

    tx.send(()).unwrap();
    handle.await.unwrap();
}

#[tokio::test]
async fn ask_conversations_can_be_created_listed_and_reselected_over_ipc() {
    let dir = tempdir().unwrap();
    let sock = dir.path().join("tend-ask-conversations.sock");
    let store = Store::shared();
    let server = Server::new(sock.clone(), store);
    let (tx, rx) = broadcast::channel(1);
    let handle = tokio::spawn(async move { server.run(rx).await.unwrap() });
    wait_for_socket(&sock).await;

    let client = Client::new(sock);
    let first = client.ask_reset().await.unwrap();
    let second = client.ask_reset().await.unwrap();
    assert_ne!(first.id, second.id);

    let (conversations, active) = client.ask_conversation_list().await.unwrap();
    assert_eq!(conversations.len(), 2);
    assert_eq!(active.unwrap().id, second.id);

    let selected = client.ask_conversation_select(&first.id).await.unwrap();
    assert_eq!(selected.id, first.id);
    let (_, active) = client.ask_conversation_list().await.unwrap();
    assert_eq!(active.unwrap().id, first.id);

    tx.send(()).unwrap();
    handle.await.unwrap();
}

#[tokio::test]
async fn ask_send_new_creates_the_conversation_with_its_first_turn() {
    let dir = tempdir().unwrap();
    let sock = dir.path().join("tend-ask-send-new.sock");
    let mut providers = std::collections::BTreeMap::new();
    providers.insert(
        "claude".into(),
        crate::config::AskProviderConfig {
            executable: Some("/definitely/missing/tend-test-agent".into()),
            ..crate::config::AskProviderConfig::default()
        },
    );
    let ask = crate::ask::AskStore::in_memory(crate::ask::AskOptions {
        enabled: true,
        providers,
        ..crate::ask::AskOptions::default()
    });
    let server = Server::new(sock.clone(), Store::shared()).with_ask(ask);
    let (tx, rx) = broadcast::channel(1);
    let handle = tokio::spawn(async move { server.run(rx).await.unwrap() });
    wait_for_socket(&sock).await;

    let client = Client::new(sock);
    let entry = client.ask_send_new("independent question").await.unwrap();
    let (conversations, active) = client.ask_conversation_list().await.unwrap();

    assert_eq!(conversations.len(), 1);
    assert_eq!(entry.conversation_id, active.map(|item| item.id));

    tx.send(()).unwrap();
    handle.await.unwrap();
}

#[test]
fn automation_requests_deserialize_from_their_documented_shapes() {
    let list: RequestBody =
        serde_json::from_value(serde_json::json!({"kind": "automation_list"})).unwrap();
    assert!(matches!(list, RequestBody::AutomationList {}));

    let log: RequestBody =
        serde_json::from_value(serde_json::json!({"kind": "automation_log", "limit": 20})).unwrap();
    assert!(matches!(
        log,
        RequestBody::AutomationLog { limit: Some(20) }
    ));
    // `limit` is optional; absent means "the whole retained ledger".
    let log: RequestBody =
        serde_json::from_value(serde_json::json!({"kind": "automation_log"})).unwrap();
    assert!(matches!(log, RequestBody::AutomationLog { limit: None }));

    let toggle: RequestBody = serde_json::from_value(serde_json::json!({
        "kind": "automation_set_enabled",
        "name": "resume-after-limit",
        "enabled": false,
    }))
    .unwrap();
    match toggle {
        RequestBody::AutomationSetEnabled { name, enabled } => {
            assert_eq!(name.as_deref(), Some("resume-after-limit"));
            assert!(!enabled);
        }
        other => panic!("unexpected {other:?}"),
    }

    let pause: RequestBody = serde_json::from_value(serde_json::json!({
        "kind": "automation_pause",
        "until": "2026-09-03T13:00:00Z",
    }))
    .unwrap();
    match pause {
        RequestBody::AutomationPause { until } => assert_eq!(
            until,
            Some(time::macros::datetime!(2026-09-03 13:00:00 UTC))
        ),
        other => panic!("unexpected {other:?}"),
    }
    // `null` is how a client lifts the hold.
    let resume: RequestBody =
        serde_json::from_value(serde_json::json!({"kind": "automation_pause", "until": null}))
            .unwrap();
    assert!(matches!(
        resume,
        RequestBody::AutomationPause { until: None }
    ));

    let set: RequestBody = serde_json::from_value(serde_json::json!({
        "kind": "automation_set_rule",
        "rule": {
            "name": "resume-after-limit",
            "on": "rate_limited",
            "action": "send_prompt",
            "text": "continue",
            "wait": "reset+2m",
            "agent": ["claude", "codex"],
        },
    }))
    .unwrap();
    match set {
        RequestBody::AutomationSetRule { rule } => {
            assert_eq!(rule.name, "resume-after-limit");
            assert_eq!(rule.text.as_deref(), Some("continue"));
            assert_eq!(rule.agent.len(), 2);
            rule.validate().unwrap();
        }
        other => panic!("unexpected {other:?}"),
    }

    let remove: RequestBody = serde_json::from_value(
        serde_json::json!({"kind": "automation_remove_rule", "name": "resume-after-limit"}),
    )
    .unwrap();
    assert!(
        matches!(remove, RequestBody::AutomationRemoveRule { name } if name == "resume-after-limit")
    );

    let test: RequestBody = serde_json::from_value(
        serde_json::json!({"kind": "automation_test", "name": "resume-after-limit"}),
    )
    .unwrap();
    assert!(matches!(test, RequestBody::AutomationTest { name } if name == "resume-after-limit"));

    // Clients feature-gate on the tag, not the protocol number.
    assert!(CAPABILITIES.contains(&"automation_v1"));
}

#[tokio::test]
async fn automation_rules_can_be_written_toggled_and_removed_over_ipc() {
    let dir = tempdir().unwrap();
    let sock = dir.path().join("tend-automation.sock");
    let config_path = dir.path().join("config.toml");
    std::fs::write(&config_path, "# tend\n").unwrap();
    let automation = crate::automation::AutomationStore::new(
        crate::automation::AutomationConfig::default(),
        Some(config_path.clone()),
        crate::automation::AutomationLedger::in_memory(),
    );
    let server = Server::new(sock.clone(), Store::shared()).with_automation(automation);
    let (tx, rx) = broadcast::channel(1);
    let handle = tokio::spawn(async move { server.run(rx).await.unwrap() });
    wait_for_socket(&sock).await;
    let client = Client::new(sock);

    // A fresh install ships no rules.
    let rules = client.automation_list().await.unwrap();
    assert!(rules.enabled);
    assert!(rules.rules.is_empty());

    let mut rule = crate::automation::AutomationRule::new(
        "resume-after-limit",
        crate::automation::AutomationEvent::RateLimited,
        crate::automation::AutomationAction::SendPrompt,
    );
    rule.text = Some("continue".into());
    rule.wait = Some(crate::automation::parse_wait("reset+2m").unwrap());
    let rules = client.automation_set_rule(&rule).await.unwrap();
    assert_eq!(rules.rules.len(), 1);
    // The daemon rewrites the anchor into the template spelling every
    // other tend value uses.
    assert_eq!(rules.rules[0].wait, "{{reset}}+2m");
    assert!(std::fs::read_to_string(&config_path)
        .unwrap()
        .contains("[[automation.rule]]"));

    // Same name upserts rather than duplicating.
    rule.text = Some("keep going".into());
    let rules = client.automation_set_rule(&rule).await.unwrap();
    assert_eq!(rules.rules.len(), 1);
    assert_eq!(rules.rules[0].text.as_deref(), Some("keep going"));

    let rules = client
        .automation_set_enabled("resume-after-limit", false)
        .await
        .unwrap();
    assert!(!rules.rules[0].enabled);

    let until = time::OffsetDateTime::now_utc() + time::Duration::hours(1);
    let rules = client.automation_pause(Some(until)).await.unwrap();
    assert!(rules.paused_until.is_some());
    let rules = client.automation_pause(None).await.unwrap();
    assert!(rules.paused_until.is_none());

    // Nothing has fired, so the ledger is empty and `test` finds no
    // capped agent in an empty registry.
    assert!(client.automation_log(Some(10)).await.unwrap().is_empty());
    let report = client.automation_test("resume-after-limit").await.unwrap();
    assert!(report.candidates.is_empty());

    let rules = client
        .automation_remove_rule("resume-after-limit")
        .await
        .unwrap();
    assert!(rules.rules.is_empty());
    // An unknown name is refused rather than silently succeeding.
    assert!(client.automation_remove_rule("nope").await.is_err());

    tx.send(()).unwrap();
    handle.await.unwrap();
}

#[allow(clippy::too_many_lines)] // one documented wire shape per block
#[test]
fn provider_and_compose_requests_deserialize_from_their_documented_shapes() {
    let providers: RequestBody =
        serde_json::from_value(serde_json::json!({"kind": "ask_providers"})).unwrap();
    assert!(matches!(providers, RequestBody::AskProviders {}));

    let configure: RequestBody = serde_json::from_value(serde_json::json!({
        "kind": "ask_provider_configure",
        "provider": "anthropic",
        "model": "claude-opus-5",
        "api_key_env": null,
        "title": "Anthropic (work)",
        "executable": null,
    }))
    .unwrap();
    match configure {
        RequestBody::AskProviderConfigure {
            provider,
            title,
            model,
            api_key_env,
            executable,
        } => {
            assert_eq!(provider, "anthropic");
            // A string sets, `null` clears…
            assert_eq!(model, Some(Some("claude-opus-5".to_string())));
            assert_eq!(title, Some(Some("Anthropic (work)".to_string())));
            assert_eq!(api_key_env, Some(None));
            assert_eq!(executable, Some(None));
        }
        other => panic!("unexpected {other:?}"),
    }
    // …and an absent key means "leave it unchanged".
    let partial: RequestBody = serde_json::from_value(serde_json::json!({
        "kind": "ask_provider_configure",
        "provider": "openai",
        "model": "gpt-5-mini",
    }))
    .unwrap();
    assert!(matches!(
        partial,
        RequestBody::AskProviderConfigure {
            model: Some(Some(_)),
            title: None,
            api_key_env: None,
            executable: None,
            ..
        }
    ));

    // `add` carries the engine and whatever settings came with it…
    let add: RequestBody = serde_json::from_value(serde_json::json!({
        "kind": "ask_provider_add",
        "id": "anthropic-work",
        "engine": "anthropic",
        "title": "Anthropic (work)",
        "api_key_env": "WORK_ANTHROPIC_KEY",
    }))
    .unwrap();
    match add {
        RequestBody::AskProviderAdd {
            id,
            engine,
            title,
            model,
            api_key_env,
            executable,
        } => {
            assert_eq!(id, "anthropic-work");
            assert_eq!(engine, "anthropic");
            assert_eq!(title.as_deref(), Some("Anthropic (work)"));
            assert_eq!(model, None);
            assert_eq!(api_key_env.as_deref(), Some("WORK_ANTHROPIC_KEY"));
            assert_eq!(executable, None);
        }
        other => panic!("unexpected {other:?}"),
    }
    // …with only the id and engine required.
    let minimal: RequestBody = serde_json::from_value(serde_json::json!({
        "kind": "ask_provider_add",
        "id": "personal",
        "engine": "openai",
    }))
    .unwrap();
    assert!(matches!(
        minimal,
        RequestBody::AskProviderAdd {
            title: None,
            model: None,
            api_key_env: None,
            executable: None,
            ..
        }
    ));

    let remove: RequestBody = serde_json::from_value(serde_json::json!({
        "kind": "ask_provider_remove",
        "id": "anthropic-work",
    }))
    .unwrap();
    match remove {
        RequestBody::AskProviderRemove { id } => assert_eq!(id, "anthropic-work"),
        other => panic!("unexpected {other:?}"),
    }

    let default: RequestBody = serde_json::from_value(serde_json::json!({
        "kind": "ask_provider_default",
        "provider": "codex",
    }))
    .unwrap();
    match default {
        RequestBody::AskProviderDefault { provider } => assert_eq!(provider, "codex"),
        other => panic!("unexpected {other:?}"),
    }

    let compose: RequestBody = serde_json::from_value(serde_json::json!({
        "kind": "work_compose",
        "description": "implementer in claude, reviewer in codex after it",
        "agent": "claude",
        "current": {
            "name": "pair", "description": null, "layout": null, "prompt": null,
            "agents": [{"alias": "impl", "program": "claude", "role": null, "task": null,
                        "prompt": null, "direction": null, "after": []}],
        },
        "credential": {"agent": "claude", "api_key": "sk-one-turn"},
    }))
    .unwrap();
    match compose {
        RequestBody::WorkCompose {
            description,
            agent,
            current,
            credential,
        } => {
            assert_eq!(
                description,
                "implementer in claude, reviewer in codex after it"
            );
            assert_eq!(agent.as_deref(), Some("claude"));
            let current = current.unwrap();
            assert_eq!(current.name.as_deref(), Some("pair"));
            assert_eq!(current.agents[0].alias, "impl");
            let credential = credential.unwrap();
            assert_eq!(credential.agent, "claude");
            assert_eq!(credential.api_key, "sk-one-turn");
        }
        other => panic!("unexpected {other:?}"),
    }
    // Every optional field really is optional.
    let minimal: RequestBody = serde_json::from_value(serde_json::json!({
        "kind": "work_compose",
        "description": "solo claude",
    }))
    .unwrap();
    assert!(matches!(
        minimal,
        RequestBody::WorkCompose {
            agent: None,
            current: None,
            credential: None,
            ..
        }
    ));
}

#[test]
fn provider_and_compose_responses_serialize_with_their_documented_fields() {
    let response = Response::with_work_compose(WorkComposeOutput {
        pipeline: crate::work_pipeline_spec::PipelineSpec {
            name: Some("pair".into()),
            ..Default::default()
        },
        notes: "two agents".into(),
        raw: "raw".into(),
    });
    let value = serde_json::to_value(&response).unwrap();
    assert_eq!(value["work_compose"]["pipeline"]["name"], "pair");
    assert_eq!(value["work_compose"]["notes"], "two agents");
    assert_eq!(value["work_compose"]["raw"], "raw");
    let response = Response::with_ask_providers(crate::ask::provider_infos(
        &std::collections::BTreeMap::new(),
        "claude",
        |_| None,
    ));
    let value = serde_json::to_value(&response).unwrap();
    assert_eq!(value["ask_providers"][0]["id"], "claude");
    assert_eq!(value["ask_providers"][0]["kind"], "cli");
    assert_eq!(value["ask_providers"][0]["engine"], "claude");
    assert_eq!(value["ask_providers"][0]["builtin"], true);
    assert_eq!(value["ask_providers"][0]["configured"], false);
    assert_eq!(value["ask_providers"][3]["kind"], "api");
    assert!(value["ask_providers"][3]["credential_present"].is_boolean());
}

#[tokio::test]
async fn automation_set_enabled_without_a_name_flips_the_engine() {
    let dir = tempdir().unwrap();
    let sock = dir.path().join("tend-automation-master.sock");
    let config_path = dir.path().join("config.toml");
    std::fs::write(&config_path, "[automation]\nenabled = true\n").unwrap();
    let automation = crate::automation::AutomationStore::new(
        crate::automation::AutomationConfig::default(),
        Some(config_path.clone()),
        crate::automation::AutomationLedger::in_memory(),
    );
    let server = Server::new(sock.clone(), Store::shared()).with_automation(automation);
    let (tx, rx) = broadcast::channel(1);
    let handle = tokio::spawn(async move { server.run(rx).await.unwrap() });
    wait_for_socket(&sock).await;
    let client = Client::new(sock);

    client
        .automation_set_enabled_target(None, false)
        .await
        .unwrap();

    let text = std::fs::read_to_string(&config_path).unwrap();
    assert!(text.contains("enabled = false"), "{text}");

    // A named target still means that one rule, and an unknown name is
    // refused rather than silently treated as the engine.
    let error = client
        .automation_set_enabled("no-such-rule", false)
        .await
        .unwrap_err()
        .to_string();
    assert!(error.contains("no automation rule"), "{error}");

    tx.send(()).unwrap();
    handle.await.unwrap();
}

#[tokio::test]
async fn automation_judge_test_rejects_ambiguous_panes_before_charging() {
    let store = Store::shared();
    add_collaboration_agent(&store, "%42", "first", AgentKind::ClaudeCode).await;
    add_collaboration_agent(&store, "%42", "second", AgentKind::Codex).await;
    let (backend, sends) = RecordingBackend::new(HostKind::Tmux, true);
    let automation = AutomationStore::in_memory(crate::automation::AutomationConfig::default());
    let ask = AskStore::in_memory(crate::ask::AskOptions::default());
    let rule = serde_json::from_value(serde_json::json!({
        "name":"judge", "on":"waiting_input", "action":"notify", "message":"ready",
        "ask_condition":{"prompt":"Ready?", "provider":"openai"}
    }))
    .unwrap();
    let error = automation_judge_test(
        &rule,
        "%42",
        &store,
        &[backend as SharedBackend],
        &automation,
        &ask,
    )
    .await
    .unwrap_err();
    assert!(error.to_lowercase().contains("ambiguous"));
    assert!(sends.lock().unwrap().is_empty());
    assert!(automation.ledger().all().await.is_empty());
}

#[tokio::test]
async fn automation_judge_test_is_action_free_and_bounded() {
    let directory = tempdir().unwrap();
    let socket = directory.path().join("judge.sock");
    let store = Store::shared();
    add_collaboration_agent(&store, "%42", "session", AgentKind::ClaudeCode).await;
    let (backend, sends) = RecordingBackend::new(HostKind::Tmux, true);
    let automation = AutomationStore::in_memory(crate::automation::AutomationConfig::default());
    let ask = AskStore::in_memory(crate::ask::AskOptions {
        enabled: false,
        ..Default::default()
    });
    let server = Server::new(socket.clone(), store)
        .with_backends(vec![backend as SharedBackend])
        .with_automation(automation.clone())
        .with_ask(ask.clone());
    let (shutdown, receiver) = broadcast::channel(1);
    let task = tokio::spawn(async move { server.run(receiver).await.unwrap() });
    wait_for_socket(&socket).await;
    let client = Client::new(socket);
    let request = serde_json::json!({
        "protocol": PROTOCOL_VERSION, "kind":"automation_judge_test", "pane":"%42",
        "rule": {"name":"judge", "on":"waiting_input", "action":"send_prompt", "text":"continue",
            "ask_condition":{"prompt":"Ready?", "provider":"openai", "observe_only":false}}
    });
    let result = client.call(&request).await.unwrap();
    assert_eq!(result["ok"], true);
    assert_eq!(result["automation_judgment"]["decision"], "unknown");
    assert_eq!(result["automation_judgment"]["reason"], "ask is disabled");
    assert!(sends.lock().unwrap().is_empty());
    assert!(ask.list().await.is_empty());
    assert_eq!(client.call(&request).await.unwrap()["ok"], false);
    assert_eq!(automation.ledger().all().await.len(), 2);
    shutdown.send(()).unwrap();
    task.await.unwrap();
}

#[tokio::test]
async fn orchestration_settings_ipc_roundtrips_and_rejects_stale_writes() {
    let directory = tempdir().unwrap();
    let socket = directory.path().join("orchestration.sock");
    let path = directory.path().join("config.toml");
    std::fs::write(&path, "# existing\n").unwrap();
    let server = Server::new(socket.clone(), Store::shared()).with_config_path(Some(path));
    let (shutdown, receiver) = broadcast::channel(1);
    let task = tokio::spawn(async move { server.run(receiver).await.unwrap() });
    wait_for_socket(&socket).await;
    let client = Client::new(socket);
    let read = client
        .call(&serde_json::json!({"kind":"config_orchestration_read"}))
        .await
        .unwrap();
    assert_eq!(read["orchestration"]["enabled"], false);
    let mut settings = read["orchestration"].clone();
    settings["enabled"] = serde_json::json!(true);
    let request = serde_json::json!({"kind":"config_orchestration_write", "expected_text":"# existing\n", "settings":settings});
    let saved = client.call(&request).await.unwrap();
    assert_eq!(saved["orchestration"]["enabled"], true);
    assert!(saved["config"]["text"]
        .as_str()
        .unwrap()
        .starts_with("# existing\n"));
    let stale = client.call(&request).await.unwrap();
    assert_eq!(stale["ok"], false);
    assert_eq!(stale["config"], saved["config"]);
    assert!(CAPABILITIES.contains(&"config_orchestration_v1"));
    shutdown.send(()).unwrap();
    task.await.unwrap();
}

#[tokio::test]
async fn config_launch_requests_roundtrip_and_reject_stale_writes() {
    let directory = tempdir().unwrap();
    let socket = directory.path().join("launch.sock");
    let path = directory.path().join("config.toml");
    let initial = "# preserve\n[agent.codex]\noptions = ['--search']\n";
    std::fs::write(&path, initial).unwrap();
    let server = Server::new(socket.clone(), Store::shared()).with_config_path(Some(path.clone()));
    let (shutdown, receiver) = broadcast::channel(1);
    let task = tokio::spawn(async move { server.run(receiver).await.unwrap() });
    wait_for_socket(&socket).await;
    let client = Client::new(socket);
    let read = client
        .call(&serde_json::json!({"protocol": PROTOCOL_VERSION, "kind": "config_launch_read"}))
        .await
        .unwrap();
    assert_eq!(read["config"]["text"], initial);
    assert!(read["launch"]["providers"]
        .as_array()
        .unwrap()
        .iter()
        .any(|provider| provider["program"] == "codex"
            && provider["options"] == serde_json::json!(["--search"])));
    let request = serde_json::json!({
        "protocol": PROTOCOL_VERSION, "kind": "config_launch_write", "expected_text": initial,
        "edits": [{"target": "provider", "program": "codex", "options": []}],
    });
    let written = client.call(&request).await.unwrap();
    assert!(written["config"]["text"]
        .as_str()
        .unwrap()
        .contains("# preserve"));
    // The write names the process that served it (`daemon_boot_id_v1`).
    assert_eq!(read["boot_id"], daemon_boot_id());
    assert_eq!(written["boot_id"], daemon_boot_id());
    let text = written["config"]["text"].clone();
    let raw = client
        .call(&serde_json::json!({
            "protocol": PROTOCOL_VERSION, "kind": "config_write",
            "text": text, "expected_text": text,
        }))
        .await
        .unwrap();
    assert_eq!(raw["ok"], true);
    assert_eq!(raw["boot_id"], daemon_boot_id());
    let stale = client.call(&request).await.unwrap();
    assert_eq!(stale["ok"], false);
    assert!(stale["error"].as_str().unwrap().contains("changed"));
    assert_eq!(stale["config"]["text"], written["config"]["text"]);
    shutdown.send(()).unwrap();
    task.await.unwrap();
}

#[test]
fn automation_judge_wire_contract_is_additive_and_strict() {
    let request: RequestBody = serde_json::from_value(serde_json::json!({
        "kind": "automation_judge_test", "pane": "%1", "rule": {
            "name": "judge", "on": "waiting_input", "action": "notify", "message": "Ready",
            "ask_condition": {"prompt":"Ready?", "provider":"openai"}
        }
    }))
    .unwrap();
    assert!(matches!(request, RequestBody::AutomationJudgeTest { pane, .. } if pane == "%1"));
    assert!(CAPABILITIES.contains(&"automation_ask_v1"));
    assert!(CAPABILITIES.contains(&"config_launch_v1"));
}

#[tokio::test]
async fn config_read_and_write_serve_the_daemons_config_file() {
    let dir = tempdir().unwrap();
    let sock = dir.path().join("tend-config.sock");
    let config_path = dir.path().join("config.toml");
    std::fs::write(&config_path, "[ask]\nenabled = true\n").unwrap();
    let server =
        Server::new(sock.clone(), Store::shared()).with_config_path(Some(config_path.clone()));
    let (tx, rx) = broadcast::channel(1);
    let handle = tokio::spawn(async move { server.run(rx).await.unwrap() });
    wait_for_socket(&sock).await;
    let client = Client::new(sock);

    let document = client.config_read().await.unwrap();
    assert!(document.exists);
    assert_eq!(document.text, "[ask]\nenabled = true\n");
    assert_eq!(document.path, config_path);

    let written = client
        .config_write("[ask]\nenabled = false\n", Some(&document.text))
        .await
        .unwrap();
    assert_eq!(written.text, "[ask]\nenabled = false\n");
    assert_eq!(
        std::fs::read_to_string(&config_path).unwrap(),
        "[ask]\nenabled = false\n"
    );

    // A document that would not load is refused, and the file it would
    // have replaced is untouched.
    let error = client
        .config_write("[ask]\nnot_a_key = 1\n", None)
        .await
        .unwrap_err()
        .to_string();
    assert!(error.contains("not written"), "{error}");
    assert_eq!(
        std::fs::read_to_string(&config_path).unwrap(),
        "[ask]\nenabled = false\n"
    );

    // A stale editor is refused rather than allowed to clobber.
    let stale = client
        .config_write("[ui]\n", Some("[ask]\nenabled = true\n"))
        .await
        .unwrap_err()
        .to_string();
    assert!(stale.contains("changed on disk"), "{stale}");

    tx.send(()).unwrap();
    handle.await.unwrap();
}

#[tokio::test]
async fn config_requests_refuse_a_daemon_without_a_config_path() {
    let dir = tempdir().unwrap();
    let sock = dir.path().join("tend-config-none.sock");
    let server = Server::new(sock.clone(), Store::shared());
    let (tx, rx) = broadcast::channel(1);
    let handle = tokio::spawn(async move { server.run(rx).await.unwrap() });
    wait_for_socket(&sock).await;
    let client = Client::new(sock);

    let error = client.config_read().await.unwrap_err().to_string();
    assert!(error.contains("no config file path"), "{error}");

    tx.send(()).unwrap();
    handle.await.unwrap();
}

#[tokio::test]
async fn ask_providers_lists_every_provider_and_follows_the_selection() {
    let dir = tempdir().unwrap();
    let sock = dir.path().join("tend-ask-providers.sock");
    let server = Server::new(sock.clone(), Store::shared());
    let (tx, rx) = broadcast::channel(1);
    let handle = tokio::spawn(async move { server.run(rx).await.unwrap() });
    wait_for_socket(&sock).await;

    let client = Client::new(sock);
    let providers = client.ask_providers().await.unwrap();
    let ids: Vec<&str> = providers.iter().map(|info| info.id.as_str()).collect();
    assert_eq!(ids, crate::ask::supported_agents());
    let provider = |id| providers.iter().find(|info| info.id == id).unwrap();
    assert!(provider("claude").selected);
    assert_eq!(
        provider("anthropic").model.as_deref(),
        Some("claude-sonnet-5")
    );
    assert_eq!(provider("openai").model.as_deref(), Some("gpt-5"));
    let agy = provider("agy");
    assert_eq!(agy.engine, "agy");
    assert_eq!(agy.executable.as_deref(), Some("agy"));
    assert!(agy.credential_env.is_empty());
    assert!(!agy.credential_required);
    assert_eq!(client.ask_agent(Some("agy")).await.unwrap(), "agy");

    assert_eq!(client.ask_agent(Some("openai")).await.unwrap(), "openai");
    let providers = client.ask_providers().await.unwrap();
    let selected: Vec<&str> = providers
        .iter()
        .filter(|info| info.selected)
        .map(|info| info.id.as_str())
        .collect();
    assert_eq!(selected, ["openai"]);

    tx.send(()).unwrap();
    handle.await.unwrap();
}

#[tokio::test]
async fn ask_provider_configure_writes_config_and_answers_with_the_list() {
    let dir = tempdir().unwrap();
    let sock = dir.path().join("tend-ask-configure.sock");
    let config_path = dir.path().join("config.toml");
    std::fs::write(&config_path, "[watch]\nspinner = false\n").unwrap();
    let ask = crate::ask::AskStore::in_memory(crate::ask::AskOptions {
        config_path: Some(config_path.clone()),
        ..crate::ask::AskOptions::default()
    });
    let server = Server::new(sock.clone(), Store::shared()).with_ask(ask);
    let (tx, rx) = broadcast::channel(1);
    let handle = tokio::spawn(async move { server.run(rx).await.unwrap() });
    wait_for_socket(&sock).await;

    let resp = raw_call(
        &sock,
        &serde_json::json!({
            "protocol": PROTOCOL_VERSION,
            "kind": "ask_provider_configure",
            "provider": "anthropic",
            "model": "claude-opus-5",
            "api_key_env": "WORK_ANTHROPIC_KEY",
        }),
    )
    .await;
    assert_eq!(resp["ok"], true, "{resp}");
    // A configured id leads the list; the untouched built-ins follow.
    let anthropic = &resp["ask_providers"][0];
    assert_eq!(anthropic["id"], "anthropic");
    assert_eq!(anthropic["engine"], "anthropic");
    assert_eq!(anthropic["builtin"], true);
    assert_eq!(
        anthropic["configured"], true,
        "the write gave the built-in a table"
    );
    assert_eq!(anthropic["model"], "claude-opus-5");
    let text = std::fs::read_to_string(&config_path).unwrap();
    assert!(text.starts_with("[watch]\nspinner = false\n"), "{text}");
    assert!(text.contains("[ask.providers.anthropic]"), "{text}");
    assert!(
        text.contains("api_key_env = \"WORK_ANTHROPIC_KEY\""),
        "{text}"
    );

    // Sending only `model` leaves `api_key_env` as it was.
    let client = Client::new(sock.clone());
    let providers = client
        .ask_provider_configure(
            "anthropic",
            &AskProviderEdit {
                model: Some(None),
                ..AskProviderEdit::default()
            },
        )
        .await
        .unwrap();
    let anthropic = providers
        .iter()
        .find(|provider| provider.id == "anthropic")
        .unwrap();
    assert_eq!(anthropic.model.as_deref(), Some("claude-sonnet-5"));
    let text = std::fs::read_to_string(&config_path).unwrap();
    assert!(!text.contains("model ="), "{text}");
    assert!(
        text.contains("api_key_env = \"WORK_ANTHROPIC_KEY\""),
        "{text}"
    );
    // An empty edit is a no-op that still answers with the list.
    let providers = client
        .ask_provider_configure("anthropic", &AskProviderEdit::default())
        .await
        .unwrap();
    assert_eq!(providers.len(), crate::ask::supported_agents().len());
    assert_eq!(std::fs::read_to_string(&config_path).unwrap(), text);
    // `null` clears the last key and the table goes with it.
    client
        .ask_provider_configure(
            "anthropic",
            &AskProviderEdit {
                api_key_env: Some(None),
                ..AskProviderEdit::default()
            },
        )
        .await
        .unwrap();
    assert!(!std::fs::read_to_string(&config_path)
        .unwrap()
        .contains("providers"));

    let refused = client
        .ask_provider_configure(
            "bard",
            &AskProviderEdit {
                model: Some(Some("x".into())),
                ..AskProviderEdit::default()
            },
        )
        .await
        .unwrap_err()
        .to_string();
    assert!(refused.contains("is not configured"), "{refused}");

    tx.send(()).unwrap();
    handle.await.unwrap();
}

#[allow(clippy::too_many_lines)] // one add/refuse/remove lifecycle, in order
#[tokio::test]
async fn ask_provider_add_and_remove_compose_the_list_over_the_wire() {
    let dir = tempdir().unwrap();
    let sock = dir.path().join("tend-ask-compose.sock");
    let config_path = dir.path().join("config.toml");
    std::fs::write(&config_path, "[ask]\nenabled = true\n").unwrap();
    let ask = crate::ask::AskStore::in_memory(crate::ask::AskOptions {
        config_path: Some(config_path.clone()),
        ..crate::ask::AskOptions::default()
    });
    let server = Server::new(sock.clone(), Store::shared()).with_ask(ask);
    let (tx, rx) = broadcast::channel(1);
    let handle = tokio::spawn(async move { server.run(rx).await.unwrap() });
    wait_for_socket(&sock).await;
    let client = Client::new(sock.clone());

    // Two instances of one engine, each with its own key variable.
    for (id, env) in [
        ("anthropic-work", "WORK_ANTHROPIC_KEY"),
        ("anthropic-personal", "HOME_ANTHROPIC_KEY"),
    ] {
        let providers = client
            .ask_provider_add(&crate::ask::AskProviderAdd {
                id: id.into(),
                engine: "anthropic".into(),
                api_key_env: Some(env.into()),
                ..crate::ask::AskProviderAdd::default()
            })
            .await
            .unwrap();
        let added = providers.iter().find(|info| info.id == id).unwrap();
        assert_eq!(added.engine, "anthropic");
        assert_eq!(added.kind, crate::ask::AskProviderKind::Api);
        assert!(!added.builtin && added.configured);
    }
    let providers = client.ask_providers().await.unwrap();
    let ids: Vec<&str> = providers.iter().map(|info| info.id.as_str()).collect();
    let expected = [
        &["anthropic-personal", "anthropic-work"][..],
        crate::ask::supported_agents(),
    ]
    .concat();
    assert_eq!(
        ids, expected,
        "composed instances lead, then the built-ins they do not cover"
    );
    // And they are selectable by their own ids.
    assert_eq!(
        client.ask_agent(Some("anthropic-work")).await.unwrap(),
        "anthropic-work"
    );

    // The refusals all come back as daemon errors, not silent no-ops.
    for (id, engine, expected) in [
        ("anthropic-work", "anthropic", "already exists"),
        ("has a space", "anthropic", "TOML bare key"),
        ("mine", "bard", "is not supported"),
        ("claude", "codex", "built-in provider"),
    ] {
        let error = client
            .ask_provider_add(&crate::ask::AskProviderAdd {
                id: id.into(),
                engine: engine.into(),
                ..crate::ask::AskProviderAdd::default()
            })
            .await
            .unwrap_err()
            .to_string();
        assert!(error.contains(expected), "{id}/{engine}: {error}");
    }

    // Removing the selected instance hands the selection to the first
    // provider that is left.
    let providers = client.ask_provider_remove("anthropic-work").await.unwrap();
    assert!(!providers.iter().any(|info| info.id == "anthropic-work"));
    assert_eq!(
        providers
            .iter()
            .find(|info| info.selected)
            .map(|info| info.id.as_str()),
        Some("anthropic-personal")
    );
    // A built-in with no config entry has nothing to remove — which is
    // exactly what `configured` tells a client before it offers to.
    assert!(providers
        .iter()
        .filter(|info| info.builtin)
        .all(|info| !info.configured));
    let error = client
        .ask_provider_remove("openai")
        .await
        .unwrap_err()
        .to_string();
    assert!(error.contains("nothing to remove"), "{error}");

    client
        .ask_provider_remove("anthropic-personal")
        .await
        .unwrap();
    let text = std::fs::read_to_string(&config_path).unwrap();
    assert!(!text.contains("providers"), "{text}");
    assert!(text.contains("enabled = true"), "{text}");

    tx.send(()).unwrap();
    handle.await.unwrap();
}

#[tokio::test]
async fn system_ask_cleanup_is_an_operator_action_and_reports_before_it_closes() {
    use crate::collaboration::{CollaborationOptions, CollaborationStore};
    let dir = tempdir().unwrap();
    let sock = dir.path().join("tend-cleanup.sock");
    let mailbox = CollaborationStore::in_memory(CollaborationOptions::default());
    let server = Server::new(sock.clone(), Store::shared()).with_collaboration(mailbox);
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
        .any(|c| c == crate::collaboration::system_asks::SYSTEM_ASK_CLEANUP_CAPABILITY));
    let report = client.system_ask_cleanup(false).await.unwrap();
    assert!(report.dry_run && report.closed.is_empty(), "{report:?}");
    // Without `apply` on the wire, nothing is written.
    let default = raw_call(
        &sock,
        &serde_json::json!({"protocol": crate::ipc::PROTOCOL_VERSION, "kind": "system_ask_cleanup",
               "origin": {"pane": "", "console": true}}),
    )
    .await;
    assert_eq!(default["system_ask_cleanup"]["dry_run"], true, "{default}");
    // An agent's origin cannot close the operator's items.
    let refused = raw_call(
        &sock,
        &serde_json::json!({"protocol": crate::ipc::PROTOCOL_VERSION, "kind": "system_ask_cleanup",
            "apply": true, "origin": {"pane": "%1", "socket": "default", "console": false}}),
    )
    .await;
    assert_eq!(refused["ok"], false, "{refused}");
    assert!(
        refused["error"]
            .as_str()
            .unwrap()
            .contains("operator-console"),
        "{refused}"
    );
    assert!(refused.get("system_ask_cleanup").is_none(), "{refused}");
    tx.send(()).unwrap();
    handle.await.unwrap();
}

#[tokio::test]
async fn human_requests_in_the_decision_queue_are_an_operator_read() {
    use crate::collaboration::{
        CollaborationOptions, CollaborationStore, HumanAction, NewRequest, Participant, RequestKind,
    };
    let dir = tempdir().unwrap();
    let sock = dir.path().join("tend-queue.sock");
    let mailbox = CollaborationStore::in_memory(CollaborationOptions::default());
    let sender: Participant = serde_json::from_value(serde_json::json!({
        "agent_kind":"codex", "agent_session_id":"a", "pane":"%1",
        "room":{"host":"tmux","socket":"default","window_id":"@1"},
        "state":"idle", "launch_purpose":"worker"
    }))
    .unwrap();
    let console = Participant::console(sender.room.clone());
    mailbox
        .create(
            sender,
            console,
            NewRequest {
                body: "Merge?".into(),
                kind: RequestKind::Question,
                human_action: Some(HumanAction::Choice),
                ..NewRequest::default()
            },
        )
        .await
        .unwrap();
    let server = Server::new(sock.clone(), Store::shared()).with_collaboration(mailbox);
    let (tx, rx) = broadcast::channel(1);
    let handle = tokio::spawn(async move { server.run(rx).await.unwrap() });
    wait_for_socket(&sock).await;
    let client = Client::new(sock);

    let operator = client
        .decision_queue(&crate::decision_queue::operator_origin(), 10)
        .await
        .unwrap();
    assert!(
        matches!(&operator.items[..], [crate::decision_queue::PendingItem::HumanRequest(h)] if h.body == "Merge?"),
        "{operator:?}"
    );
    // An agent's origin, even one in the same room, does not read them.
    let agent = crate::collaboration::CollaborationOrigin {
        pane: "%1".into(),
        socket: Some("default".into()),
        ..crate::decision_queue::operator_origin()
    };
    let agent = crate::collaboration::CollaborationOrigin {
        console: false,
        ..agent
    };
    let refused = client.decision_queue(&agent, 10).await.unwrap();
    assert!(refused.items.is_empty(), "{refused:?}");
    assert_eq!(refused.unavailable.len(), 1, "{refused:?}");
    let history = client.decision_history(&agent, 10).await.unwrap();
    assert_eq!(history.unavailable.len(), 1, "{history:?}");
    tx.send(()).unwrap();
    handle.await.unwrap();
}

/// A controller polling the decision queue leaves one audit line per read
/// shape and window, not one per read, under its own operation names.
#[tokio::test]
async fn console_decision_polls_are_coalesced_in_the_audit() {
    use crate::collaboration::{CollaborationOptions, CollaborationStore};
    use crate::collaboration_audit::CollaborationAuditOperation;
    let dir = tempdir().unwrap();
    let sock = dir.path().join("tend-queue-audit.sock");
    let mailbox = CollaborationStore::in_memory(CollaborationOptions::default());
    let audit = CollaborationAuditLog::in_memory();
    let server = Server::new(sock.clone(), Store::shared())
        .with_collaboration(mailbox)
        .with_collaboration_audit(audit.clone());
    let (tx, rx) = broadcast::channel(1);
    let handle = tokio::spawn(async move { server.run(rx).await.unwrap() });
    wait_for_socket(&sock).await;
    let client = Client::new(sock);
    let operator = crate::decision_queue::operator_origin();

    for _ in 0..3 {
        client.decision_queue(&operator, 100).await.unwrap();
        client.decision_queue(&operator, 500).await.unwrap();
    }
    client.decision_history(&operator, 100).await.unwrap();
    // Every read is still inside its window: nothing written yet.
    assert!(
        audit.entries().await.is_empty(),
        "{:?}",
        audit.entries().await
    );

    audit.flush().await;
    let entries = audit.entries().await;
    assert_eq!(entries.len(), 3, "{entries:?}");
    let line = |operation, limit| {
        entries
            .iter()
            .find(|entry| entry.operation == operation && entry.query_limit == Some(limit))
            .unwrap_or_else(|| panic!("{operation:?} {limit} in {entries:?}"))
    };
    for limit in [100, 500] {
        let polled = line(CollaborationAuditOperation::DecisionQueue, limit);
        assert_eq!(polled.coalesced_reads, Some(3), "{polled:?}");
        assert!(polled.ok && polled.represented_origin.console);
        let total = polled.response_bytes.unwrap();
        let max = polled.max_response_bytes.unwrap();
        assert!(max > 0 && total > max && total <= 3 * max, "{polled:?}");
        assert!(polled.first_at.unwrap() <= polled.at);
    }
    let history = line(CollaborationAuditOperation::DecisionHistory, 100);
    assert_eq!(history.coalesced_reads, None, "one read stays a plain line");
    assert!(history.response_bytes.unwrap() > 0);
    tx.send(()).unwrap();
    handle.await.unwrap();
}

/// The history with tend's own closures is opt-in end to end: a default
/// read is exactly what a reader that knows only reviews and answers
/// decodes, and `include_closures` adds the closure.
#[tokio::test]
#[allow(clippy::too_many_lines)] // one daemon fixture: seed, default read, old decode, opt-in read
async fn decision_history_lists_tends_closures_only_when_asked() {
    /// A history reader from before closures: reviews and answers only.
    #[derive(serde::Deserialize)]
    #[serde(tag = "kind", rename_all = "snake_case")]
    #[allow(dead_code)]
    enum OldDecided {
        Review(serde_json::Value),
        HumanAnswer(serde_json::Value),
    }
    #[derive(serde::Deserialize)]
    #[allow(dead_code)]
    struct OldHistory {
        items: Vec<OldDecided>,
    }
    use crate::collaboration::system_asks::{
        SystemAskCloseReason, SystemAskCloser, SystemAskClosure, SystemAskState,
    };
    use crate::collaboration::{
        CollaborationOptions, CollaborationStore, HumanAction, NewRequest, Participant,
        RequestKind, RequestStatus,
    };
    let dir = tempdir().unwrap();
    let sock = dir.path().join("tend-closures.sock");
    let sock_path = sock.clone();
    let mailbox = CollaborationStore::in_memory(CollaborationOptions::default());
    let sender: Participant = serde_json::from_value(serde_json::json!({
        "agent_kind":"codex", "agent_session_id":"a", "pane":"%1",
        "room":{"host":"tmux","socket":"default","window_id":"@1"},
        "state":"idle", "launch_purpose":"worker"
    }))
    .unwrap();
    let console = Participant::console(sender.room.clone());
    let question = mailbox
        .create(
            sender.clone(),
            console.clone(),
            NewRequest {
                body: "Merge?".into(),
                kind: RequestKind::Question,
                human_action: Some(HumanAction::Choice),
                ..NewRequest::default()
            },
        )
        .await
        .unwrap();
    mailbox
        .reply(
            &console,
            &question.id,
            RequestStatus::Completed,
            "merge".into(),
            vec![],
        )
        .await
        .unwrap();
    // A reply wake tend opened and later closed: the shape the daemon's own
    // construction has (`system_ask_kind`), closed by its scheduled pass.
    let mut closed = question.clone();
    closed.id = "req_wake_closed".into();
    closed.parent_request_id = Some(question.id.clone());
    closed.from.agent_session_id = "tend:reply-wake".into();
    closed.from.pane = "tend-reply-wake".into();
    closed.from.agent_kind = crate::AgentKind::Task;
    closed.human_action = Some(HumanAction::Information);
    closed.provenance = None;
    closed.reply = None;
    closed.status = RequestStatus::Cancelled;
    closed.system_ask = Some(SystemAskState {
        subject_session: "a".into(),
        covers: Vec::new(),
        start: None,
        external: false,
        closed: Some(SystemAskClosure {
            reason: SystemAskCloseReason::Stale,
            at: time::OffsetDateTime::now_utc(),
            by: SystemAskCloser::Daemon,
            into: None,
            subject_gone: None,
        }),
    });
    mailbox.put_rows_for_test(&[closed]).await;
    let server = Server::new(sock.clone(), Store::shared()).with_collaboration(mailbox);
    let (tx, rx) = broadcast::channel(1);
    let handle = tokio::spawn(async move { server.run(rx).await.unwrap() });
    wait_for_socket(&sock).await;
    let client = Client::new(sock);
    assert!(client
        .hello(Duration::from_secs(3))
        .await
        .unwrap()
        .capabilities
        .iter()
        .any(|c| c == crate::decision_queue::DECISION_HISTORY_CLOSURES_CAPABILITY));

    // The default read, as an older client sends it (no flag at all).
    let raw = {
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt};
        let line = format!(
            "{}\n",
            serde_json::json!({
                "protocol": PROTOCOL_VERSION,
                "kind": "decision_history",
                "limit": 10,
                "origin": crate::decision_queue::operator_origin(),
            })
        );
        let mut stream = crate::transport::Stream::connect(&sock_path).await.unwrap();
        stream.write_all(line.as_bytes()).await.unwrap();
        let mut reader = tokio::io::BufReader::new(stream);
        let mut response = String::new();
        reader.read_line(&mut response).await.unwrap();
        serde_json::from_str::<serde_json::Value>(&response).unwrap()
    };
    assert_eq!(raw["ok"], true, "{raw}");
    let items = raw["decision_history"]["items"].as_array().unwrap();
    assert_eq!(items.len(), 1, "{raw}");
    assert_eq!(items[0]["kind"], "human_answer");
    assert!(!raw.to_string().contains("closed_by_tend"));
    // A reader that knows only the two older kinds decodes it.
    serde_json::from_value::<OldHistory>(raw["decision_history"].clone())
        .expect("an older reader decodes the default history");

    let with = client
        .decision_history_with(&crate::decision_queue::operator_origin(), 10, true)
        .await
        .unwrap();
    assert_eq!(with.items.len(), 2, "{with:?}");
    assert!(with.items.iter().any(|item| matches!(
        item,
        crate::decision_queue::DecidedItem::ClosedByTend(entry)
            if entry.request.request_id == "req_wake_closed"
                && entry.reason == SystemAskCloseReason::Stale
                && entry.closed_by == SystemAskCloser::Daemon
    )));
    assert!(with
        .items
        .iter()
        .any(|item| matches!(item, crate::decision_queue::DecidedItem::HumanAnswer(_))));
    tx.send(()).unwrap();
    handle.await.unwrap();
}

#[tokio::test]
#[allow(clippy::too_many_lines)] // one daemon fixture covers create, queue, dispose and history
async fn review_items_round_trip_over_ipc() {
    use crate::review::{ActorKind, DispositionKind, NewReview, ReviewActor, ReviewTarget};
    let dir = tempdir().unwrap();
    let sock = dir.path().join("tend-review.sock");
    let reviews = crate::review::ReviewStore::open(&dir.path().join("reviews.sqlite3")).unwrap();
    let server = Server::new(sock.clone(), Store::shared()).with_reviews(reviews);
    let (tx, rx) = broadcast::channel(1);
    let handle = tokio::spawn(async move { server.run(rx).await.unwrap() });
    wait_for_socket(&sock).await;
    let client = Client::new(sock);

    let hello = client.hello(Duration::from_secs(3)).await.unwrap();
    assert!(hello
        .capabilities
        .iter()
        .any(|c| c == crate::review::REVIEW_CAPABILITY));
    let empty = client
        .review_summary_with_timeout(Duration::from_secs(3))
        .await
        .unwrap();
    assert_eq!(empty.open, 0);

    let new = NewReview {
        target: ReviewTarget::Work {
            workspace: "tend".into(),
            work: "review".into(),
            alias: Some("impl".into()),
            pipeline_generation: Some(3),
        },
        summary: "check the store migration".into(),
        anchor: Some("commit:abc".into()),
        idempotency_key: Some("tend/review/impl/3/1".into()),
        requested_by: ReviewActor {
            kind: ActorKind::Agent,
            label: Some("impl".into()),
        },
        decision: Some(crate::decision::Decision {
            deadline: None,
            needed: Some("merge or hold?".into()),
            options: vec!["merge".into(), "hold".into()],
            recommendation: Some("merge".into()),
            evidence: vec![crate::decision::Evidence::Commit {
                sha: "abc123".into(),
                repo: None,
            }],
        }),
    };
    let item = client.review_create(&new).await.unwrap();
    assert_eq!(client.review_create(&new).await.unwrap(), item);
    assert_eq!(item.decision, new.decision, "the decision round-trips");
    let queue = client
        .decision_queue(&crate::decision_queue::operator_origin(), 10)
        .await
        .unwrap();
    assert!(
        matches!(&queue.items[..], [crate::decision_queue::PendingItem::Review(r)] if r.id == item.id),
        "{queue:?}"
    );
    assert!(client
        .decision_history(&crate::decision_queue::operator_origin(), 10)
        .await
        .unwrap()
        .items
        .is_empty());
    assert_eq!(client.review_get(&item.id).await.unwrap(), item);
    let summary = client
        .review_summary_with_timeout(Duration::from_secs(3))
        .await
        .unwrap();
    assert_eq!(summary.open, 1);
    assert_eq!(summary.oldest_requested_at, Some(item.requested_at));

    let user = ReviewActor {
        kind: ActorKind::User,
        label: None,
    };
    let returned = client
        .review_dispose(&item.id, DispositionKind::Returned, &user, Some("no tests"))
        .await
        .unwrap();
    assert_eq!(
        returned.disposition.as_ref().map(|d| d.kind),
        Some(DispositionKind::Returned)
    );
    assert!(client
        .decision_queue(&crate::decision_queue::operator_origin(), 10)
        .await
        .unwrap()
        .items
        .is_empty());
    let history = client
        .decision_history(&crate::decision_queue::operator_origin(), 10)
        .await
        .unwrap();
    assert!(
        matches!(&history.items[..], [crate::decision_queue::DecidedItem::Review(r)]
            if r.disposition.as_ref().and_then(|d| d.note.as_deref()) == Some("no tests")),
        "{history:?}"
    );
    let query = |open_only| crate::review::ReviewQuery {
        open_only,
        oldest_first: false,
        limit: 10,
        offset: 0,
    };
    assert!(client
        .review_list(&query(true))
        .await
        .unwrap()
        .items
        .is_empty());
    let all = client.review_list(&query(false)).await.unwrap();
    assert_eq!(all.items.len(), 1);
    assert!(!all.has_more);

    // Clients cannot claim to be a policy, and refusals keep their message.
    let policy = ReviewActor {
        kind: ActorKind::Policy,
        label: None,
    };
    let err = client
        .review_dispose(&item.id, DispositionKind::Accepted, &policy, None)
        .await
        .unwrap_err();
    assert!(err.to_string().contains("policy"), "{err}");

    let _ = tx.send(());
    handle.await.unwrap();
}

#[tokio::test]
async fn unavailable_review_store_refuses_without_breaking_the_daemon() {
    let dir = tempdir().unwrap();
    let sock = dir.path().join("tend-review-down.sock");
    let server = Server::new(sock.clone(), Store::shared())
        .with_reviews(crate::review::ReviewStore::unavailable("disk full"));
    let (tx, rx) = broadcast::channel(1);
    let handle = tokio::spawn(async move { server.run(rx).await.unwrap() });
    wait_for_socket(&sock).await;
    let client = Client::new(sock);
    let err = client
        .review_summary_with_timeout(Duration::from_secs(3))
        .await
        .unwrap_err();
    assert!(err.to_string().contains("disk full"), "{err}");
    assert!(client.snapshot().await.unwrap().is_empty());
    let _ = tx.send(());
    handle.await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn swap_accounts_returns_configured_metadata_even_when_jobs_are_halted() {
    let swap = FakeSwap::new(false);
    let (_dir, client, tx, handle) = swap_server(Some(swap)).await;
    let hello = client.hello(Duration::from_secs(2)).await.unwrap();
    assert!(hello
        .capabilities
        .iter()
        .any(|cap| cap == "swap_accounts_v1"));
    let accounts = client.swap_accounts().await.unwrap();
    assert_eq!(accounts[0].source, "configured");
    assert_eq!(accounts[0].candidates[0].name, "work");
    assert!(!serde_json::to_string(&accounts)
        .unwrap()
        .contains("private"));
    tx.send(()).unwrap();
    handle.await.unwrap();
}

#[cfg(unix)]
#[tokio::test]
async fn work_edit_checkout_requires_the_operator_over_ipc() {
    use crate::work::{WorkCheckout, WorkEdit, WorkIdentity};

    let dir = tempdir().unwrap();
    let sock = dir.path().join("tend-checkout-declarer.sock");
    let store = Store::shared();
    let backend =
        CountingPaneBackend::new(HostKind::Tmux, vec![pid_pane("%77", std::process::id())]);
    let server = Server::new(sock.clone(), store.clone()).with_backends(vec![backend]);
    let (tx, rx) = broadcast::channel(1);
    let handle = tokio::spawn(async move { server.run(rx).await.unwrap() });
    wait_for_socket(&sock).await;
    let client = Client::new(sock);
    let path = dir.path().display().to_string();
    let checkout = WorkCheckout {
        selected: path.clone(),
        path,
        ..WorkCheckout::default()
    };
    let edit = WorkEdit {
        checkout: Some(checkout.clone()),
        create_only: true,
        ..WorkEdit::default()
    };
    let operator = WorkIdentity::new("web", "TASK-OPERATOR");
    assert!(!client.task_start_needs_daemon().await.unwrap());
    let record = client.work_edit(&operator, &edit).await.unwrap();
    assert_eq!(record.plan.unwrap().checkout, Some(checkout));

    store
        .apply(&AgentEvent::Started {
            id: AgentId {
                tmux_socket: None,
                kind: AgentKind::ClaudeCode,
                session_id: "checkout-declarer-worker".into(),
                surface: None,
                pane: Some("%77".into()),
                cwd: None,
            },
            at: OffsetDateTime::now_utc(),
        })
        .await;
    let agent = WorkIdentity::new("web", "TASK-AGENT");
    assert!(client.task_start_needs_daemon().await.unwrap());
    let error = client.work_edit(&agent, &edit).await.unwrap_err();
    assert!(error.to_string().contains("only the person"), "{error}");
    assert!(client.work_record_show(&agent).await.is_err());
    let planned = client
        .work_edit(
            &agent,
            &WorkEdit {
                prompt: Some("A regular agent-authored Work plan".into()),
                ..WorkEdit::default()
            },
        )
        .await
        .unwrap();
    assert!(planned.plan.unwrap().checkout.is_none());

    tx.send(()).unwrap();
    handle.await.unwrap();
}

#[tokio::test]
async fn a_planned_work_round_trips_over_ipc_with_its_result_records() {
    use crate::review::{ActorKind, NewReview, ReviewActor, ReviewTarget};
    use crate::work::{WorkEdit, WorkIdentity, WorkStage};
    let dir = tempdir().unwrap();
    let sock = dir.path().join("tend-backlog.sock");
    let work_store = Arc::new(tokio::sync::Mutex::new(
        crate::dashboard::work_store::WorkStore::load(Some(dir.path().join("work.json"))),
    ));
    let server = Server::new(sock.clone(), Store::shared()).with_work_store(work_store.clone());
    let (tx, rx) = broadcast::channel(1);
    let handle = tokio::spawn(async move { server.run(rx).await.unwrap() });
    wait_for_socket(&sock).await;
    let client = Client::new(sock);
    assert!(client
        .hello(Duration::from_secs(3))
        .await
        .unwrap()
        .capabilities
        .iter()
        .any(|c| c == crate::work::WORK_BACKLOG_CAPABILITY));

    let id = WorkIdentity::new("web", "ENG-1");
    let planned = client
        .work_edit(
            &id,
            &WorkEdit {
                title: Some("Fix login".into()),
                prompt: Some("fix the redirect".into()),
                ..WorkEdit::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(planned.metadata.stage, WorkStage::Queued);
    assert!(client
        .work_edit(&WorkIdentity::new("web", "EMPTY"), &WorkEdit::default())
        .await
        .is_err());
    let queued = client.work_backlog(Some(WorkStage::Queued)).await.unwrap();
    assert_eq!(queued, vec![planned.clone()]);
    assert!(client
        .work_backlog(Some(WorkStage::Done))
        .await
        .unwrap()
        .is_empty());
    // The dashboard's copy is the same store.
    assert_eq!(work_store.lock().await.get(&id), Some(planned.clone()));

    client
        .review_create(&NewReview {
            target: ReviewTarget::Work {
                workspace: "web".into(),
                work: "ENG-1".into(),
                alias: Some("impl".into()),
                pipeline_generation: Some(1),
            },
            summary: "Redirect fixed".into(),
            anchor: None,
            idempotency_key: None,
            requested_by: ReviewActor {
                kind: ActorKind::Agent,
                label: None,
            },
            decision: None,
        })
        .await
        .unwrap();
    let show = client.work_record_show(&id).await.unwrap();
    assert_eq!(show.record, Some(planned));
    assert_eq!(show.reviews.len(), 1);
    assert!(show.run.is_none());
    assert!(client
        .work_record_show(&WorkIdentity::new("web", "NOPE"))
        .await
        .is_err());
    // A fetched issue reference is stored as given, and refused when it
    // would print a terminal escape.
    let item = crate::work::ExternalItemRef {
        fetched_at: None,
        source: "github".into(),
        scope: Some("o/r".into()),
        stable_id: None,
        display_key: "#7".into(),
        title: Some("Login loops".into()),
        url: Some("https://github.com/o/r/issues/7".into()),
        status: Some("open".into()),
        item_type: Some("issue".into()),
        synced_at: time::OffsetDateTime::now_utc(),
    };
    let linked = client.work_external_upsert(&id, &item).await.unwrap();
    assert_eq!(linked.external_items, vec![item.clone()]);
    let mut bad = item;
    bad.title = Some("x\u{1b}[2J".into());
    assert!(client.work_external_upsert(&id, &bad).await.is_err());
    tx.send(()).unwrap();
    handle.await.unwrap();
}

#[cfg(unix)]
#[tokio::test]
#[allow(clippy::too_many_lines)] // one daemon round trip: declare, refuse twice, pass
async fn a_result_on_a_work_with_checks_is_filed_only_once_tend_has_run_them() {
    use crate::decision::{Decision, Evidence};
    use crate::review::{ActorKind, NewReview, ReviewActor, ReviewTarget};
    use crate::work::{WorkEdit, WorkIdentity};
    let dir = tempdir().unwrap();
    let checkout = dir.path().join("checkout");
    std::fs::create_dir(&checkout).unwrap();
    let sock = dir.path().join("tend-verify.sock");
    let work_store = Arc::new(tokio::sync::Mutex::new(
        crate::dashboard::work_store::WorkStore::memory(),
    ));
    let server = Server::new(sock.clone(), Store::shared()).with_work_store(work_store);
    let (tx, rx) = broadcast::channel(1);
    let handle = tokio::spawn(async move { server.run(rx).await.unwrap() });
    wait_for_socket(&sock).await;
    let client = Client::new(sock);
    assert!(client
        .hello(Duration::from_secs(3))
        .await
        .unwrap()
        .capabilities
        .iter()
        .any(|c| c == crate::work::WORK_VERIFY_CAPABILITY));
    let id = WorkIdentity::new("verify-ipc", "ENG-7");
    client
        .work_edit(
            &id,
            &WorkEdit {
                title: Some("Ship it".into()),
                cwd: Some(checkout.to_string_lossy().into_owned()),
                checks: Some(vec![crate::work_verify::WorkCheck::new(
                    "test -f built && echo built ok",
                )]),
                ..WorkEdit::default()
            },
        )
        .await
        .unwrap();
    let result = || NewReview {
        target: ReviewTarget::Work {
            workspace: "verify-ipc".into(),
            work: "ENG-7".into(),
            alias: Some("impl".into()),
            pipeline_generation: Some(1),
        },
        summary: "Built".into(),
        anchor: None,
        idempotency_key: None,
        requested_by: ReviewActor {
            kind: ActorKind::Agent,
            label: None,
        },
        // The agent claims tend ran this; the daemon clears it.
        decision: Some(Decision {
            evidence: vec![Evidence::Test {
                command: "my own test".into(),
                passed: Some(true),
                tail: None,
                verified: true,
                external_output: None,
            }],
            ..Decision::default()
        }),
    };
    let refused = client
        .review_create(&result())
        .await
        .unwrap_err()
        .to_string();
    assert!(refused.contains("checks_failed"), "{refused}");
    assert!(refused.contains("FAIL test -f built"), "{refused}");
    // Recording it as already decided goes through the same gate.
    let recorded = client
        .review_record(
            &NewReview {
                idempotency_key: Some("rec-1".into()),
                ..result()
            },
            crate::review::DispositionKind::Accepted,
            None,
        )
        .await
        .unwrap_err()
        .to_string();
    assert!(recorded.contains("checks_failed"), "{recorded}");
    assert!(client
        .work_record_show(&id)
        .await
        .unwrap()
        .reviews
        .is_empty());

    std::fs::write(checkout.join("built"), b"").unwrap();
    let item = client.review_create(&result()).await.unwrap();
    let verification = item.verification.clone().expect("tend's own verification");
    assert!(verification.passed);
    assert_eq!(verification.checks[0].tail, "built ok");
    // The decision queue carries it on the item.
    let queue = client
        .decision_queue(&crate::decision_queue::operator_origin(), 50)
        .await
        .unwrap();
    assert!(queue.items.iter().any(|pending| matches!(
        pending,
        crate::decision_queue::PendingItem::Review(review)
            if review.id == item.id && review.verification.as_ref() == Some(&verification)
    )));
    let evidence = item.decision.unwrap().evidence;
    assert_eq!(
        evidence[0],
        Evidence::Test {
            command: "test -f built && echo built ok".into(),
            passed: Some(true),
            tail: Some("built ok".into()),
            verified: true,
            external_output: Some(false),
        }
    );
    assert!(matches!(
        &evidence[1],
        Evidence::Test { command, verified: false, .. } if command == "my own test"
    ));
    tx.send(()).unwrap();
    handle.await.unwrap();
}

#[tokio::test]
async fn a_fleet_review_decision_is_applied_exactly_or_reported_as_it_stands() {
    use crate::fleet::{FleetReviewDispose, FleetReviewOutcome as Outcome};
    use crate::review::{ActorKind, DispositionKind, NewReview, ReviewActor, ReviewTarget};
    let dir = tempdir().unwrap();
    let sock = dir.path().join("tend-fleet-review.sock");
    let reviews = crate::review::ReviewStore::open(&dir.path().join("reviews.sqlite3")).unwrap();
    let server = Server::new(sock.clone(), Store::shared()).with_reviews(reviews);
    let (tx, rx) = broadcast::channel(1);
    let handle = tokio::spawn(async move { server.run(rx).await.unwrap() });
    wait_for_socket(&sock).await;
    let client = Client::new(sock);
    let new = |key: &str| NewReview {
        target: ReviewTarget::Session {
            provider: Some("claude".into()),
            session_id: format!("s-{key}"),
        },
        summary: "check it".into(),
        anchor: None,
        idempotency_key: Some(key.into()),
        requested_by: ReviewActor {
            kind: ActorKind::Agent,
            label: Some("impl".into()),
        },
        decision: Some(crate::decision::Decision {
            options: vec!["ship".into(), "hold".into()],
            ..crate::decision::Decision::default()
        }),
    };
    let item = client.review_create(&new("one")).await.unwrap();
    let dispose = |disposition: DispositionKind, option: Option<&str>, note: Option<&str>| {
        FleetReviewDispose {
            generation: None,
            submission: None,
            id: item.id.clone(),
            disposition: disposition.into(),
            by: "web:op@example.com".into(),
            option: option.map(str::to_owned),
            note: note.map(str::to_owned),
        }
    };

    // An option the item does not offer changes nothing.
    let refused = client
        .review_dispose_exactly(&dispose(DispositionKind::Accepted, Some("rewrite"), None))
        .await
        .unwrap();
    assert!(matches!(refused, Outcome::Invalid { .. }), "{refused:?}");
    assert!(client.review_get(&item.id).await.unwrap().is_open());

    // Recorded as the operator, with the option and note composed here.
    let accept = dispose(DispositionKind::Accepted, Some("ship"), Some(" fine "));
    let Outcome::Recorded {
        item: decided,
        replay,
    } = client.review_dispose_exactly(&accept).await.unwrap()
    else {
        panic!("not recorded");
    };
    assert!(!replay);
    let disposition = decided.disposition.unwrap();
    assert_eq!(disposition.note.as_deref(), Some("chose: ship\nfine"));
    assert_eq!(disposition.by.kind, ActorKind::User);
    assert_eq!(disposition.by.label.as_deref(), Some("web:op@example.com"));

    // The same decision again is a replay; any other is a conflict, the
    // same kind with another note included.
    assert!(matches!(
        client.review_dispose_exactly(&accept).await.unwrap(),
        Outcome::Recorded { replay: true, .. }
    ));
    for other in [
        dispose(DispositionKind::Accepted, Some("hold"), None),
        dispose(DispositionKind::Returned, None, Some("redo")),
    ] {
        let outcome = client.review_dispose_exactly(&other).await.unwrap();
        assert!(matches!(outcome, Outcome::Conflict { .. }), "{outcome:?}");
    }
    let missing = FleetReviewDispose {
        generation: None,
        submission: None,
        id: "rv_nope".into(),
        ..accept
    };
    assert!(matches!(
        client.review_dispose_exactly(&missing).await.unwrap(),
        Outcome::NotFound { .. }
    ));
    tx.send(()).unwrap();
    handle.await.unwrap();
}

#[cfg(unix)]
#[tokio::test]
#[allow(clippy::too_many_lines)] // one daemon round trip: set up, refuse twice, complete, retry
async fn pipeline_done_with_a_record_files_and_completes_in_one_call() {
    use crate::decision::{Decision, Evidence};
    use crate::review::{ActorKind, NewReview, ReviewActor, ReviewTarget};
    use crate::work::{WorkEdit, WorkIdentity};
    let dir = tempdir().unwrap();
    let checkout = dir.path().join("checkout");
    std::fs::create_dir(&checkout).unwrap();
    let sock = dir.path().join("tend-done-record.sock");
    let pipeline_runs = PipelineRunStore::in_memory();
    let reviews = crate::review::ReviewStore::in_memory();
    let server = Server::new(sock.clone(), Store::shared())
        .with_pipeline_runs(pipeline_runs.clone())
        .with_reviews(reviews.clone())
        .with_work_store(Arc::new(tokio::sync::Mutex::new(
            crate::dashboard::work_store::WorkStore::memory(),
        )));
    let (tx, rx) = broadcast::channel(1);
    let handle = tokio::spawn(async move { server.run(rx).await.unwrap() });
    wait_for_socket(&sock).await;
    let client = Client::new(sock);
    assert!(client
        .hello(Duration::from_secs(3))
        .await
        .unwrap()
        .capabilities
        .iter()
        .any(|c| c == crate::work_complete::CAPABILITY));

    let identity = WorkIdentity::new("ws", "WORK-9");
    client
        .work_edit(
            &identity,
            &WorkEdit {
                title: Some("Ship it".into()),
                cwd: Some(checkout.to_string_lossy().into_owned()),
                checks: Some(vec![crate::work_verify::WorkCheck::new("test -f built")]),
                ..WorkEdit::default()
            },
        )
        .await
        .unwrap();
    let run = client
        .pipeline_register(&PipelineRunRegistration {
            identity: identity.clone(),
            pipeline: "solo".to_string(),
            desired: vec![crate::pipeline::DesiredAgent {
                alias: "impl".to_string(),
                program: "codex".to_string(),
                role: None,
                task: None,
                prompt: None,
                options: Vec::new(),
                direction: None,
                after: Vec::new(),
                purpose: crate::collaboration::LaunchPurpose::Primary,
            }],
            cwd: checkout.clone(),
            window_id: None,
            observed: Vec::new(),
            invalidate: Vec::new(),
        })
        .await
        .unwrap();
    client
        .pipeline_claim(&identity, run.generation)
        .await
        .unwrap();
    let record = |generation: u64| NewReview {
        target: ReviewTarget::Work {
            workspace: "ws".into(),
            work: "WORK-9".into(),
            alias: Some("impl".into()),
            pipeline_generation: Some(generation),
        },
        summary: "Built".into(),
        anchor: None,
        idempotency_key: Some("work-done:ipc-test".into()),
        requested_by: ReviewActor {
            kind: ActorKind::Agent,
            label: None,
        },
        decision: Some(Decision {
            evidence: vec![Evidence::Test {
                command: "my own test".into(),
                passed: Some(true),
                tail: None,
                verified: true,
                external_output: None,
            }],
            ..Decision::default()
        }),
    };
    let alias_state = || async {
        let run = pipeline_runs.list().await.remove(0);
        let state = run.aliases["impl"].clone();
        (state.status, state.completing.is_some())
    };

    // Another alias's or generation's record is refused outright.
    let wrong = client
        .pipeline_done_with_record(
            &identity,
            "impl",
            run.generation,
            &record(run.generation + 1),
        )
        .await
        .unwrap_err()
        .to_string();
    assert!(wrong.contains("must target"), "{wrong}");

    // A failing check: nothing filed, nothing completed, nothing pending.
    let refused = client
        .pipeline_done_with_record(&identity, "impl", run.generation, &record(run.generation))
        .await
        .unwrap_err()
        .to_string();
    assert!(refused.contains("checks_failed"), "{refused}");
    assert!(client
        .work_record_show(&identity)
        .await
        .unwrap()
        .reviews
        .is_empty());
    assert_eq!(alias_state().await, (PipelineAliasStatus::Running, false));

    std::fs::write(checkout.join("built"), b"").unwrap();
    let (done, item) = client
        .pipeline_done_with_record(&identity, "impl", run.generation, &record(run.generation))
        .await
        .unwrap();
    assert_eq!(done.aliases["impl"].status, PipelineAliasStatus::Done);
    assert!(item.verification.as_ref().is_some_and(|v| v.passed));
    // The agent's own "run by tend" claim is gone; tend's check is first.
    let evidence = item.decision.clone().unwrap().evidence;
    assert!(
        matches!(&evidence[0], Evidence::Test { command, verified: true, .. } if command == "test -f built")
    );
    assert!(!evidence.iter().any(
        |e| matches!(e, Evidence::Test { command, verified: true, .. } if command == "my own test")
    ));
    assert_eq!(alias_state().await, (PipelineAliasStatus::Done, false));

    // A retry returns the same item.
    let (_, again) = client
        .pipeline_done_with_record(&identity, "impl", run.generation, &record(run.generation))
        .await
        .unwrap();
    assert_eq!(again.id, item.id);

    tx.send(()).unwrap();
    handle.await.unwrap();
}

#[cfg(unix)]
#[tokio::test]
async fn hello_names_the_dashboard_only_when_there_is_one() {
    use tokio::io::{AsyncBufReadExt as _, AsyncWriteExt as _};
    async fn hello(url: Option<&str>) -> serde_json::Value {
        let dir = tempdir().unwrap();
        let sock = dir.path().join("tend-hello-dashboard.sock");
        let server = Server::new(sock.clone(), Store::shared()).with_dashboard_url(
            crate::dashboard_link::DashboardLink::new(url.map(str::to_owned)),
        );
        let (tx, rx) = broadcast::channel(1);
        let handle = tokio::spawn(async move { server.run(rx).await.unwrap() });
        wait_for_socket(&sock).await;
        let stream = tokio::net::UnixStream::connect(&sock).await.unwrap();
        let (read, mut write) = stream.into_split();
        write
            .write_all(
                format!("{{\"protocol\":{PROTOCOL_VERSION},\"kind\":\"hello\"}}\n").as_bytes(),
            )
            .await
            .unwrap();
        let mut line = String::new();
        tokio::io::BufReader::new(read)
            .read_line(&mut line)
            .await
            .unwrap();
        tx.send(()).unwrap();
        handle.await.unwrap();
        serde_json::from_str(&line).unwrap()
    }
    let with = hello(Some("https://tend.example.com")).await;
    assert_eq!(with["dashboard_url"], "https://tend.example.com");
    let without = hello(None).await;
    assert!(without.get("dashboard_url").is_none(), "{without}");
}

/// Two questions from `gone`, folded, and a registry that shows `gone`
/// bound to %42 on server A with %42 gone from a fresh scan: what Close all
/// reads again in its transaction.
async fn unanswerable_fixture() -> (
    std::sync::Arc<crate::collaboration::CollaborationStore>,
    Vec<crate::collaboration::subject_check::CloseItem>,
    crate::state::SharedStore,
) {
    use crate::collaboration::subject_check::{CloseItem, GoneCause};
    use crate::collaboration::{
        CollaborationOptions, CollaborationStore, HumanAction, NewRequest, Participant, RequestKind,
    };
    let mailbox = CollaborationStore::in_memory(CollaborationOptions::default());
    let asker: Participant = serde_json::from_value(serde_json::json!({
        "launch_purpose": "worker", "agent_kind": "claude_code", "agent_session_id": "gone",
        "pane": "%42", "socket": "default",
        "room": {"host": "tmux", "socket": "default", "window_id": "@1"}, "state": "idle"
    }))
    .unwrap();
    let mut pairs = Vec::new();
    for body in ["deploy?", "merge?"] {
        let request = mailbox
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
            .unwrap();
        let episode = mailbox
            .fold_for_test(&request.id, GoneCause::PaneGone)
            .await;
        pairs.push(CloseItem {
            request_id: request.id,
            episode,
        });
    }
    let registry = Store::shared();
    // The registry shows `gone` bound to %42 on server A, and %42 gone
    // from a fresh scan: what Close all reads again in its transaction.
    {
        use crate::subject_evidence::{
            HostScan, PaneScan, ServerAnswer, ServerIncarnation, SubjectBinding,
        };
        let a = ServerIncarnation {
            pid: 1,
            start_time: 1,
        };
        let observations = registry.subject_observations();
        observations.stamp_bindings(
            vec![(
                "gone".into(),
                SubjectBinding {
                    pane: "%42".into(),
                    endpoint: "default".into(),
                    incarnation: Some(a),
                },
            )],
            &std::collections::HashSet::new(),
        );
        observations.set_scan(PaneScan {
            at: time::OffsetDateTime::now_utc(),
            processes_read: false,
            outside: Vec::new(),
            outside_resumed: Vec::new(),
            hosts: vec![HostScan {
                kind: crate::backend::HostKind::Tmux,
                complete: true,
                servers: vec![ServerAnswer {
                    endpoint: "default".into(),
                    running: true,
                    incarnation: Some(a),
                }],
                panes: vec![],
            }],
        });
    }
    (mailbox, pairs, registry)
}

#[cfg(unix)]
#[tokio::test]
async fn an_on_host_decision_waits_for_a_slow_fleet_round_trip() {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt};
    // A daemon that takes longer than an ordinary call: the Fleet reply
    // came back slowly. The client must still see the decision it made.
    let dir = tempdir().unwrap();
    let sock = dir.path().join("slow.sock");
    let listener = tokio::net::UnixListener::bind(&sock).unwrap();
    tokio::spawn(async move {
        loop {
            let Ok((stream, _)) = listener.accept().await else {
                return;
            };
            tokio::spawn(async move {
                let (reader, mut writer) = stream.into_split();
                let mut lines = tokio::io::BufReader::new(reader).lines();
                // The hello, then the request.
                if lines.next_line().await.ok().flatten().is_none() {
                    return;
                }
                let _ = writer.write_all(b"{\"ok\":true}\n").await;
                if lines.next_line().await.ok().flatten().is_none() {
                    return;
                }
                tokio::time::sleep(std::time::Duration::from_millis(3500)).await;
                let _ = writer
                    .write_all(
                        b"{\"ok\":true,\"decision_keep\":{\"request_id\":\"r1\",\"episode\":\"e1\"},\"decision_close_unanswerable\":{\"closed\":[\"r1\"],\"skipped\":[]}}\n",
                    )
                    .await;
            });
        }
    });
    let client = Client::new(sock.clone());
    let kept = client
        .decision_keep_on_host("mini", "r1", None)
        .await
        .unwrap();
    assert_eq!(kept.request_id, "r1");
    let closed = client
        .decision_close_on_host("mini", "r1", None)
        .await
        .unwrap();
    assert_eq!(closed.closed, vec!["r1".to_owned()]);
}

#[tokio::test]
async fn keep_and_close_on_another_host_are_the_persons_alone() {
    use crate::collaboration::subject_check::DECISION_ON_HOST_CAPABILITY;
    let dir = tempdir().unwrap();
    let sock = dir.path().join("tend-on-host.sock");
    let (mailbox, pairs, registry) = unanswerable_fixture().await;
    let server = Server::new(sock.clone(), registry).with_collaboration(mailbox.clone());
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
        .any(|c| c == DECISION_ON_HOST_CAPABILITY));
    // An agent's origin can do neither.
    for kind in ["decision_keep_on_host", "decision_close_on_host"] {
        let refused = raw_call(
            &sock,
            &serde_json::json!({"protocol": crate::ipc::PROTOCOL_VERSION, "kind": kind,
                "host": "mini", "request_id": pairs[0].request_id,
                "origin": {"pane": "%1", "socket": "default", "console": false}}),
        )
        .await;
        assert_eq!(refused["ok"], false, "{refused}");
        assert!(
            refused["error"]
                .as_str()
                .unwrap()
                .contains("operator-console"),
            "{refused}"
        );
    }
    // The console origin: refused here either way, as an agent's call when
    // this test runs under one, or for want of Fleet; never applied.
    let refused = client
        .decision_close_on_host("mini", &pairs[0].request_id, None)
        .await
        .unwrap_err()
        .to_string();
    assert!(
        refused.contains("only the person")
            || refused.contains("fleet is not enabled")
            // Under an SSH command with no terminal, or cron.
            || refused.contains("could not tell"),
        "{refused}"
    );
    let queue = client
        .decision_queue(&crate::decision_queue::operator_origin(), 50)
        .await
        .unwrap();
    assert_eq!(queue.unanswerable_count, 2, "nothing was kept or closed");
    tx.send(()).unwrap();
    handle.await.unwrap();
}

#[tokio::test]
#[allow(clippy::too_many_lines)] // one switch, both settings
async fn keep_and_close_unanswerable_are_operator_actions_and_close_follows_its_switch() {
    use crate::collaboration::subject_check::{
        CLOSE_UNANSWERABLE_CAPABILITY, CLOSE_UNANSWERABLE_OFF, SUBJECT_CHECK_CAPABILITY,
    };
    let dir = tempdir().unwrap();
    let sock = dir.path().join("tend-unanswerable.sock");
    let (mailbox, pairs, registry) = unanswerable_fixture().await;
    let server = Server::new(sock.clone(), registry).with_collaboration(mailbox.clone());
    let (tx, rx) = broadcast::channel(1);
    let handle = tokio::spawn(async move { server.run(rx).await.unwrap() });
    wait_for_socket(&sock).await;
    let client = Client::new(sock.clone());
    let capabilities = |hello: crate::ipc::Hello| hello.capabilities;
    let caps = capabilities(
        client
            .hello(std::time::Duration::from_secs(3))
            .await
            .unwrap(),
    );
    assert!(caps.iter().any(|c| c == SUBJECT_CHECK_CAPABILITY));
    assert!(
        !caps.iter().any(|c| c == CLOSE_UNANSWERABLE_CAPABILITY),
        "off by default"
    );

    let queue = client
        .decision_queue(&crate::decision_queue::operator_origin(), 50)
        .await
        .unwrap();
    assert_eq!(queue.unanswerable_count, 2);

    // Off: refused with the switch to turn on.
    let error = client
        .decision_close_unanswerable(&pairs[1..], "cli")
        .await
        .unwrap_err();
    assert_eq!(error.to_string(), CLOSE_UNANSWERABLE_OFF);

    // An agent's origin can do neither.
    for body in [
        serde_json::json!({"protocol": crate::ipc::PROTOCOL_VERSION, "kind": "decision_keep",
            "request_id": pairs[0].request_id, "episode": pairs[0].episode,
            "origin": {"pane": "%1", "socket": "default", "console": false}}),
        serde_json::json!({"protocol": crate::ipc::PROTOCOL_VERSION, "kind": "decision_close_unanswerable",
            "items": [pairs[1]], "origin": {"pane": "%1", "socket": "default", "console": false}}),
    ] {
        let refused = raw_call(&sock, &body).await;
        assert_eq!(refused["ok"], false, "{refused}");
        assert!(
            refused["error"]
                .as_str()
                .unwrap()
                .contains("operator-console"),
            "{refused}"
        );
    }

    let kept = client
        .decision_keep(&pairs[0].request_id, &pairs[0].episode)
        .await
        .unwrap();
    assert_eq!(kept.request_id, pairs[0].request_id);

    mailbox.set_close_unanswerable(true);
    let caps = capabilities(
        client
            .hello(std::time::Duration::from_secs(3))
            .await
            .unwrap(),
    );
    assert!(caps.iter().any(|c| c == CLOSE_UNANSWERABLE_CAPABILITY));
    // Both pairs: the kept one is skipped, the other closed.
    let outcome = client
        .decision_close_unanswerable(&pairs, "cli")
        .await
        .unwrap();
    assert_eq!(outcome.closed, [pairs[1].request_id.clone()]);
    assert_eq!(outcome.skipped[0].request_id, pairs[0].request_id);
    assert_eq!(outcome.skipped[0].reason, "kept");
    let queue = client
        .decision_queue(&crate::decision_queue::operator_origin(), 50)
        .await
        .unwrap();
    assert_eq!(queue.unanswerable_count, 0);
    tx.send(()).unwrap();
    handle.await.unwrap();
}

/// A Keep and a Close all sent over Fleet run as the holding host's own:
/// each closure records the person's real surface and actor, and the
/// collaboration audit records the controller they came through.
#[tokio::test]
async fn fleet_keep_and_close_record_the_person_and_their_controller() {
    use crate::collaboration::subject_check::ClosureReason;
    use crate::collaboration_audit::{CollaborationAuditOperation, FleetVia};
    use crate::fleet::{FleetCloseUnanswerable, FleetDecisionKeep};
    let dir = tempdir().unwrap();
    let sock = dir.path().join("tend-fleet-unanswerable.sock");
    let (mailbox, pairs, registry) = unanswerable_fixture().await;
    mailbox.set_close_unanswerable(true);
    let audit = CollaborationAuditLog::in_memory();
    let server = Server::new(sock.clone(), registry)
        .with_collaboration(mailbox.clone())
        .with_collaboration_audit(audit.clone());
    let (tx, rx) = broadcast::channel(1);
    let handle = tokio::spawn(async move { server.run(rx).await.unwrap() });
    wait_for_socket(&sock).await;
    let client = Client::new(sock.clone());

    let kept = client
        .decision_keep_from_fleet(&FleetDecisionKeep {
            id: pairs[0].request_id.clone(),
            episode: pairs[0].episode.clone(),
            actor: "device:phone-1".into(),
            surface: "ios".into(),
            controller: "jiun-mbp".into(),
            device: true,
        })
        .await
        .unwrap();
    assert_eq!(kept.request_id, pairs[0].request_id);
    let outcome = client
        .decision_close_unanswerable_from_fleet(&FleetCloseUnanswerable {
            items: pairs.clone(),
            actor: "web:owner@example.com".into(),
            surface: "web".into(),
            controller: "jiun-mbp".into(),
            device: false,
        })
        .await
        .unwrap();
    assert_eq!(outcome.closed, [pairs[1].request_id.clone()]);
    assert_eq!(outcome.skipped[0].reason, "kept");

    let closed = mailbox.row_for_test(&pairs[1].request_id).await.unwrap();
    let closure = closed.closure.expect("closure recorded");
    assert_eq!(closure.reason, ClosureReason::SubjectGone);
    assert_eq!(closure.by, "person");
    assert_eq!(closure.surface, "web");
    assert_eq!(closure.actor.as_deref(), Some("web:owner@example.com"));

    let entries = audit.entries().await;
    let via = |operation| {
        entries
            .iter()
            .find(|entry| entry.operation == operation)
            .and_then(|entry| entry.via_fleet.clone())
    };
    assert_eq!(
        via(CollaborationAuditOperation::DecisionKeep),
        Some(FleetVia {
            controller: "jiun-mbp".into(),
            actor: "device:phone-1".into(),
            surface: "ios".into(),
            device: true,
        })
    );
    assert_eq!(
        via(CollaborationAuditOperation::DecisionCloseUnanswerable),
        Some(FleetVia {
            controller: "jiun-mbp".into(),
            actor: "web:owner@example.com".into(),
            surface: "web".into(),
            device: false,
        })
    );
    tx.send(()).unwrap();
    handle.await.unwrap();
}

/// A keyed decision (`decision_submission_v1`) has IPC kinds of its own: a
/// daemon that predates them refuses the request before dispatch, never
/// replying or disposing without the generation and key checks.
#[tokio::test]
async fn keyed_decisions_use_kinds_an_older_daemon_refuses() {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    let dir = tempdir().unwrap();
    let socket = dir.path().join("old-daemon.sock");
    let listener = crate::transport::Listener::bind(&socket).unwrap();
    // An older daemon: hello, then `unknown variant` for any kind it lacks.
    let old = tokio::spawn(async move {
        let mut kinds = Vec::new();
        for _ in 0..2 {
            let stream = listener.accept().await.unwrap();
            let mut reader = BufReader::new(stream);
            let mut line = String::new();
            reader.read_line(&mut line).await.unwrap();
            reader
                .get_mut()
                .write_all(b"{\"ok\":true,\"protocol\":6,\"capabilities\":[]}\n")
                .await
                .unwrap();
            line.clear();
            reader.read_line(&mut line).await.unwrap();
            let kind = serde_json::from_str::<serde_json::Value>(&line).unwrap()["kind"]
                .as_str()
                .unwrap()
                .to_owned();
            let known = ["collaboration_reply", "review_dispose"].contains(&kind.as_str());
            let answer = if known {
                b"{\"ok\":true}\n".to_vec()
            } else {
                format!("{{\"ok\":false,\"error\":\"bad request: unknown variant `{kind}`\"}}\n")
                    .into_bytes()
            };
            reader.get_mut().write_all(&answer).await.unwrap();
            kinds.push(kind);
        }
        kinds
    });
    let client = Client::new(socket);
    let submission = crate::decision::Submission {
        key: "6f1c2b3a-0000-4000-8000-000000000001".into(),
        actor: "web:token".into(),
        by: None,
    };
    let answer = client
        .collaboration_reply_as_operator(
            &crate::decision_queue::operator_origin(),
            "rq_1",
            crate::collaboration::RequestStatus::Completed,
            "yes",
            Some(0),
            &submission,
            false,
        )
        .await;
    assert!(answer.is_err(), "{answer:?}");
    let review = client
        .review_dispose_submitted(
            "rv_1",
            crate::review::DispositionKind::Accepted,
            &crate::review::ReviewActor {
                kind: crate::review::ActorKind::User,
                label: Some("web:token".into()),
            },
            None,
            Some(1),
            &submission,
        )
        .await;
    assert!(review.is_err(), "{review:?}");
    assert_eq!(
        old.await.unwrap(),
        ["collaboration_reply_submitted", "review_dispose_submitted"],
        "never a kind an older daemon would apply without the checks"
    );
}

/// The relay's side of a keyed review decision over a current daemon: the
/// store checks the generation and the key; a replay needs the same key.
#[tokio::test]
async fn a_keyed_fleet_review_decision_is_checked_by_the_store() {
    const K1: &str = "6f1c2b3a-0000-4000-8000-000000000001";
    const K2: &str = "6f1c2b3a-0000-4000-8000-000000000002";
    use crate::fleet::{FleetReviewDispose, FleetReviewOutcome as Outcome};
    use crate::review::{ActorKind, NewReview, ReviewActor, ReviewTarget};
    let dir = tempdir().unwrap();
    let sock = dir.path().join("tend-fleet-review-keyed.sock");
    let reviews = crate::review::ReviewStore::open(&dir.path().join("reviews.sqlite3")).unwrap();
    let server = Server::new(sock.clone(), Store::shared()).with_reviews(reviews);
    let (tx, rx) = broadcast::channel(1);
    let handle = tokio::spawn(async move { server.run(rx).await.unwrap() });
    wait_for_socket(&sock).await;
    let client = Client::new(sock);
    let item = client
        .review_create(&NewReview {
            target: ReviewTarget::Session {
                provider: None,
                session_id: "s".into(),
            },
            summary: "check it".into(),
            anchor: None,
            idempotency_key: Some("k".into()),
            requested_by: ReviewActor {
                kind: ActorKind::Agent,
                label: None,
            },
            decision: None,
        })
        .await
        .unwrap();
    let keyed = |key: &str, generation| FleetReviewDispose {
        id: item.id.clone(),
        disposition: crate::review::ReviewAction::Accepted,
        by: "web:token".into(),
        option: None,
        note: None,
        generation: Some(generation),
        submission: Some(crate::decision::Submission {
            key: key.into(),
            actor: "web:token".into(),
            by: None,
        }),
    };
    let stale = client.review_dispose_exactly(&keyed(K1, 2)).await.unwrap();
    assert!(
        matches!(stale, Outcome::Changed { generation: 1, .. }),
        "{stale:?}"
    );
    assert!(client.review_get(&item.id).await.unwrap().is_open());
    let Outcome::Recorded { item: decided, .. } =
        client.review_dispose_exactly(&keyed(K1, 1)).await.unwrap()
    else {
        panic!("not recorded");
    };
    assert_eq!(decided.disposition.unwrap().submission.unwrap().key, K1);
    assert!(matches!(
        client.review_dispose_exactly(&keyed(K1, 1)).await.unwrap(),
        Outcome::Recorded { replay: true, .. }
    ));
    let other = client.review_dispose_exactly(&keyed(K2, 1)).await.unwrap();
    let Outcome::Conflict {
        item: Some(now), ..
    } = other
    else {
        panic!("not a conflict with the item: {other:?}");
    };
    assert_eq!(now.disposition.unwrap().submission.unwrap().key, K1);
    tx.send(()).unwrap();
    handle.await.unwrap();
}

/// A Fleet controller relays a paired device's Seen, Keep or Close all
/// (`via_fleet.surface: "ios"`): this host reads an external participant's
/// card as an id it does not have, with the same refusal; the operator's own
/// surface still reaches it (and gets the card's own refusal).
#[tokio::test]
async fn a_relayed_device_decision_reads_an_external_card_as_unknown() {
    use crate::collaboration::{CollaborationOptions, CollaborationStore, Participant};
    let (_, _, registry) = unanswerable_fixture().await;
    let mailbox = CollaborationStore::in_memory(CollaborationOptions::default());
    mailbox.set_close_unanswerable(true);
    let room = crate::collaboration::RoomId {
        host: "tmux".into(),
        socket: Some("default".into()),
        window_id: "@1".into(),
    };
    let external = mailbox
        .external_message(
            &Participant::external("dots", "eng-1"),
            Participant::console(room),
            "a question",
            ("ws".into(), "w1".into()),
            uuid::Uuid::new_v4().to_string(),
            None,
        )
        .await
        .unwrap()
        .id;
    let unknown = "req_0123456789abcdef_9".to_owned();
    let reviews = crate::review::ReviewStore::in_memory();
    // The device flag, not the surface label, says a paired device decided:
    // the owner's own Close all can carry the label "ios".
    let outcome = |id: &str, surface: &str, device: bool| {
        let via = serde_json::json!({"controller": "mini", "actor": "device:phone",
            "surface": surface, "device": device});
        let origin = crate::decision_queue::operator_origin();
        let bodies = [
            serde_json::json!({"kind": "fleet_decision_seen", "request_id": id, "origin": origin,
                "by_label": surface, "actor": "device:phone", "via_fleet": via}),
            serde_json::json!({"kind": "fleet_decision_keep", "request_id": id, "episode": "e1",
                "origin": origin, "via_fleet": via}),
            serde_json::json!({"kind": "fleet_decision_close_unanswerable", "origin": origin,
                "items": [{"request_id": id, "episode": "e1"}], "by_label": surface,
                "actor": "device:phone", "via_fleet": via}),
        ];
        let (reviews, mailbox, registry) = (&reviews, &mailbox, &registry);
        let id = id.to_owned();
        async move {
            let mut out = Vec::new();
            for body in bodies {
                let body: RequestBody = serde_json::from_value(body).unwrap();
                let (_, response) = Box::pin(crate::ipc::review::decision_response(
                    reviews, mailbox, registry, body,
                ))
                .await;
                out.push(serde_json::to_string(&response).unwrap().replace(&id, "ID"));
            }
            out
        }
    };
    let device_unknown = outcome(&unknown, "ios", true).await;
    assert!(
        device_unknown[0].contains("not found"),
        "{device_unknown:?}"
    );
    assert!(
        device_unknown[1].contains("not found"),
        "{device_unknown:?}"
    );
    assert!(
        device_unknown[2].contains("no such request"),
        "{device_unknown:?}"
    );
    assert_eq!(outcome(&external, "ios", true).await, device_unknown);
    let operator = outcome(&external, "web", false).await;
    let operator_unknown = outcome(&unknown, "web", false).await;
    for (seen, unseen) in operator.iter().zip(&operator_unknown) {
        assert_ne!(seen, unseen, "the operator still reaches the card");
    }
    // The owner labelled "ios" without the device flag keeps real outcomes.
    let labelled = outcome(&external, "ios", false).await;
    let labelled_unknown = outcome(&unknown, "ios", false).await;
    for (seen, unseen) in labelled.iter().zip(&labelled_unknown) {
        assert_ne!(
            seen, unseen,
            "the owner labelled ios still reaches the card"
        );
    }
    let row = mailbox.row_for_test(&external).await.unwrap();
    assert!(row.needs_human_response() && row.seen.is_none());
}

#[tokio::test]
async fn seen_is_the_persons_alone_and_clears_only_an_fyi() {
    use crate::collaboration::fyi::FYI_CAPABILITY;
    use crate::collaboration::{
        CollaborationOptions, CollaborationStore, HumanAction, NewRequest, Participant,
    };
    let dir = tempdir().unwrap();
    let sock = dir.path().join("tend-seen.sock");
    let (_, _, registry) = unanswerable_fixture().await;
    let mailbox = CollaborationStore::in_memory(CollaborationOptions::default());
    let asker: Participant = serde_json::from_value(serde_json::json!({
        "launch_purpose": "worker", "agent_kind": "claude_code", "agent_session_id": "a",
        "pane": "%42", "socket": "default",
        "room": {"host": "tmux", "socket": "default", "window_id": "@1"}, "state": "idle"
    }))
    .unwrap();
    let mut ids = Vec::new();
    for fyi in [true, false] {
        ids.push(
            mailbox
                .create(
                    asker.clone(),
                    Participant::console(asker.room.clone()),
                    NewRequest {
                        human_action: Some(HumanAction::Information),
                        body: if fyi { "Deployed." } else { "Which key?" }.into(),
                        fyi,
                        ..NewRequest::default()
                    },
                )
                .await
                .unwrap()
                .id,
        );
    }
    let server = Server::new(sock.clone(), registry).with_collaboration(mailbox.clone());
    let (tx, rx) = broadcast::channel(1);
    let handle = tokio::spawn(async move { server.run(rx).await.unwrap() });
    wait_for_socket(&sock).await;
    let client = Client::new(sock.clone());
    let hello = client
        .hello(std::time::Duration::from_secs(3))
        .await
        .unwrap();
    assert!(hello.capabilities.iter().any(|c| c == FYI_CAPABILITY));
    // An agent's origin is refused.
    let refused = raw_call(
        &sock,
        &serde_json::json!({"protocol": crate::ipc::PROTOCOL_VERSION, "kind": "decision_seen",
            "request_id": ids[0], "origin": {"pane": "%1", "socket": "default", "console": false}}),
    )
    .await;
    assert_eq!(refused["ok"], false, "{refused}");
    // The console origin: applied, or refused as an agent's call when this
    // test runs under one. A decision is never cleared either way.
    match client.decision_seen(&ids[0], "cli").await {
        Ok(seen) => {
            assert!(!seen.replay);
            let decision = client.decision_seen(&ids[1], "cli").await.unwrap_err();
            assert!(decision.to_string().contains("not an FYI"), "{decision}");
        }
        Err(error) => assert!(error.to_string().contains("only the person"), "{error}"),
    }
    let decision = mailbox.row_for_test(&ids[1]).await.unwrap();
    assert!(decision.needs_human_response());
    tx.send(()).unwrap();
    handle.await.unwrap();
}

#[tokio::test]
#[allow(clippy::too_many_lines)] // one scenario, end to end
async fn accepting_a_turn_result_the_agent_moved_past_leaves_the_task_open() {
    use crate::review::{ActorKind, DispositionKind, NewReview, ReviewActor, ReviewTarget};
    use crate::work::{WorkEdit, WorkIdentity, WorkStage};
    let dir = tempdir().unwrap();
    let sock = dir.path().join("tend-stale-turn.sock");
    let work_store = Arc::new(tokio::sync::Mutex::new(
        crate::dashboard::work_store::WorkStore::load(Some(dir.path().join("work.json"))),
    ));
    let store = Store::shared();
    let server = Server::new(sock.clone(), store.clone()).with_work_store(work_store.clone());
    let (tx, rx) = broadcast::channel(1);
    let handle = tokio::spawn(async move { server.run(rx).await.unwrap() });
    wait_for_socket(&sock).await;
    let client = Client::new(sock);
    let id = WorkIdentity::new("app", "TASK-8");
    client
        .work_edit(
            &id,
            &WorkEdit {
                title: Some("Write a greeting".into()),
                stage: Some(WorkStage::InProgress),
                ..WorkEdit::default()
            },
        )
        .await
        .unwrap();
    let agent = AgentId {
        kind: AgentKind::ClaudeCode,
        session_id: "c2d8ad39-2210-40c0-b748-37d23103c115".into(),
        surface: None,
        pane: Some("%4".into()),
        tmux_socket: Some("/nonexistent/stale-turn/default".into()),
        cwd: None,
    };
    let now = time::OffsetDateTime::now_utc();
    store
        .apply(&AgentEvent::PromptSubmitted {
            id: agent.clone(),
            prompt: "Write a greeting in greeting.txt".into(),
            at: now,
        })
        .await;
    store
        .apply(&AgentEvent::TurnStopped {
            id: agent.clone(),
            response: Some("I created greeting.txt.".into()),
            recap: None,
            ai_title: None,
            last_input: None,
            background: None,
            idle_confirmed: false,
            at: now,
        })
        .await;
    let ended = store
        .snapshot()
        .await
        .into_iter()
        .find(|row| row.session_id == agent.session_id)
        .unwrap()
        .state_entered_at;
    let item = client
        .review_create(&NewReview {
            target: ReviewTarget::Work {
                workspace: "app".into(),
                work: "TASK-8".into(),
                alias: None,
                pipeline_generation: None,
            },
            summary: "I created greeting.txt.".into(),
            anchor: None,
            idempotency_key: Some(format!(
                "{}{}:{}",
                crate::turn_result::KEY_PREFIX,
                agent.session_id,
                ended.unix_timestamp_nanos()
            )),
            requested_by: ReviewActor {
                kind: ActorKind::Agent,
                label: Some("task agent (turn ended)".into()),
            },
            decision: None,
        })
        .await
        .unwrap();
    // The person prompts again; the withdrawal is paused (no tendd task
    // runs here), so the old card is still open and still the newest.
    store
        .apply(&AgentEvent::PromptSubmitted {
            id: agent.clone(),
            prompt: "now commit it".into(),
            at: time::OffsetDateTime::now_utc(),
        })
        .await;
    let user = ReviewActor {
        kind: ActorKind::User,
        label: Some("mac".into()),
    };
    let refused = client
        .review_dispose(&item.id, DispositionKind::Accepted, &user, None)
        .await
        .unwrap_err();
    assert!(refused.to_string().contains("out of date"), "{refused}");
    assert_eq!(
        work_store.lock().await.get(&id).unwrap().metadata.stage,
        WorkStage::InProgress
    );
    let _ = tx.send(());
    handle.await.unwrap();
}

#[tokio::test]
async fn accepting_a_tasks_newest_result_over_ipc_closes_the_task() {
    use crate::review::WorkCloseState;
    use crate::review::{ActorKind, DispositionKind, NewReview, ReviewActor, ReviewTarget};
    use crate::work::{WorkEdit, WorkIdentity, WorkStage};
    let dir = tempdir().unwrap();
    let sock = dir.path().join("tend-accept-done.sock");
    let work_store = Arc::new(tokio::sync::Mutex::new(
        crate::dashboard::work_store::WorkStore::load(Some(dir.path().join("work.json"))),
    ));
    let server = Server::new(sock.clone(), Store::shared()).with_work_store(work_store.clone());
    let (tx, rx) = broadcast::channel(1);
    let handle = tokio::spawn(async move { server.run(rx).await.unwrap() });
    wait_for_socket(&sock).await;
    let client = Client::new(sock);
    assert!(client
        .hello(Duration::from_secs(3))
        .await
        .unwrap()
        .capabilities
        .iter()
        .any(|c| c == crate::work_accept::CAPABILITY));
    let id = WorkIdentity::new("app", "TASK-7");
    client
        .work_edit(
            &id,
            &WorkEdit {
                title: Some("Fix the login".into()),
                stage: Some(WorkStage::Review),
                ..WorkEdit::default()
            },
        )
        .await
        .unwrap();
    let result = |summary: &str| NewReview {
        target: ReviewTarget::Work {
            workspace: "app".into(),
            work: "TASK-7".into(),
            alias: None,
            pipeline_generation: None,
        },
        summary: summary.into(),
        anchor: None,
        idempotency_key: None,
        requested_by: ReviewActor {
            kind: ActorKind::Agent,
            label: Some("claude".into()),
        },
        decision: None,
    };
    let user = ReviewActor {
        kind: ActorKind::User,
        label: Some("mac".into()),
    };
    let first = client.review_create(&result("first try")).await.unwrap();
    let second = client.review_create(&result("second try")).await.unwrap();
    // The older result: accepted, the task stays open.
    let old = client
        .review_dispose(&first.id, DispositionKind::Accepted, &user, None)
        .await
        .unwrap();
    assert_eq!(old.work_close.unwrap().state, WorkCloseState::LeftOpen);
    assert_eq!(
        work_store.lock().await.get(&id).unwrap().metadata.stage,
        WorkStage::Review
    );
    // The newest: the answer says the task is done, and it is.
    let accepted = client
        .review_dispose(&second.id, DispositionKind::Accepted, &user, None)
        .await
        .unwrap();
    assert_eq!(accepted.work_close.unwrap().state, WorkCloseState::Done);
    assert_eq!(
        work_store.lock().await.get(&id).unwrap().metadata.stage,
        WorkStage::Done
    );
    let _ = tx.send(());
    handle.await.unwrap();
}

/// Tend for Mac records Looks Good and Send Back through `review_record`
/// with a summary it derived itself (a first line, a sentence, a cut line,
/// a line built around one) and no flag: tendd classifies the summary
/// against the agent rows' whole stored text, so a summary taken from an
/// external wake is stored flagged and a device reads it generic; an
/// ordinary summary is stored as is.
#[cfg(unix)]
#[tokio::test]
#[allow(clippy::too_many_lines)] // one daemon round trip: wake, ordinary and untraced summaries
async fn a_recorded_summary_derived_from_a_wake_is_classified_by_tendd() {
    use crate::review::{ActorKind, DispositionKind, NewReview, ReviewActor, ReviewTarget};
    let dir = tempdir().unwrap();
    let sock = dir.path().join("tend-review-wake.sock");
    let store = Store::shared();
    let server = Server::new(sock.clone(), store.clone());
    let (tx, rx) = broadcast::channel(1);
    let handle = tokio::spawn(async move { server.run(rx).await.unwrap() });
    wait_for_socket(&sock).await;
    let client = Client::new(sock);
    let wake = format!(
        "[tend] Update on your delegated work\n@muse{}1 new update(s) on your assignment.",
        crate::collaboration::EXTERNAL_NOTICE_MARK
    );
    let agent = AgentId {
        kind: AgentKind::Codex,
        session_id: "review-wake".into(),
        surface: None,
        pane: Some("%7".into()),
        tmux_socket: Some("/nonexistent/review-wake/default".into()),
        cwd: None,
    };
    let now = time::OffsetDateTime::now_utc();
    store
        .apply(&AgentEvent::PromptSubmitted {
            id: agent.clone(),
            prompt: wake.clone(),
            at: now,
        })
        .await;
    let record = |key: &str, summary: &str| NewReview {
        target: ReviewTarget::Session {
            provider: Some("codex".into()),
            session_id: "review-wake".into(),
        },
        summary: summary.into(),
        anchor: None,
        idempotency_key: Some(format!("home:{key}")),
        requested_by: ReviewActor {
            kind: ActorKind::User,
            label: Some("mac".into()),
        },
        decision: None,
    };
    for (key, summary) in [
        ("first-line", "[tend] Update on your delegated work"),
        ("cut", "[tend] Update on your deleg…"),
        (
            "built",
            "codex · mini: [tend] Update on your delegated work",
        ),
    ] {
        let item = client
            .review_record(&record(key, summary), DispositionKind::Accepted, None)
            .await
            .unwrap();
        assert!(!crate::collaboration::stale_external_text(summary));
        assert_eq!(
            item.summary_external,
            Some(crate::review::SummaryExternal::External),
            "{summary}"
        );
        let mut device = item.clone();
        device.hide_external_summary();
        assert_eq!(device.summary, crate::review::GENERIC_HOME_SUMMARY);
        assert_eq!(device.summary_external, None);
    }
    // A summary traced to an ordinary agent text is stored as is; one
    // tendd cannot trace to any agent text it sees is unknown, which a
    // device reads generic too.
    let ordinary = AgentId {
        session_id: "review-plain".into(),
        pane: Some("%8".into()),
        ..agent.clone()
    };
    store
        .apply(&AgentEvent::PromptSubmitted {
            id: ordinary,
            prompt: "port the parser\nand its tests".into(),
            at: now,
        })
        .await;
    let plain = client
        .review_record(
            &record("plain", "port the parser"),
            DispositionKind::Returned,
            Some("more tests"),
        )
        .await
        .unwrap();
    assert_eq!(
        plain.summary_external,
        Some(crate::review::SummaryExternal::Ordinary)
    );
    // A text holding a wake below an ordinary first line: a summary taken
    // from it is external, though that line alone reads as ordinary.
    store
        .apply(&AgentEvent::PromptSubmitted {
            id: AgentId {
                session_id: "review-embedded".into(),
                pane: Some("%9".into()),
                ..agent.clone()
            },
            prompt: format!("checked the build\n{wake}"),
            at: now,
        })
        .await;
    let embedded = client
        .review_record(
            &record("embedded", "checked the build"),
            DispositionKind::Accepted,
            None,
        )
        .await
        .unwrap();
    assert_eq!(
        embedded.summary_external,
        Some(crate::review::SummaryExternal::External)
    );
    // Strong evidence only: an unrelated short text, a text inside the
    // summary, or a piece of a text never makes a summary ordinary.
    for (session, pane, prompt) in [
        ("review-a", "%9", "a"),
        ("review-notes", "%10", "release notes"),
    ] {
        store
            .apply(&AgentEvent::PromptSubmitted {
                id: AgentId {
                    session_id: session.into(),
                    pane: Some(pane.into()),
                    ..agent.clone()
                },
                prompt: prompt.into(),
                at: now,
            })
            .await;
    }
    let piece = client
        .review_record(
            &record("piece", "port the"),
            DispositionKind::Accepted,
            None,
        )
        .await
        .unwrap();
    assert_eq!(
        piece.summary_external,
        Some(crate::review::SummaryExternal::Unknown)
    );
    let untraced = client
        .review_record(
            &record("untraced", "Ship the release notes"),
            DispositionKind::Accepted,
            None,
        )
        .await
        .unwrap();
    assert_eq!(
        untraced.summary_external,
        Some(crate::review::SummaryExternal::Unknown)
    );
    let mut device = untraced.clone();
    device.hide_external_summary();
    assert_eq!(device.summary, crate::review::GENERIC_HOME_SUMMARY);
    assert_eq!(untraced.summary, "Ship the release notes");
    tx.send(()).unwrap();
    handle.await.unwrap();
}

/// A run alias recorded `running` on a pane whose process has since exited
/// (`remain-on-exit` keeps the pane) is not reported as running, and nothing
/// short of that pane's own death changes what is reported.
#[tokio::test]
#[allow(clippy::too_many_lines)] // one server lifetime, scan by scan
async fn a_run_on_an_exited_pane_is_not_reported_running() {
    use crate::backend::HostKind;
    use crate::pipeline_run::{PipelineAliasObservation, PipelineAliasStatus};
    use crate::subject_evidence::{
        HostScan, PaneExit, PaneScan, ScannedPane, ServerAnswer, ServerIncarnation,
    };

    let dir = tempdir().unwrap();
    let sock = dir.path().join("tend-exited-run.sock");
    let store = Store::shared();
    let runs = PipelineRunStore::in_memory();
    let server = Server::new(sock.clone(), store.clone()).with_pipeline_runs(runs.clone());
    let (tx, rx) = broadcast::channel(1);
    let handle = tokio::spawn(async move { server.run(rx).await.unwrap() });
    for _ in 0..50 {
        if sock.exists() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    let identity = WorkIdentity::new("ws", "WORK-1");
    runs.register(PipelineRunRegistration {
        identity: identity.clone(),
        pipeline: "solo".to_string(),
        desired: vec![crate::pipeline::DesiredAgent {
            alias: "impl".to_string(),
            program: "codex".to_string(),
            role: None,
            task: None,
            prompt: None,
            options: Vec::new(),
            direction: None,
            after: Vec::new(),
            purpose: crate::collaboration::LaunchPurpose::Primary,
        }],
        cwd: PathBuf::from("/tmp"),
        window_id: Some("@1".to_string()),
        observed: vec![PipelineAliasObservation {
            alias: "impl".to_string(),
            pane: "%9".to_string(),
            status: PipelineAliasStatus::Running,
        }],
        invalidate: Vec::new(),
    })
    .await
    .unwrap();

    let client = Client::new(sock.clone());
    let scan = |complete: bool, dead: bool, status: i32| {
        let at = time::OffsetDateTime::now_utc();
        PaneScan {
            at,
            hosts: vec![HostScan {
                kind: HostKind::Tmux,
                complete,
                servers: vec![ServerAnswer {
                    endpoint: "default".into(),
                    running: true,
                    incarnation: Some(ServerIncarnation {
                        pid: 7,
                        start_time: u64::try_from(at.unix_timestamp() - 3600).unwrap(),
                    }),
                }],
                panes: vec![ScannedPane {
                    pane_id: "%9".into(),
                    endpoint: Some("default".into()),
                    foreground: "node".into(),
                    dead: Some(dead),
                    exit: dead.then_some(PaneExit::Status(status)),
                    window_id: Some("@1".into()),
                    work_id: Some("WORK-1".into()),
                    agent_alias: Some("impl".into()),
                    agent_process: None,
                    resumed: Vec::new(),
                    unnamed: Vec::new(),
                }],
            }],
            processes_read: true,
            outside: Vec::new(),
            outside_resumed: Vec::new(),
        }
    };
    let mut seen = Vec::new();
    for (complete, dead, status) in [
        (true, false, 0),
        (false, true, 3),
        (true, true, 3),
        (true, true, 0),
        (true, false, 0),
    ] {
        store.record_pane_scan(scan(complete, dead, status)).await;
        let run = client.pipeline_runs().await.unwrap().remove(0);
        seen.push(run.aliases["impl"].status);
        let shown = client.work_record_show(&identity).await.unwrap();
        assert_eq!(shown.run.unwrap(), run);
    }
    assert_eq!(
        seen,
        [
            PipelineAliasStatus::Running,
            PipelineAliasStatus::Running,
            PipelineAliasStatus::Failed,
            PipelineAliasStatus::Blocked,
            PipelineAliasStatus::Running,
        ]
    );
    // Reading never rewrites the durable record.
    assert_eq!(
        runs.get(&identity).await.unwrap().aliases["impl"].status,
        PipelineAliasStatus::Running
    );
    tx.send(()).unwrap();
    handle.await.unwrap();
}

/// A run recorded `running` before this host last started cannot be running:
/// the restart ended every multiplexer server its pane could be on. The
/// answer says so, and the stored record stays as it was.
#[tokio::test]
#[allow(clippy::too_many_lines)] // one server lifetime over one stored file
async fn a_run_from_before_the_last_boot_is_not_reported_running() {
    use crate::backend::HostKind;
    use crate::pipeline_run::{PipelineAliasObservation, PipelineAliasStatus};
    use crate::subject_evidence::{HostScan, PaneScan};

    let dir = tempdir().unwrap();
    let identity = WorkIdentity::new("ws", "WORK-1");
    let mut run = PipelineRunStore::in_memory()
        .register(PipelineRunRegistration {
            identity: identity.clone(),
            pipeline: "solo".to_string(),
            desired: vec![crate::pipeline::DesiredAgent {
                alias: "impl".to_string(),
                program: "codex".to_string(),
                role: None,
                task: None,
                prompt: None,
                options: Vec::new(),
                direction: None,
                after: Vec::new(),
                purpose: crate::collaboration::LaunchPurpose::Primary,
            }],
            cwd: PathBuf::from("/tmp"),
            window_id: Some("@1".to_string()),
            observed: vec![PipelineAliasObservation {
                alias: "impl".to_string(),
                pane: "%9".to_string(),
                status: PipelineAliasStatus::Running,
            }],
            invalidate: Vec::new(),
        })
        .await
        .unwrap();
    run.aliases.get_mut("impl").unwrap().updated_at =
        time::OffsetDateTime::from_unix_timestamp(946_684_800).unwrap();
    let path = dir.path().join("pipeline-runs.json");
    let file = serde_json::json!({"version": 1, "runs": [run]});
    std::fs::write(&path, serde_json::to_vec(&file).unwrap()).unwrap();
    let runs = PipelineRunStore::load(Some(path.clone())).unwrap();
    let before = std::fs::read(&path).unwrap();

    let booted = crate::fleet::local_boot_time().expect("a boot time");
    assert!(booted <= time::OffsetDateTime::now_utc());
    let sock = dir.path().join("tend-before-boot.sock");
    let store = Store::shared();
    store
        .record_pane_scan(PaneScan {
            at: time::OffsetDateTime::now_utc(),
            hosts: vec![HostScan {
                kind: HostKind::Tmux,
                complete: true,
                servers: Vec::new(),
                panes: Vec::new(),
            }],
            processes_read: true,
            outside: Vec::new(),
            outside_resumed: Vec::new(),
        })
        .await;
    let server = Server::new(sock.clone(), store).with_pipeline_runs(runs.clone());
    let (tx, rx) = broadcast::channel(1);
    let handle = tokio::spawn(async move { server.run(rx).await.unwrap() });
    for _ in 0..50 {
        if sock.exists() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    let reported = Client::new(sock).pipeline_runs().await.unwrap().remove(0);
    assert_eq!(reported.aliases["impl"].status, PipelineAliasStatus::Failed);
    assert_eq!(
        runs.get(&identity).await.unwrap().aliases["impl"].status,
        PipelineAliasStatus::Running
    );
    assert_eq!(std::fs::read(&path).unwrap(), before);
    tx.send(()).unwrap();
    handle.await.unwrap();
}
