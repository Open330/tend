use super::*;

/// Every named session must resolve to exactly one live agent; one bad
/// id refuses the batch.
#[test]
fn purpose_promotion_requires_exact_live_sessions() {
    let topology = promote_topology(&[
        ("rmux:%5", "worker"),
        ("rmux:%6", "twin"),
        ("rmux:%7", "twin"),
    ]);
    let ids = |ids: &[&str]| ids.iter().map(|id| (*id).to_string()).collect::<Vec<_>>();
    let targets = promote_purpose_targets(&topology, &ids(&["worker"])).unwrap();
    assert_eq!(targets.len(), 1);
    assert_eq!(targets[0].pane, "rmux:%5");
    for bad in [ids(&["worker", "missing"]), ids(&["twin"]), ids(&[])] {
        assert!(promote_purpose_targets(&topology, &bad).is_err(), "{bad:?}");
    }
}

#[test]
fn decode_agents_surfaces_a_refusal_instead_of_an_empty_registry() {
    // The regression this guards: an `ok:false` response carries no
    // `agents` array, and the lenient decoder read that absence as "no
    // agents". A refusal must not be able to impersonate an answer.
    let resp = serde_json::json!({ "ok": false, "error": "store unavailable" });
    let error = decode_agents(&resp).expect_err("a refusal must not decode as agents");
    assert!(
        matches!(&error, RuntimeError::Daemon(message) if message == "store unavailable"),
        "expected the daemon's own message, got: {error}"
    );
}

#[test]
fn decode_agents_explains_a_protocol_mismatch() {
    // Two bare version numbers do not tell the reader which half is stale
    // or what to do about it, and a mixed install answers this to every
    // single call — so this is the one refusal that earns a hint.
    let resp = serde_json::json!({
        "ok": false,
        "error": "protocol mismatch: server=4 client=5",
    });
    let error = decode_agents(&resp).expect_err("a mismatch must not decode as agents");
    let message = error.to_string();
    assert!(
        message.contains("protocol mismatch: server=4 client=5"),
        "{message}"
    );
    assert!(message.contains("older than this CLI"), "{message}");
    // The remedy has to be the one that actually works from any install:
    // the fresh binary is already on disk, only the process is stale.
    assert!(message.contains("tend daemon restart"), "{message}");
}

#[test]
fn a_refusal_names_the_protocol_to_step_down_to() {
    // The exact sentence an out-of-range daemon returns. Parsing its upper
    // bound is what lets `hello` reach a daemon too old to answer at this
    // build's protocol — the daemon a caller most needs to restart.
    assert_eq!(
        server_protocol_ceiling(Some("unsupported protocol: server supports [1,4] client=6")),
        Some(4)
    );
}

#[test]
fn only_an_out_of_range_refusal_offers_a_ceiling() {
    // A protocol mismatch is a different failure with a different remedy,
    // and re-asking at a parsed-out number would be guessing.
    assert_eq!(
        server_protocol_ceiling(Some("protocol mismatch: server=4 client=6")),
        None
    );
    assert_eq!(server_protocol_ceiling(None), None);
    assert_eq!(
        server_protocol_ceiling(Some("unsupported protocol: mangled")),
        None
    );
}

#[test]
fn hello_reports_no_skew_against_a_matching_daemon() {
    let hello = Hello {
        collaboration_error: None,
        capabilities: Vec::new(),
        generation: None,
        boot_id: None,
        protocol: PROTOCOL_VERSION,
        version: Some(env!("CARGO_PKG_VERSION").to_string()),
    };
    assert_eq!(hello.version_skew(), None);
}

#[test]
fn hello_reports_skew_against_a_different_build() {
    // The case protocol negotiation cannot see: both halves speak the same
    // wire format, and the daemon is still months of logic behind.
    let hello = Hello {
        collaboration_error: None,
        capabilities: Vec::new(),
        generation: None,
        boot_id: None,
        protocol: PROTOCOL_VERSION,
        version: Some("0.0.1-ancient".to_string()),
    };
    let skew = hello.version_skew().expect("a differing build is skew");
    assert_eq!(skew.daemon.as_deref(), Some("0.0.1-ancient"));
    assert_eq!(skew.client, env!("CARGO_PKG_VERSION"));
    let described = skew.to_string();
    assert!(described.contains("0.0.1-ancient"), "{described}");
    assert!(described.contains("tend daemon restart"), "{described}");
}

#[test]
fn hello_treats_a_silent_daemon_as_skewed() {
    // A daemon old enough to predate the `version` field has, by that fact
    // alone, established that it is older than this client.
    let hello = Hello {
        collaboration_error: None,
        capabilities: Vec::new(),
        generation: None,
        boot_id: None,
        protocol: PROTOCOL_VERSION,
        version: None,
    };
    let skew = hello.version_skew().expect("a silent daemon is skew");
    assert_eq!(skew.daemon, None);
    assert_eq!(skew.daemon_label(), "an older build");
}

#[test]
fn decode_agents_keeps_a_genuinely_empty_registry_empty() {
    // The other half of the distinction: a successful response really can
    // carry no agents, and that must still read as none rather than as an
    // error. Both the explicit empty array and an absent field count.
    assert!(
        decode_agents(&serde_json::json!({ "ok": true, "agents": [] }))
            .expect("an empty registry is a valid answer")
            .is_empty()
    );
    assert!(decode_agents(&serde_json::json!({ "ok": true }))
        .expect("an absent agents field is a valid answer")
        .is_empty());
}

#[test]
fn response_error_falls_back_when_the_daemon_sends_no_message() {
    let error = response_error(&serde_json::json!({ "ok": false }));
    assert_eq!(error.to_string(), "request failed");
}

#[tokio::test]
async fn agent_directory_round_trip_shares_cache_across_clients_and_refreshes_on_demand() {
    let dir = tempdir().unwrap();
    let socket = dir.path().join("directory.sock");
    let store = Store::shared();
    add_collaboration_agent(&store, "%1", "lookup-session", AgentKind::ClaudeCode).await;
    let counting =
        CountingPaneBackend::new(HostKind::Tmux, vec![collaboration_test_pane("%1", "0")]);
    let backend: SharedBackend = counting.clone();
    let server = Server::new(socket.clone(), store).with_backends(vec![backend]);
    let (shutdown, rx) = broadcast::channel(1);
    let serving = tokio::spawn(async move { server.run(rx).await.unwrap() });
    wait_for_socket(&socket).await;
    let first = Client::new(socket.clone());
    let second = Client::new(socket);
    let a = first
        .agent_find("lookup-session", 10, &[], false)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(a.total, 1);
    assert!(!a.freshness.unwrap().reused_index);
    let b = second
        .agent_find("lookup-session", 10, &[], false)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(b.total, 1);
    assert!(b.freshness.unwrap().reused_index);
    assert_eq!(counting.counts(), (1, 0, 0));
    second
        .agent_find("lookup-session", 10, &[], true)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(counting.counts(), (2, 0, 0));
    shutdown.send(()).unwrap();
    serving.await.unwrap();
}

#[tokio::test]
async fn filtered_expiry_downgrade_between_connections_never_becomes_broad_expiry() {
    let dir = tempdir().unwrap();
    let socket = dir.path().join("expiry-downgrade.sock");
    let listener = crate::transport::Listener::bind(&socket).unwrap();
    let server = tokio::spawn(async move {
        let stream = listener.accept().await.unwrap();
        let mut first = BufReader::new(stream);
        for _ in 0..2 {
            let mut line = String::new();
            first.read_line(&mut line).await.unwrap();
            assert_eq!(
                serde_json::from_str::<serde_json::Value>(&line).unwrap()["kind"],
                "hello"
            );
            first.get_mut().write_all(b"{\"ok\":true,\"protocol\":6,\"capabilities\":[\"collaboration_expire_filtered_v2\"]}\n").await.unwrap();
        }
        let stream = listener.accept().await.unwrap();
        let mut old = BufReader::new(stream);
        let mut line = String::new();
        old.read_line(&mut line).await.unwrap();
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&line).unwrap()["kind"],
            "hello"
        );
        old.get_mut()
            .write_all(
                b"{\"ok\":true,\"protocol\":6,\"capabilities\":[\"collaboration_expire_v1\"]}\n",
            )
            .await
            .unwrap();
        line.clear();
        if old.read_line(&mut line).await.unwrap() == 0 {
            return;
        }
        let request: serde_json::Value = serde_json::from_str(&line).unwrap();
        assert_eq!(
            request["kind"], "collaboration_expire_filtered",
            "a legacy daemon must never receive its broad expiry operation"
        );
        old.get_mut()
            .write_all(
                b"{\"ok\":false,\"error\":\"unknown variant collaboration_expire_filtered\"}\n",
            )
            .await
            .unwrap();
    });
    let result = Client::new(socket)
        .collaboration_expire_filtered(86400, false, true, Some("quiet-notice"))
        .await;
    assert!(result.is_err());
    server.await.unwrap();
}

#[tokio::test]
async fn filtered_expiry_refuses_legacy_daemon_before_any_mutation() {
    for (dry_run, quiet_only, request_id) in [
        (true, true, Some("notice")),
        (false, true, Some("notice")),
        (true, false, None),
        (false, false, None),
        (false, false, Some("notice")),
    ] {
        let dir = tempdir().unwrap();
        let socket = dir.path().join("legacy-expiry.sock");
        let listener = crate::transport::Listener::bind(&socket).unwrap();
        let server = tokio::spawn(async move {
            let stream = listener.accept().await.unwrap();
            let mut reader = BufReader::new(stream);
            for _ in 0..2 {
                let mut line = String::new();
                reader.read_line(&mut line).await.unwrap();
                assert_eq!(
                    serde_json::from_str::<serde_json::Value>(&line).unwrap()["kind"],
                    "hello"
                );
                reader.get_mut().write_all(b"{\"ok\":true,\"protocol\":6,\"capabilities\":[\"collaboration_expire_v1\",\"collaboration_expire_filtered_v1\"]}\n").await.unwrap();
            }
            assert!(
                tokio::time::timeout(Duration::from_millis(100), listener.accept())
                    .await
                    .is_err(),
                "must not fall back to broad expiry"
            );
        });
        let result = Client::new(socket)
            .collaboration_expire_filtered(86400, dry_run, quiet_only, request_id)
            .await;
        assert!(result
            .unwrap_err()
            .to_string()
            .contains("lacks filtered expiry"));
        server.await.unwrap();
    }
}

#[tokio::test]
async fn bounded_fleet_claim_refuses_legacy_daemon_before_any_claim() {
    let dir = tempdir().unwrap();
    let socket = dir.path().join("legacy-claim.sock");
    let listener = crate::transport::Listener::bind(&socket).unwrap();
    let server = tokio::spawn(async move {
        let stream = listener.accept().await.unwrap();
        let mut reader = BufReader::new(stream);
        let mut line = String::new();
        // Client::hello first negotiates, then requests the hello view on
        // the same connection. Neither frame may turn into a claim.
        for _ in 0..2 {
            line.clear();
            reader.read_line(&mut line).await.unwrap();
            assert_eq!(
                serde_json::from_str::<serde_json::Value>(&line).unwrap()["kind"],
                "hello"
            );
            reader
                .get_mut()
                .write_all(
                    b"{\"ok\":true,\"protocol\":6,\"capabilities\":[\"collaboration_mailbox\"]}\n",
                )
                .await
                .unwrap();
        }
        assert!(
            tokio::time::timeout(Duration::from_millis(100), listener.accept())
                .await
                .is_err(),
            "an old daemon must not receive an unbounded fallback claim"
        );
    });
    let origin = CollaborationOrigin {
        exact_session: false,
        pane: "%1".into(),
        socket: None,
        console: false,
        agent_session_id: None,
    };
    let result = Client::new(socket)
        .collaboration_claim_recent_mailbox(&origin)
        .await;
    assert!(result
        .unwrap_err()
        .to_string()
        .contains("bounded Fleet inbox claims"));
    server.await.unwrap();
}

/// A daemon without the hold list is told apart by its hello, and is never
/// sent the kind it lacks.
#[tokio::test]
async fn listing_holds_asks_an_older_daemon_nothing_but_hello() {
    let dir = tempdir().unwrap();
    let socket = dir.path().join("legacy-holds.sock");
    let listener = crate::transport::Listener::bind(&socket).unwrap();
    let server = tokio::spawn(async move {
        let stream = listener.accept().await.unwrap();
        let mut reader = BufReader::new(stream);
        let mut line = String::new();
        // The two frames of one `hello`, as in the claim test above.
        for _ in 0..2 {
            line.clear();
            reader.read_line(&mut line).await.unwrap();
            assert_eq!(
                serde_json::from_str::<serde_json::Value>(&line).unwrap()["kind"],
                "hello"
            );
            reader
                .get_mut()
                .write_all(
                    b"{\"ok\":true,\"protocol\":6,\"capabilities\":[\"collaboration_hold_review_v1\"]}\n",
                )
                .await
                .unwrap();
        }
        assert!(
            tokio::time::timeout(Duration::from_millis(100), listener.accept())
                .await
                .is_err(),
            "an older daemon must not receive collaboration_hold_list"
        );
    });
    let operator = CollaborationOrigin {
        exact_session: false,
        pane: String::new(),
        socket: None,
        console: true,
        agent_session_id: None,
    };
    let holds = Client::new(socket)
        .collaboration_stale_holds(&operator, 86_400)
        .await
        .unwrap();
    assert_eq!(holds, None);
    server.await.unwrap();
}

#[tokio::test]
async fn fleet_recent_mailbox_bounds_transfer_without_losing_full_contracts() {
    let dir = tempdir().unwrap();
    let socket = dir.path().join("recent-mailbox.sock");
    let store = Store::shared();
    add_collaboration_agent(&store, "%1", "caller", AgentKind::Codex).await;
    add_collaboration_agent(&store, "%2", "peer", AgentKind::ClaudeCode).await;
    let backend: SharedBackend = CountingPaneBackend::new(
        HostKind::Tmux,
        vec![
            collaboration_test_pane("%1", "0"),
            collaboration_test_pane("%2", "1"),
        ],
    );
    let mailbox = CollaborationStore::in_memory(CollaborationOptions::default());
    let server = Server::new(socket.clone(), store)
        .with_backends(vec![backend])
        .with_collaboration(mailbox.clone());
    let (shutdown, rx) = broadcast::channel(1);
    let serving = tokio::spawn(async move { server.run(rx).await.unwrap() });
    wait_for_socket(&socket).await;
    let client = Client::new(socket);
    let origin = CollaborationOrigin {
        exact_session: false,
        pane: "%1".into(),
        socket: Some("default".into()),
        console: false,
        agent_session_id: None,
    };
    let context = client.collaboration_context(&origin).await.unwrap();
    for index in 0..80 {
        mailbox
            .create(
                context.current.clone(),
                context.peers[0].clone(),
                collaboration::NewRequest {
                    kind: collaboration::RequestKind::Task,
                    work_mode: collaboration::WorkMode::Execute,
                    body: format!("full instructions {index}: {}", "x".repeat(1024)),
                    paths: vec!["src/allowed.rs".into()],
                    ..Default::default()
                },
            )
            .await
            .unwrap();
    }
    let expected = mailbox
        .list_for(&context.current, RequestMailbox::Sent, MailboxScope::Caller)
        .await
        .unwrap();
    let recent = client
        .collaboration_recent_mailbox(&origin, RequestMailbox::Sent)
        .await
        .unwrap();
    assert_eq!(recent.len(), crate::fleet::FLEET_MAILBOX_REQUEST_LIMIT);
    assert_eq!(
        recent,
        expected[..crate::fleet::FLEET_MAILBOX_REQUEST_LIMIT]
    );
    assert_eq!(recent[0].paths, ["src/allowed.rs"]);
    assert_eq!(recent[0].work_mode, collaboration::WorkMode::Execute);
    assert!(recent[0].body.len() > 1024);
    for index in 0..40 {
        mailbox
            .create(
                collaboration::Participant::console(context.current.room.clone()),
                context.current.clone(),
                collaboration::NewRequest {
                    body: format!("operator request {index}"),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
    }
    let claimed = client
        .collaboration_claim_recent_mailbox(&origin)
        .await
        .unwrap();
    let delivered = FleetCommandResult::collaboration_mailbox(claimed, Vec::new());
    assert_eq!(
        delivered.collaboration_incoming.len(),
        crate::fleet::FLEET_MAILBOX_REQUEST_LIMIT
    );
    let pending = mailbox
        .list_for(
            &context.current,
            RequestMailbox::Incoming,
            MailboxScope::Caller,
        )
        .await
        .unwrap();
    assert_eq!(
        pending
            .iter()
            .filter(|r| r.status == collaboration::RequestStatus::Queued)
            .count(),
        8,
        "a capped Fleet response must not claim requests it cannot return"
    );
    shutdown.send(()).unwrap();
    serving.await.unwrap();
}

#[tokio::test]
#[allow(clippy::too_many_lines)] // one live IPC fixture checks authorization, paging and measured wire cost
async fn summary_queries_enforce_scope_and_account_for_the_complete_request_line() {
    let dir = tempdir().unwrap();
    let socket = dir.path().join("summary-query.sock");
    let store = Store::shared();
    add_collaboration_agent(&store, "%1", "caller", AgentKind::Codex).await;
    let backend: SharedBackend =
        CountingPaneBackend::new(HostKind::Tmux, vec![collaboration_test_pane("%1", "0")]);
    let mailbox = CollaborationStore::in_memory(CollaborationOptions::default());
    let audit = CollaborationAuditLog::in_memory();
    let server = Server::new(socket.clone(), store)
        .with_backends(vec![backend])
        .with_collaboration(mailbox.clone())
        .with_collaboration_audit(audit.clone());
    let (shutdown, rx) = broadcast::channel(1);
    let serving = tokio::spawn(async move { server.run(rx).await.unwrap() });
    wait_for_socket(&socket).await;
    let client = Client::new(socket.clone());
    let origin = CollaborationOrigin {
        pane: "%1".into(),
        socket: Some("default".into()),
        console: true,
        agent_session_id: None,
        exact_session: false,
    };
    let context = client.collaboration_context(&origin).await.unwrap();
    let request = mailbox
        .create(
            context.peers[0].clone(),
            context.current.clone(),
            collaboration::NewRequest {
                body: "한글 요청".into(),
                kind: collaboration::RequestKind::Question,
                human_action: Some(collaboration::HumanAction::Choice),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let mut fixtures = vec![request.clone()];
    for _ in 0..64 {
        fixtures.push(
            mailbox
                .create(
                    context.peers[0].clone(),
                    context.peers[0].clone(),
                    collaboration::NewRequest {
                        body: "large instruction body ".repeat(512),
                        ..Default::default()
                    },
                )
                .await
                .unwrap(),
        );
    }
    let counts = client
        .collaboration_open_counts(&origin, MailboxScope::All)
        .await
        .unwrap();
    assert_eq!(
        counts,
        collaboration::CollaborationOpenCounts::from_requests(&fixtures)
    );
    let agent = CollaborationOrigin {
        console: false,
        ..origin.clone()
    };
    assert!(client
        .collaboration_open_counts(&agent, MailboxScope::All)
        .await
        .is_err());
    for status in [
        collaboration::RequestStatus::Queued,
        collaboration::RequestStatus::Claimed,
    ] {
        client
            .collaboration_query_view(
                &origin,
                RequestMailbox::All,
                MailboxScope::All,
                &collaboration::CollaborationQuery {
                    status: Some(status),
                    limit: Some(500),
                    ..Default::default()
                },
                0,
                collaboration::CollaborationReadView::Metadata,
            )
            .await
            .unwrap();
    }
    let raw = format!(
        "  {} \n",
        serde_json::json!({
            "protocol":PROTOCOL_VERSION, "kind":"collaboration_list", "origin":origin,
            "mailbox":"all", "scope":"all", "metadata_only":true,
            "query":{"human_only":true,"search":"한글","search_bodies":true,"limit":1}
        })
    );
    let mut stream = crate::transport::Stream::connect(&socket).await.unwrap();
    stream.write_all(raw.as_bytes()).await.unwrap();
    let mut reader = tokio::io::BufReader::new(stream);
    let mut line = String::new();
    reader.read_line(&mut line).await.unwrap();
    let response: serde_json::Value = serde_json::from_str(&line).unwrap();
    assert_eq!(response["ok"], true);
    assert_eq!(response["collaboration_page"]["total"], 1);
    assert_eq!(response["collaboration_page"]["requests"][0]["body"], "");
    let entries = audit.entries().await;
    let entry = entries
        .iter()
        .rev()
        .find(|entry| entry.operation == CollaborationAuditOperation::List)
        .unwrap();
    assert_eq!(entry.request_bytes, Some(raw.len()));
    assert_eq!(entry.response_bytes, Some(line.len()));
    assert_eq!(entry.response_body_bytes, Some(0));
    let lists: Vec<_> = entries
        .iter()
        .filter(|entry| entry.operation == CollaborationAuditOperation::List)
        .collect();
    let baseline: usize = lists[..2]
        .iter()
        .map(|entry| entry.response_bytes.unwrap())
        .sum();
    let summary_bytes = entries
        .iter()
        .find(|entry| entry.operation == CollaborationAuditOperation::Counts && entry.ok)
        .unwrap()
        .response_bytes
        .unwrap();
    assert!(baseline > summary_bytes * 10);
    assert!(baseline > line.len() * 10);
    if let Ok(path) = std::env::var("TEND_QUERY_COST_REPORT") {
        std::fs::write(path, serde_json::to_vec_pretty(&serde_json::json!({
                "scope":"real IPC response lines on synthetic requests; excludes hello exchanges; not model tokens",
                "open_requests": fixtures.len(), "legacy_list_calls":2, "legacy_metadata_response_bytes":baseline,
                "counts_calls":1, "counts_response_bytes":summary_bytes,
                "human_calls":1, "human_response_bytes":line.len(),
                "projected_body_bytes":0, "extra_body_ratio":null,
                "human_request_wire_bytes":raw.len(),
            })).unwrap()).unwrap();
    }
    shutdown.send(()).unwrap();
    serving.await.unwrap();
}

#[tokio::test]
#[allow(clippy::too_many_lines)] // one real IPC lifecycle with byte accounting and cache invalidation
async fn conditional_mailbox_reuses_legacy_display_rows_but_never_resends_bodies_or_skips_scope() {
    let dir = tempdir().unwrap();
    let socket = dir.path().join("conditional-mailbox.sock");
    let store = Store::shared();
    add_collaboration_agent(&store, "%1", "caller", AgentKind::Codex).await;
    add_collaboration_agent(&store, "%2", "peer", AgentKind::ClaudeCode).await;
    let backend: SharedBackend = CountingPaneBackend::new(
        HostKind::Tmux,
        vec![
            collaboration_test_pane("%1", "0"),
            collaboration_test_pane("%2", "1"),
        ],
    );
    let mailbox = CollaborationStore::in_memory(CollaborationOptions::default());
    let audit = CollaborationAuditLog::in_memory();
    let server = Server::new(socket.clone(), store)
        .with_backends(vec![backend])
        .with_collaboration(mailbox.clone())
        .with_collaboration_audit(audit.clone());
    let (shutdown, rx) = broadcast::channel(1);
    let serving = tokio::spawn(async move { server.run(rx).await.unwrap() });
    wait_for_socket(&socket).await;
    let client = Client::new(socket).with_mailbox_compat_cache();
    let origin = CollaborationOrigin {
        pane: "%1".into(),
        socket: Some("default".into()),
        console: true,
        agent_session_id: None,
        exact_session: false,
    };
    let context = client.collaboration_context(&origin).await.unwrap();
    let body = "한글\n\"".repeat(1000);
    let request = mailbox
        .create(
            context.current.clone(),
            context.peers[0].clone(),
            collaboration::NewRequest {
                body: body.clone(),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let first = client
        .collaboration_mailbox_snapshot(&origin, true, None)
        .await
        .unwrap();
    assert_eq!(first.sent[0].body, body);
    let cached = client
        .collaboration_mailbox_snapshot(&origin, true, None)
        .await
        .unwrap();
    assert!(
        !cached.unchanged,
        "legacy callers still receive their existing full display contract"
    );
    assert_eq!(cached.sent, first.sent);
    let hit = client
        .collaboration_mailbox_snapshot(&origin, true, first.token.as_deref())
        .await
        .unwrap();
    assert!(hit.unchanged && hit.sent.is_empty());
    let agent = CollaborationOrigin {
        console: false,
        ..origin.clone()
    };
    assert!(client
        .collaboration_mailbox_snapshot(&agent, true, first.token.as_deref())
        .await
        .is_err());
    mailbox
        .update_request(&context.current, &request.id, "changed guidance".into())
        .await
        .unwrap();
    let fresh = client
        .collaboration_mailbox_snapshot(&origin, true, first.token.as_deref())
        .await
        .unwrap();
    assert!(!fresh.unchanged);
    assert_eq!(fresh.sent[0].updates[0].body, "changed guidance");
    let entries = audit.entries().await;
    let reads: Vec<_> = entries
        .iter()
        .filter(|e| e.operation == CollaborationAuditOperation::List && e.ok)
        .collect();
    assert_eq!(reads.len(), 4);
    assert_eq!(reads[0].response_body_bytes, Some(body.len()));
    let encoded = serde_json::to_vec(&body).unwrap().len() - 2;
    assert_eq!(reads[0].response_body_json_bytes, Some(encoded));
    assert_eq!(
        reads[0].response_extra_bytes,
        Some(reads[0].response_bytes.unwrap() - body.len())
    );
    assert_eq!(reads[0].conditional_unchanged, Some(false));
    assert_eq!(reads[1].conditional_unchanged, Some(true));
    assert_eq!(reads[3].conditional_unchanged, Some(false));
    assert_eq!(reads[1].response_body_bytes, Some(0));
    assert!(reads[1].response_bytes.unwrap() < 300);
    assert!(reads[0].response_bytes.unwrap() > reads[1].response_bytes.unwrap() * 20);
    assert_eq!(
        reads[3].response_body_bytes,
        Some(body.len() + "changed guidance".len())
    );
    assert!(!serde_json::to_string(&entries)
        .unwrap()
        .contains("changed guidance"));
    shutdown.send(()).unwrap();
    serving.await.unwrap();
}

/// The ledger records a `decision_queue` read's conditional outcome only when
/// the caller sent a validator: matched, changed, or absent for a plain read.
#[tokio::test]
async fn conditional_decision_queue_reads_audit_their_real_outcome() {
    let dir = tempdir().unwrap();
    let socket = dir.path().join("conditional-queue.sock");
    let audit = CollaborationAuditLog::in_memory();
    let server = Server::new(socket.clone(), Store::shared())
        .with_collaboration(CollaborationStore::in_memory(
            CollaborationOptions::default(),
        ))
        .with_collaboration_audit(audit.clone());
    let (shutdown, rx) = broadcast::channel(1);
    let serving = tokio::spawn(async move { server.run(rx).await.unwrap() });
    wait_for_socket(&socket).await;
    let add_review = |session: &'static str| {
        let socket = socket.clone();
        async move {
            let reply = raw_call(
                &socket,
                &serde_json::json!({
                    "protocol": PROTOCOL_VERSION, "kind": "review_create", "review": {
                        "target": {"kind": "session", "session_id": session},
                        "summary": "Review the queue change",
                        "requested_by": {"kind": "agent"},
                    },
                }),
            )
            .await;
            assert_eq!(reply["ok"], true, "{reply}");
        }
    };
    // One read and the ledger line it left. Flushing after each read keeps
    // the console's repeated reads from being coalesced into one line.
    let read = |held: Option<String>| {
        let (socket, audit) = (socket.clone(), audit.clone());
        async move {
            let mut request = serde_json::json!({
                "protocol": PROTOCOL_VERSION, "kind": "decision_queue", "limit": 10,
                "origin": crate::decision_queue::operator_origin(),
            });
            if let Some(held) = held {
                request["if_unchanged"] = held.into();
            }
            let before = audit.entries().await.len();
            let reply = raw_call(&socket, &request).await;
            assert_eq!(reply["ok"], true, "{reply}");
            audit.flush().await;
            let mut entries = audit.entries().await;
            assert_eq!(entries.len(), before + 1);
            let entry = entries.pop().unwrap();
            assert_eq!(entry.operation, CollaborationAuditOperation::DecisionQueue);
            (reply, entry.conditional_unchanged)
        }
    };
    add_review("s1").await;

    let (plain, outcome) = read(None).await;
    assert!(plain["decision_queue"].is_object());
    assert_eq!(outcome, None, "a plain read is not a conditional miss");

    let (stale, outcome) = read(Some("dq1:stale".into())).await;
    assert!(stale["decision_queue"].is_object());
    assert_eq!(outcome, Some(false));
    let token = stale["decision_queue_token"].as_str().unwrap().to_owned();

    let (hit, outcome) = read(Some(token.clone())).await;
    assert_eq!(hit["decision_queue_unchanged"], true);
    assert!(hit.get("decision_queue").is_none());
    assert_eq!(outcome, Some(true));

    add_review("s2").await;
    let (changed, outcome) = read(Some(token.clone())).await;
    assert!(changed["decision_queue"].is_object());
    assert_ne!(changed["decision_queue_token"], token);
    assert_eq!(outcome, Some(false));

    let (_, outcome) = read(None).await;
    assert_eq!(outcome, None);
    shutdown.send(()).unwrap();
    serving.await.unwrap();
}

/// Interleaved console reads of different views leave one ledger line per
/// filter, each with its own conditional counts; an omitted filter is the
/// explicit `include`, and a pane's read leaves no line. The filter is the
/// only thing the line learns about the view: no card text.
#[tokio::test]
async fn console_queue_reads_audit_each_filter_apart() {
    use crate::collaboration::ExternalCards;
    let dir = tempdir().unwrap();
    let socket = dir.path().join("queue-filter.sock");
    let audit = CollaborationAuditLog::in_memory();
    let server = Server::new(socket.clone(), Store::shared())
        .with_collaboration(CollaborationStore::in_memory(
            CollaborationOptions::default(),
        ))
        .with_collaboration_audit(audit.clone());
    let (shutdown, rx) = broadcast::channel(1);
    let serving = tokio::spawn(async move { server.run(rx).await.unwrap() });
    wait_for_socket(&socket).await;
    let summary = "Review the filter change";
    let created = raw_call(
        &socket,
        &serde_json::json!({
            "protocol": PROTOCOL_VERSION, "kind": "review_create", "review": {
                "target": {"kind": "session", "session_id": "s1"},
                "summary": summary,
                "requested_by": {"kind": "agent"},
            },
        }),
    )
    .await;
    assert_eq!(created["ok"], true, "{created}");
    let read = |console: bool, external: Option<&'static str>, held: String| {
        let socket = socket.clone();
        async move {
            let origin = if console {
                serde_json::json!(crate::decision_queue::operator_origin())
            } else {
                serde_json::json!({"pane": "%1", "console": false})
            };
            let mut request = serde_json::json!({
                "protocol": PROTOCOL_VERSION, "kind": "decision_queue", "limit": 10,
                "origin": origin, "if_unchanged": held,
            });
            if let Some(external) = external {
                request["external"] = external.into();
            }
            let reply = raw_call(&socket, &request).await;
            assert_eq!(reply["ok"], true, "{reply}");
            reply
        }
    };
    let stale = || "dq1:stale".to_owned();

    let first = read(true, None, stale()).await;
    let token = first["decision_queue_token"].as_str().unwrap().to_owned();
    for external in ["hide", "only", "ordinary"] {
        read(true, Some(external), stale()).await;
        read(false, Some(external), stale()).await;
    }
    let hit = read(true, Some("include"), token).await;
    assert_eq!(hit["decision_queue_unchanged"], true, "{hit}");
    read(false, None, stale()).await;

    audit.flush().await;
    let entries = audit.entries().await;
    assert_eq!(entries.len(), 4, "{entries:?}");
    let line = |filter| {
        entries
            .iter()
            .find(|entry| entry.decision_filter == Some(filter))
            .unwrap()
    };
    let include = line(ExternalCards::Include);
    assert_eq!(include.coalesced_reads, Some(2));
    assert_eq!(include.conditional_samples, Some(2));
    assert_eq!(include.conditional_hits, Some(1));
    for filter in [
        ExternalCards::Hide,
        ExternalCards::Only,
        ExternalCards::Ordinary,
    ] {
        let single = line(filter);
        assert_eq!(single.coalesced_reads, None, "{filter:?}");
        assert_eq!(single.conditional_unchanged, Some(false), "{filter:?}");
    }
    for entry in &entries {
        assert_eq!(entry.operation, CollaborationAuditOperation::DecisionQueue);
        assert!(entry.represented_origin.console);
        assert!(!serde_json::to_string(entry).unwrap().contains(summary));
    }
    shutdown.send(()).unwrap();
    serving.await.unwrap();
}

#[tokio::test]
async fn retirement_ipc_requires_operator_origin_and_previews_before_commit() {
    let dir = tempdir().unwrap();
    let socket = dir.path().join("retire.sock");
    let store = Store::shared();
    add_collaboration_agent(&store, "%1", "caller", AgentKind::Codex).await;
    add_collaboration_agent(&store, "%2", "peer", AgentKind::ClaudeCode).await;
    let backend: SharedBackend = CountingPaneBackend::new(
        HostKind::Tmux,
        vec![
            collaboration_test_pane("%1", "0"),
            collaboration_test_pane("%2", "1"),
        ],
    );
    let mailbox = CollaborationStore::in_memory(CollaborationOptions::default());
    let server = Server::new(socket.clone(), store.clone())
        .with_backends(vec![backend])
        .with_collaboration(mailbox.clone());
    let (shutdown, rx) = broadcast::channel(1);
    let serving = tokio::spawn(async move { server.run(rx).await.unwrap() });
    wait_for_socket(&socket).await;
    let client = Client::new(socket);
    let origin = CollaborationOrigin {
        pane: "%1".into(),
        socket: Some("default".into()),
        console: false,
        agent_session_id: None,
        exact_session: false,
    };
    let context = client.collaboration_context(&origin).await.unwrap();
    let request = mailbox
        .create(
            context.current.clone(),
            context.peers[0].clone(),
            collaboration::NewRequest {
                body: "retire exact interrupted review".into(),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let mut agents = store.snapshot().await;
    for agent in &mut agents {
        if agent.session_id == "peer" {
            agent.state = crate::AgentState::Stopped;
        }
    }
    mailbox.reconcile_peer_interruptions(&agents).await.unwrap();
    assert!(client
        .collaboration_retire(&origin, &request.id, "withdrawn", "update:2", false)
        .await
        .is_err());
    let operator = CollaborationOrigin {
        console: true,
        agent_session_id: None,
        ..origin.clone()
    };
    let preview = client
        .collaboration_retire(&operator, &request.id, "withdrawn", "update:2", true)
        .await
        .unwrap();
    assert!(preview.retirement.is_some());
    assert!(!mailbox
        .list_for(&context.current, RequestMailbox::Sent, MailboxScope::Caller)
        .await
        .unwrap()[0]
        .status
        .is_terminal());
    let retired = client
        .collaboration_retire(&operator, &request.id, "withdrawn", "update:2", false)
        .await
        .unwrap();
    assert_eq!(retired.status, collaboration::RequestStatus::Cancelled);
    assert!(retired.reply.is_none());
    assert_eq!(retired.body, request.body);
    assert_eq!(
        client
            .collaboration_retire(&operator, &request.id, "withdrawn", "update:2", false)
            .await
            .unwrap(),
        retired
    );
    shutdown.send(()).unwrap();
    serving.await.unwrap();
}

/// Orphaned reports are previewed and closed only by the operator console:
/// the report of a sender that is there is kept, that of a gone one closed.
#[tokio::test]
#[allow(clippy::too_many_lines)] // one mailbox: refused, kept, changed, then closed
async fn only_the_operator_closes_orphans_and_a_live_senders_report_is_kept() {
    use collaboration::orphan_reports::tests::{agent, scan};
    let dir = tempdir().unwrap();
    let socket = dir.path().join("orphans.sock");
    let store = Store::shared();
    add_collaboration_agent(&store, "%1", "caller", AgentKind::Codex).await;
    add_collaboration_agent(&store, "%2", "peer", AgentKind::ClaudeCode).await;
    let backend: SharedBackend = CountingPaneBackend::new(
        HostKind::Tmux,
        vec![
            collaboration_test_pane("%1", "0"),
            collaboration_test_pane("%2", "1"),
        ],
    );
    let mailbox = CollaborationStore::in_memory(CollaborationOptions::default());
    let activity = dir.path().join("activity.ndjson");
    crate::activity::append_entry(
        &activity,
        &crate::ActivityEntry::StateTransition(crate::activity::StateTransitionEntry::new(
            crate::activity::StateTransitionInput {
                at: time::OffsetDateTime::now_utc() - time::Duration::days(2),
                kind: AgentKind::ClaudeCode,
                session_id: "someone".into(),
                pane: None,
                session_name: None,
                cwd: None,
                from: crate::AgentState::Working,
                to: crate::AgentState::Idle,
                state_entered_at: None,
            },
        )),
    )
    .await
    .unwrap();
    let server = Server::new(socket.clone(), store.clone())
        .with_backends(vec![backend])
        .with_activity_path(Some(activity))
        .with_collaboration(mailbox.clone());
    let (shutdown, rx) = broadcast::channel(1);
    let serving = tokio::spawn(async move { server.run(rx).await.unwrap() });
    wait_for_socket(&socket).await;
    let client = Client::new(socket);
    let origin = |pane: &str, console: bool| CollaborationOrigin {
        pane: pane.into(),
        socket: (!console).then(|| "default".into()),
        console,
        agent_session_id: None,
        exact_session: false,
    };
    let sent = client
        .collaboration_send(
            &origin("%1", false),
            "pane:%2",
            &collaboration::NewRequest {
                expects_reply: true,
                body: "step 1 done".into(),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    client
        .collaboration_claim(&origin("%2", false), &sent.id)
        .await
        .unwrap();
    mailbox
        .age_for_test(&sent.id, time::Duration::days(30))
        .await;

    let refused = client
        .collaboration_close_orphans(&origin("%1", false), 86_400, None)
        .await
        .unwrap_err()
        .to_string();
    assert!(refused.contains("operator console"), "{refused}");
    let operator = origin("", true);
    let seen = client
        .collaboration_close_orphans(&operator, 86_400, None)
        .await
        .unwrap();
    assert!(seen.requests.is_empty() && !seen.closed);
    assert_eq!(seen.kept.sender_present, 1);

    let orphan = mailbox
        .create(
            agent("%8", "worker"),
            agent("%2", "peer"),
            collaboration::NewRequest {
                expects_reply: true,
                body: "step 2 done".into(),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    client
        .collaboration_claim(&origin("%2", false), &orphan.id)
        .await
        .unwrap();
    mailbox
        .age_for_test(&orphan.id, time::Duration::days(30))
        .await;
    store.subject_observations().set_scan(scan());
    let stale = client
        .collaboration_close_orphans(&operator, 86_400, Some(("old", &seen.revision)))
        .await;
    assert!(stale.is_err(), "the set changed since that preview");
    let seen = client
        .collaboration_close_orphans(&operator, 86_400, None)
        .await
        .unwrap();
    assert_eq!(seen.requests.len(), 1, "{:?}", seen.kept);
    let done = client
        .collaboration_close_orphans(&operator, 86_400, Some(("old", &seen.revision)))
        .await
        .unwrap();
    assert!(done.closed && done.requests[0].request_id == orphan.id);
    assert_eq!(
        client
            .collaboration_get(&operator, &orphan.id)
            .await
            .unwrap()
            .status,
        collaboration::RequestStatus::Cancelled
    );
    assert_eq!(
        client
            .collaboration_get(&operator, &sent.id)
            .await
            .unwrap()
            .status,
        collaboration::RequestStatus::Claimed
    );
    shutdown.send(()).unwrap();
    serving.await.unwrap();
}

/// An overlap refusal names its holder for this host's caller; the hold is
/// reviewed and released only by the operator console, never through the
/// unguarded retirement, and an unknown holder stays held.
#[tokio::test]
#[allow(clippy::too_many_lines)] // one hold, every operator read of it
async fn an_overlap_refusal_names_its_holder_and_only_the_operator_reviews_it() {
    let dir = tempdir().unwrap();
    let socket = dir.path().join("hold.sock");
    let store = Store::shared();
    add_collaboration_agent(&store, "%1", "caller", AgentKind::Codex).await;
    add_collaboration_agent(&store, "%2", "peer", AgentKind::ClaudeCode).await;
    add_collaboration_agent(&store, "%3", "other", AgentKind::Codex).await;
    let backend: SharedBackend = CountingPaneBackend::new(
        HostKind::Tmux,
        vec![
            collaboration_test_pane("%1", "0"),
            collaboration_test_pane("%2", "1"),
            collaboration_test_pane("%3", "2"),
        ],
    );
    let mailbox = CollaborationStore::in_memory(CollaborationOptions::default());
    let server = Server::new(socket.clone(), store.clone())
        .with_backends(vec![backend])
        .with_collaboration(mailbox.clone());
    let (shutdown, rx) = broadcast::channel(1);
    let serving = tokio::spawn(async move { server.run(rx).await.unwrap() });
    wait_for_socket(&socket).await;
    let client = Client::new(socket);
    let origin = CollaborationOrigin {
        pane: "%1".into(),
        socket: Some("default".into()),
        console: false,
        agent_session_id: None,
        exact_session: false,
    };
    let task = || collaboration::NewRequest {
        kind: collaboration::RequestKind::Task,
        work_mode: collaboration::WorkMode::Execute,
        expects_reply: true,
        body: "edit".into(),
        paths: vec!["src".into()],
        ..Default::default()
    };
    let held = client
        .collaboration_send(&origin, "pane:%2", &task())
        .await
        .unwrap();
    let refused = client
        .collaboration_send(&origin, "pane:%3", &task())
        .await
        .unwrap_err()
        .to_string();
    assert!(
        refused.contains(&format!(
            "execute paths overlap open execute request {}",
            held.id
        )) && refused.contains("held by")
            && refused.contains("queued")
            && refused.contains("recipient alive")
            && refused.contains(&format!("tend msg hold {}", held.id)),
        "{refused}"
    );
    assert!(client
        .collaboration_hold_review(&origin, &held.id)
        .await
        .is_err());
    let operator = CollaborationOrigin {
        console: true,
        agent_session_id: None,
        ..origin.clone()
    };
    let review = client
        .collaboration_hold_review(&operator, &held.id)
        .await
        .unwrap();
    assert_eq!(review.recipient_session, "peer");
    assert_eq!(
        review.liveness,
        collaboration::hold_review::HolderLiveness::Alive
    );
    assert!(review.release.is_none());
    // The list names it too, to this host's operator only.
    assert!(client.collaboration_stale_holds(&origin, 0).await.is_err());
    let holds = client
        .collaboration_stale_holds(&operator, 0)
        .await
        .unwrap()
        .unwrap();
    assert_eq!((holds.total, holds.alive), (1, 1));
    assert_eq!(holds.holds[0].request_id, held.id);
    let recent = client.collaboration_stale_holds(&operator, 86_400).await;
    assert_eq!(recent.unwrap().unwrap().total, 0);
    let refused = client
        .collaboration_hold_release(&operator, &held.id, "r", "e", Some(&review.revision), false)
        .await
        .unwrap_err()
        .to_string();
    assert!(refused.contains("alive"), "{refused}");
    let refused = client
        .collaboration_retire(&operator, &held.id, "r", "e", false)
        .await
        .unwrap_err()
        .to_string();
    assert!(refused.contains("release-hold"), "{refused}");
    assert_eq!(
        client
            .collaboration_hold_review(&operator, &held.id)
            .await
            .unwrap()
            .status,
        collaboration::RequestStatus::Queued
    );
    shutdown.send(()).unwrap();
    serving.await.unwrap();
}

#[tokio::test]
async fn the_socket_refuses_the_mutating_external_ops_and_only_inspects() {
    // Stream C calls the mutating external_* ops in-process after the owner
    // approval gate. They must NOT exist on the socket: a local process that
    // merely declares a console origin could otherwise bypass that gate. The
    // socket keeps only the read-only external_events inspection.
    let dir = tempdir().unwrap();
    let socket = dir.path().join("external.sock");
    let store = Store::shared();
    add_collaboration_agent(&store, "%1", "caller", AgentKind::Codex).await;
    let backend: SharedBackend =
        CountingPaneBackend::new(HostKind::Tmux, vec![collaboration_test_pane("%1", "0")]);
    let mailbox = CollaborationStore::in_memory(CollaborationOptions::default());
    let server = Server::new(socket.clone(), store.clone())
        .with_backends(vec![backend])
        .with_collaboration(mailbox.clone());
    let (shutdown, rx) = broadcast::channel(1);
    let serving = tokio::spawn(async move { server.run(rx).await.unwrap() });
    wait_for_socket(&socket).await;
    let client = Client::new(socket);

    let endpoint = collaboration::ExternalEndpoint {
        participant_id: "dots".into(),
        engagement_id: "eng-1".into(),
    };
    let operator = CollaborationOrigin {
        pane: "%1".into(),
        socket: Some("default".into()),
        console: true,
        agent_session_id: None,
        exact_session: false,
    };

    // Each removed mutating op's kind is an unknown request variant now: the
    // server refuses it at deserialization, before any store mutation.
    for kind in [
        "external_dispatch",
        "external_claim",
        "external_update",
        "external_submit",
        "external_cancel",
    ] {
        let result = client
            .call(&serde_json::json!({
                "protocol": PROTOCOL_VERSION, "kind": kind,
                "origin": operator, "endpoint": endpoint,
                "request_id": "r-1", "attempt_id": "a-1",
                "generation": 0, "body": "x", "status": "completed",
            }))
            .await
            .unwrap();
        assert_eq!(result["ok"], false, "{kind} must be refused: {result}");
        let error = result["error"].as_str().unwrap_or_default();
        assert!(
            error.contains("unknown variant") && error.contains(kind),
            "{kind} must be an unknown socket variant, got: {error}"
        );
    }
    // Nothing was created: the store has no request for this endpoint.
    let to = collaboration::Participant::external("dots", "eng-1");
    assert!(
        mailbox
            .external_events(&to, 0, 256)
            .await
            .unwrap()
            .events
            .is_empty(),
        "a refused op must not have mutated the mailbox"
    );

    // The read-only inspection op is still served, and the in-process API is
    // what actually dispatches (as stream C would, after its approval gate).
    let contract = serde_json::json!({
        "version": 1, "task_id": "T-1", "objective": "do the thing",
        "acceptance_criteria": ["it works"],
    });
    let dispatched = mailbox
        .external_dispatch(
            collaboration::Participant::console(collaboration::RoomId {
                host: "tmux".into(),
                socket: Some("default".into()),
                window_id: "@1".into(),
            }),
            to.clone(),
            collaboration::NewRequest {
                kind: collaboration::RequestKind::Task,
                body: "subtask body".into(),
                expects_reply: true,
                task_contract: Some(collaboration::TaskContract::from_input(contract).unwrap()),
                ..Default::default()
            },
            None,
        )
        .await
        .unwrap();
    assert_eq!(dispatched.status, collaboration::RequestStatus::Queued);
    // external_events over the socket reads that feed back.
    let feed = client.external_events(&operator, &endpoint, 0, None).await;
    let events = feed.unwrap().events;
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].kind, collaboration::ExternalEventKind::Dispatched);
    // A pane-agent origin cannot even inspect.
    let agent = CollaborationOrigin {
        console: false,
        ..operator.clone()
    };
    assert!(
        client
            .external_events(&agent, &endpoint, 0, None)
            .await
            .is_err(),
        "a pane-agent origin must not inspect an external feed"
    );

    shutdown.send(()).unwrap();
    serving.await.unwrap();
}

/// A stand-in for the dashboard's outbound relay: records each proposal.
struct RecordingRelay(std::sync::Mutex<Vec<collaboration::ExternalProposal>>);

impl collaboration::ExternalOutbound for RecordingRelay {
    fn propose(
        &self,
        proposal: collaboration::ExternalProposal,
    ) -> collaboration::OutboundFuture<'_> {
        self.0.lock().unwrap().push(proposal);
        Box::pin(async {
            Ok(serde_json::json!({
                "outbound_id": "xo_test", "state": "awaiting_approval",
                "message": "waiting for the owner's approval; nothing was sent yet",
            }))
        })
    }

    fn outcome(
        &self,
        outbound_id: String,
        caller: collaboration::Participant,
    ) -> collaboration::OutboundFuture<'_> {
        assert_eq!(caller.pane, "%1", "asked as the waiting agent");
        Box::pin(
            async move { Ok(serde_json::json!({"outbound_id": outbound_id, "state": "declined"})) },
        )
    }
}

#[tokio::test]
#[allow(clippy::too_many_lines)] // one story: assign proposal, then a question and its outbound answer
async fn a_local_agents_external_sends_go_through_the_outbound_relay_only() {
    let dir = tempdir().unwrap();
    let socket = dir.path().join("external-propose.sock");
    let store = Store::shared();
    add_collaboration_agent(&store, "%1", "caller", AgentKind::Codex).await;
    let backend: SharedBackend =
        CountingPaneBackend::new(HostKind::Tmux, vec![collaboration_test_pane("%1", "0")]);
    let mailbox = CollaborationStore::in_memory(CollaborationOptions::default());
    let server = Server::new(socket.clone(), store.clone())
        .with_backends(vec![backend])
        .with_collaboration(mailbox.clone());
    let (shutdown, rx) = broadcast::channel(1);
    let serving = tokio::spawn(async move { server.run(rx).await.unwrap() });
    wait_for_socket(&socket).await;
    let client = Client::new(socket);
    let agent = CollaborationOrigin {
        pane: "%1".into(),
        socket: Some("default".into()),
        console: false,
        agent_session_id: None,
        exact_session: false,
    };
    let request = collaboration::NewRequest {
        body: "look at the parser".into(),
        ..Default::default()
    };

    // No relay serving: the agent hears "no such peer", nothing is stored.
    let error = client
        .external_propose(&agent, "@dots", &request)
        .await
        .unwrap_err()
        .to_string();
    assert!(
        // The start is what released CLIs look for before trying a peer.
        error.contains("no peer or external participant named")
            && error.contains("no dashboard on this host"),
        "{error}"
    );
    assert!(!error.contains("dots"), "{error}");

    let relay = std::sync::Arc::new(RecordingRelay(std::sync::Mutex::new(Vec::new())));
    mailbox.set_external_outbound(relay.clone());
    // The console is the owner: it uses `tend external assign`, not this.
    let console = CollaborationOrigin {
        console: true,
        ..agent.clone()
    };
    assert!(client
        .external_propose(&console, "dots", &request)
        .await
        .is_err());
    // A pane in a Work: the proposal carries its Work, and the receipt says
    // it waits for the owner.
    let receipt = client
        .external_propose(&agent, "@dots", &request)
        .await
        .unwrap();
    assert_eq!(receipt["state"], "awaiting_approval");
    {
        let proposals = relay.0.lock().unwrap();
        assert_eq!(proposals.len(), 1);
        assert_eq!(proposals[0].workspace_id, "webapp");
        assert_eq!(proposals[0].work_id, "ENG-7345");
        assert!(matches!(
            &proposals[0].kind,
            collaboration::ExternalProposalKind::Assign { recipient, .. } if recipient == "dots"
        ));
    }
    // Its receipt's id can be waited on like a request.
    let waited = client
        .collaboration_wait_outcome(
            &agent,
            "xo_test",
            5,
            collaboration::CollaborationReadView::Outcome,
        )
        .await
        .unwrap();
    assert!(matches!(
        waited,
        collaboration::OutboundWait::Receipt(receipt)
            if receipt["outbound_id"] == "xo_test" && receipt["state"] == "declined"
    ));

    // An external request the agent delegated: its update is never appended
    // directly; it becomes an outbound answer proposal. The participant must
    // first post a question — an owner answer names a pending question (B's
    // (request, question seq) identity).
    let room = client.collaboration_context(&agent).await.unwrap();
    let contract = serde_json::json!({
        "version": 1, "task_id": "T-1", "objective": "do it", "acceptance_criteria": ["done"],
    });
    let endpoint = collaboration::Participant::external("dots", "eng-1");
    let external = mailbox
        .external_dispatch(
            room.current.clone(),
            endpoint.clone(),
            collaboration::NewRequest {
                kind: collaboration::RequestKind::Task,
                body: "subtask".into(),
                task_contract: Some(collaboration::TaskContract::from_input(contract).unwrap()),
                ..Default::default()
            },
            None,
        )
        .await
        .unwrap();
    let attempt = external.attempt.as_ref().unwrap().id.clone();
    mailbox
        .external_claim(&endpoint, &external.id, &attempt, None)
        .await
        .unwrap();
    let asked = mailbox
        .external_update(
            &endpoint,
            &external.id,
            &attempt,
            0,
            "which secret?".into(),
            Some("q".into()),
            true,
            None,
        )
        .await
        .unwrap();
    let question_seq = asked.updates.last().unwrap().sequence;
    let error = client
        .collaboration_update(&agent, &external.id, "here is the secret")
        .await
        .unwrap_err()
        .to_string();
    assert!(error.contains("not appended directly"), "{error}");
    let stored = mailbox.peek_for(&room.current, &external.id).await.unwrap();
    assert!(
        stored.updates.iter().all(|u| !u.author.console),
        "no console text reached the participant; only the participant's own question is on the thread"
    );
    {
        let proposals = relay.0.lock().unwrap();
        assert!(matches!(
            &proposals[1].kind,
            collaboration::ExternalProposalKind::Answer { request_id, body, answers_seq }
                if request_id == &external.id && body == "here is the secret" && *answers_seq == question_seq
        ));
    }

    shutdown.send(()).unwrap();
    serving.await.unwrap();
}

#[tokio::test]
async fn collaboration_context_and_list_scan_panes_once_per_request() {
    let dir = tempdir().unwrap();
    let socket = dir.path().join("single-scan.sock");
    let store = Store::shared();
    add_collaboration_agent(&store, "%1", "caller", AgentKind::Codex).await;
    add_collaboration_agent(&store, "%2", "peer", AgentKind::ClaudeCode).await;
    let counting = CountingPaneBackend::new(
        HostKind::Tmux,
        vec![
            collaboration_test_pane("%1", "0"),
            collaboration_test_pane("%2", "1"),
        ],
    );
    let backend: SharedBackend = counting.clone();
    let server = Server::new(socket.clone(), store)
        .with_backends(vec![backend])
        .with_collaboration(CollaborationStore::in_memory(
            CollaborationOptions::default(),
        ));
    let (shutdown, rx) = broadcast::channel(1);
    let serving = tokio::spawn(async move { server.run(rx).await.unwrap() });
    wait_for_socket(&socket).await;
    let client = Client::new(socket);
    let origin = CollaborationOrigin {
        exact_session: false,
        pane: "%1".into(),
        socket: Some("default".into()),
        console: false,
        agent_session_id: None,
    };

    let context = client.collaboration_context(&origin).await.unwrap();
    assert!(!context.peers.is_empty());
    let (lists, resolves, pid_maps) = counting.counts();
    assert_eq!(
        lists, 1,
        "context: provenance and participants share one scan"
    );
    assert_eq!(
        (resolves, pid_maps),
        (0, 0),
        "tmux evidence comes from the scan"
    );

    client
        .collaboration_list(&origin, RequestMailbox::Incoming)
        .await
        .unwrap();
    assert_eq!(
        counting.counts().0,
        2,
        "list: one fresh scan for its own request"
    );

    shutdown.send(()).unwrap();
    serving.await.unwrap();
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn worker_registration_uses_one_scan_and_keeps_worker_grants() {
    struct Child(std::process::Child);
    impl Drop for Child {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
    let child = Child(
        std::process::Command::new("bash")
            .args(["-c", "sleep 0.1; exec -a 'codex --no-daemon' sleep 30"])
            .spawn()
            .unwrap(),
    );
    let dir = tempdir().unwrap();
    let socket = dir.path().join("worker.sock");
    let store = Store::shared();
    add_collaboration_agent(&store, "%1", "caller", AgentKind::Codex).await;
    let mut worker = pid_pane("%2", child.0.id());
    worker.agent_program = Some("codex".into());
    let counting = CountingPaneBackend::new(
        HostKind::Tmux,
        vec![collaboration_test_pane("%1", "0"), worker],
    );
    let backend: SharedBackend = counting.clone();
    let server = Server::new(socket.clone(), store)
        .with_backends(vec![backend])
        .with_collaboration(CollaborationStore::in_memory(
            CollaborationOptions::default(),
        ));
    let (shutdown, rx) = broadcast::channel(1);
    let serving = tokio::spawn(async move { server.run(rx).await.unwrap() });
    wait_for_socket(&socket).await;
    let client = Client::new(socket);
    let result = client
        .call(&serde_json::json!({"protocol":PROTOCOL_VERSION,
            "kind":"collaboration_worker_launch", "pane":"%2", "socket":"default",
            "agent_kind":"codex", "launch_id":uuid::Uuid::new_v4().to_string()}))
        .await
        .unwrap();
    assert_eq!(result["ok"], true, "{result}");
    assert_eq!(
        counting.counts().0,
        1,
        "registration must not rescan after its process-fenced grant"
    );
    let origin = CollaborationOrigin {
        exact_session: false,
        pane: "%1".into(),
        socket: Some("default".into()),
        console: false,
        agent_session_id: None,
    };
    let context = client.collaboration_context(&origin).await.unwrap();
    let worker = context.peers.iter().find(|peer| peer.pane == "%2").unwrap();
    assert_eq!(worker.launch_purpose, collaboration::LaunchPurpose::Worker);
    shutdown.send(()).unwrap();
    serving.await.unwrap();
}

#[tokio::test]
async fn paged_list_omits_bodies_preserves_full_reads_and_unread_state() {
    let dir = tempdir().unwrap();
    let socket = dir.path().join("pages.sock");
    let store = Store::shared();
    add_collaboration_agent(&store, "%1", "sender", AgentKind::Codex).await;
    add_collaboration_agent(&store, "%2", "recipient", AgentKind::ClaudeCode).await;
    let backend: SharedBackend = Arc::new(CollaborationTestBackend {
        panes: vec![
            collaboration_test_pane("%1", "0"),
            collaboration_test_pane("%2", "1"),
        ],
    });
    let mailbox = CollaborationStore::in_memory(CollaborationOptions::default());
    let audit = CollaborationAuditLog::in_memory();
    let server = Server::new(socket.clone(), store)
        .with_backends(vec![backend])
        .with_collaboration(mailbox.clone())
        .with_collaboration_audit(audit.clone());
    let (shutdown, rx) = broadcast::channel(1);
    let serving = tokio::spawn(async move { server.run(rx).await.unwrap() });
    wait_for_socket(&socket).await;
    let client = Client::new(socket);
    let origin = CollaborationOrigin {
        exact_session: false,
        pane: "%1".into(),
        socket: Some("default".into()),
        console: false,
        agent_session_id: None,
    };
    let room = client.collaboration_context(&origin).await.unwrap();
    let sender = room.current;
    let recipient = room.peers[0].clone();
    let ids = create_private_list_history(&mailbox, &sender, &recipient).await;
    let query = collaboration::CollaborationQuery {
        limit: Some(1),
        ..Default::default()
    };
    let unread = mailbox.unread_reply_count(&sender).await;
    let page = client
        .collaboration_query(
            &origin,
            RequestMailbox::All,
            MailboxScope::Caller,
            &query,
            1,
            true,
        )
        .await
        .unwrap();
    assert_eq!(page.total, 3);
    assert!(page.has_more);
    assert_eq!(page.requests.len(), 1);
    assert_eq!(page.requests[0].id, ids[1]);
    let text = serde_json::to_string(&page).unwrap();
    assert!(!text.contains("PRIVATE"));
    assert!(
        page.requests[0].reply.is_some(),
        "receipt must retain final reply status"
    );
    assert_eq!(page.requests[0].updates.last().unwrap().sequence, 1);
    assert_eq!(mailbox.unread_reply_count(&sender).await, unread);
    let entries = audit.entries().await;
    assert!(entries.last().unwrap().response_bytes.unwrap() < 5000);
    assert_eq!(entries.last().unwrap().result_count, Some(1));
    let full = client
        .collaboration_query(
            &origin,
            RequestMailbox::All,
            MailboxScope::Caller,
            &query,
            1,
            false,
        )
        .await
        .unwrap();
    assert!(full.requests[0].body.contains("PRIVATE TASK"));
    assert!(full.requests[0]
        .reply
        .as_ref()
        .unwrap()
        .body
        .contains("PRIVATE REPLY"));
    let legacy = client
        .collaboration_list(&origin, RequestMailbox::All)
        .await
        .unwrap();
    assert_eq!(legacy.len(), 3);
    assert!(legacy
        .iter()
        .all(|request| request.body.contains("PRIVATE TASK")));
    assert_eq!(mailbox.unread_reply_count(&sender).await, unread);
    shutdown.send(()).unwrap();
    serving.await.unwrap();
    assert_legacy_list_query_fallback(legacy, &origin, &query).await;
}

/// `hello` advertises the exact multi-id filter, and a list request over the
/// socket applies it.
#[tokio::test]
async fn request_ids_filter_is_advertised_and_applied_over_ipc() {
    let dir = tempdir().unwrap();
    let socket = dir.path().join("request-ids.sock");
    let store = Store::shared();
    add_collaboration_agent(&store, "%1", "sender", AgentKind::Codex).await;
    add_collaboration_agent(&store, "%2", "recipient", AgentKind::ClaudeCode).await;
    let mailbox = CollaborationStore::in_memory(CollaborationOptions::default());
    let (stop, serving) = wait_test_server(&socket, &store, &mailbox).await;
    let client = Client::new(socket);
    let hello = client
        .hello(std::time::Duration::from_secs(2))
        .await
        .unwrap();
    assert!(hello
        .capabilities
        .iter()
        .any(|cap| cap == "collaboration_request_ids_v1"));

    let origin = pane_origin("%1");
    let room = client.collaboration_context(&origin).await.unwrap();
    let ids = create_private_list_history(&mailbox, &room.current, &room.peers[0]).await;
    let query = collaboration::CollaborationQuery {
        request_ids: Some(vec![ids[0].clone(), ids[2].clone()]),
        ..Default::default()
    };
    let page = client
        .collaboration_query(
            &origin,
            RequestMailbox::All,
            MailboxScope::Caller,
            &query,
            0,
            true,
        )
        .await
        .unwrap();
    assert_eq!(page.total, 2);
    let found: Vec<_> = page.requests.iter().map(|request| &request.id).collect();
    assert_eq!(found, [&ids[2], &ids[0]]);
    stop.send(()).unwrap();
    serving.await.unwrap();
}

/// A tmux that never lists its panes in time.
struct SilentBackend;

impl PaneBackend for SilentBackend {
    fn kind(&self) -> HostKind {
        HostKind::Tmux
    }
    fn list_panes(&self) -> Vec<PaneInfo> {
        Vec::new()
    }
    fn observe_panes(&self) -> crate::backend::PaneObservation {
        crate::backend::PaneObservation::incomplete(Vec::new())
    }
    fn resolve_pane(&self, _: &str) -> Option<PaneInfo> {
        None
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
        false
    }
}

/// While tmux does not answer, an agent is not told that its pane is no
/// agent, and its automatic listing does not widen to the operator's room.
#[tokio::test]
async fn an_agent_behind_a_silent_tmux_is_told_its_pane_could_not_be_checked() {
    use collaboration::CollaborationReadView as View;
    let dir = tempdir().unwrap();
    let socket = dir.path().join("silent.sock");
    let store = Store::shared();
    add_collaboration_agent(&store, "%1", "sender", AgentKind::Codex).await;
    let backend: SharedBackend = Arc::new(SilentBackend);
    let server = Server::new(socket.clone(), store)
        .with_backends(vec![backend])
        .with_collaboration(CollaborationStore::in_memory(
            CollaborationOptions::default(),
        ));
    let (shutdown, rx) = broadcast::channel(1);
    let serving = tokio::spawn(async move { server.run(rx).await.unwrap() });
    wait_for_socket(&socket).await;
    let client = Client::new(socket);
    let origin = CollaborationOrigin {
        exact_session: false,
        pane: "%1".into(),
        socket: Some("default".into()),
        console: false,
        agent_session_id: None,
    };
    let context = client.collaboration_context(&origin).await.unwrap_err();
    let listed = client
        .collaboration_query_auto(
            &origin,
            RequestMailbox::All,
            &collaboration::CollaborationQuery::default(),
            0,
            View::Metadata,
        )
        .await
        .unwrap_err();
    for error in [context.to_string(), listed.to_string()] {
        assert!(error.contains("could not check your pane %1"), "{error}");
    }
    shutdown.send(()).unwrap();
    serving.await.unwrap();
}

#[tokio::test]
async fn auto_scope_and_read_views_keep_authority_and_unread_semantics() {
    use collaboration::CollaborationReadView as View;
    let dir = tempdir().unwrap();
    let socket = dir.path().join("views.sock");
    let store = Store::shared();
    add_collaboration_agent(&store, "%1", "sender", AgentKind::Codex).await;
    add_collaboration_agent(&store, "%2", "recipient", AgentKind::ClaudeCode).await;
    let counting = CountingPaneBackend::new(
        HostKind::Tmux,
        vec![
            collaboration_test_pane("%1", "0"),
            collaboration_test_pane("%2", "1"),
            collaboration_test_pane("%9", "2"),
        ],
    );
    let backend: SharedBackend = counting.clone();
    let mailbox = CollaborationStore::in_memory(CollaborationOptions::default());
    let server = Server::new(socket.clone(), store)
        .with_backends(vec![backend])
        .with_collaboration(mailbox.clone());
    let (shutdown, rx) = broadcast::channel(1);
    let serving = tokio::spawn(async move { server.run(rx).await.unwrap() });
    wait_for_socket(&socket).await;
    let client = Client::new(socket);
    let origin = CollaborationOrigin {
        exact_session: false,
        pane: "%1".into(),
        socket: Some("default".into()),
        console: false,
        agent_session_id: None,
    };
    let room = client.collaboration_context(&origin).await.unwrap();
    let ids = create_private_list_history(&mailbox, &room.current, &room.peers[0]).await;
    let query = collaboration::CollaborationQuery {
        limit: Some(1),
        ..Default::default()
    };
    let before = counting.counts().0;
    let (page, scope) = client
        .collaboration_query_auto(&origin, RequestMailbox::All, &query, 0, View::Metadata)
        .await
        .unwrap();
    assert_eq!(scope, MailboxScope::Caller);
    assert_eq!(page.total, 3);
    assert_eq!(
        counting.counts().0 - before,
        1,
        "auto scope uses one authorized list request"
    );
    let budget_query = collaboration::CollaborationQuery {
        max_bytes: Some(64 * 1024),
        ..query.clone()
    };
    let bounded = client
        .collaboration_query_result(
            &origin,
            RequestMailbox::All,
            MailboxScope::Caller,
            &budget_query,
            0,
            View::Full,
            false,
        )
        .await
        .unwrap();
    assert!(bounded.byte_budget_supported);
    assert_eq!(bounded.page.requests.len(), 1);

    let terminal = CollaborationOrigin {
        pane: "%9".into(),
        ..origin.clone()
    };
    let (_, scope) = client
        .collaboration_query_auto(&terminal, RequestMailbox::All, &query, 0, View::Metadata)
        .await
        .unwrap();
    assert_eq!(scope, MailboxScope::Room);
    let pinned = CollaborationOrigin {
        agent_session_id: Some("missing".into()),
        ..terminal
    };
    assert!(client
        .collaboration_query_auto(&pinned, RequestMailbox::All, &query, 0, View::Metadata)
        .await
        .is_err());
    assert!(client
        .collaboration_query_view(
            &origin,
            RequestMailbox::All,
            MailboxScope::All,
            &query,
            0,
            View::Metadata
        )
        .await
        .is_err());
    assert_read_views(&client, &origin, &mailbox, &room.current, &ids).await;
    shutdown.send(()).unwrap();
    serving.await.unwrap();
}

#[test]
fn scanned_caller_evidence_matches_native_resolution_and_rejects_stale_panes() {
    let tmux: SharedBackend = CountingPaneBackend::new(HostKind::Tmux, vec![pid_pane("%3", 300)]);
    let backends = vec![tmux];
    let scan = scan_of(&backends);
    let no_parent = |_| None;

    assert_eq!(
        observed_pane_in_scan(Some("%3".into()), 1, &backends, &scan, no_parent),
        Some(("%3".into(), CollaborationPaneEvidence::ProcessEnvironment))
    );
    // A stale TMUX_PANE that no longer exists is not evidence, and an
    // unrelated process gains no pane.
    assert_eq!(
        observed_pane_in_scan(Some("%9".into()), 1, &backends, &scan, no_parent),
        None
    );
    // A stale environment falls through to the live pid inventory, which
    // names the pane the caller actually descends from now.
    let parent = |pid| (pid == 7).then_some(300);
    assert_eq!(
        observed_pane_in_scan(Some("%9".into()), 7, &backends, &scan, parent),
        Some(("%3".into(), CollaborationPaneEvidence::ProcessAncestry))
    );
    assert_eq!(
        observed_pane_in_scan(None, 300, &backends, &scan, no_parent),
        Some(("%3".into(), CollaborationPaneEvidence::ProcessAncestry))
    );
}

#[test]
fn shared_codex_app_server_caller_has_no_pane_evidence() {
    // The env pane and the ancestry both resolve, but under a shared
    // app-server they name the server's first pane, not the caller's.
    let tmux: SharedBackend = CountingPaneBackend::new(HostKind::Tmux, vec![pid_pane("%3", 300)]);
    let backends = vec![tmux];
    let scan = scan_of(&backends);
    let parent = |pid| (pid == 7).then_some(300);
    let observe = || observed_pane_in_scan(Some("%3".into()), 7, &backends, &scan, parent);
    assert_eq!(
        observed_unless_borrowed(false, observe),
        Some(("%3".into(), CollaborationPaneEvidence::ProcessEnvironment))
    );
    assert_eq!(observed_unless_borrowed(true, observe), None);
}

#[test]
fn scanned_evidence_keeps_backend_specific_resolution() {
    // rmux lists namespaced ids; a bare TMUX_PANE resolves through them.
    let rmux: SharedBackend =
        CountingPaneBackend::new(HostKind::Rmux, vec![pid_pane("rmux:%5", 0)]);
    let rmux_backends = vec![rmux];
    let scan = scan_of(&rmux_backends);
    assert_eq!(
        observed_pane_in_scan(Some("%5".into()), 1, &rmux_backends, &scan, |_| None),
        Some((
            "rmux:%5".into(),
            CollaborationPaneEvidence::ProcessEnvironment
        ))
    );
    // tmux ids are exact: the same bare id does not match a namespaced one.
    let tmux: SharedBackend =
        CountingPaneBackend::new(HostKind::Tmux, vec![pid_pane("rmux:%5", 0)]);
    let tmux_backends = vec![tmux];
    let scan = scan_of(&tmux_backends);
    assert_eq!(
        observed_pane_in_scan(Some("%5".into()), 1, &tmux_backends, &scan, |_| None),
        None
    );

    // cmux keeps its native resolver and its own (empty) pid map: a listed
    // surface with a pid is not ancestry evidence.
    let cmux = CountingPaneBackend::new(HostKind::Cmux, vec![pid_pane("cmux:s1", 400)]);
    let cmux_backends: Vec<SharedBackend> = vec![cmux.clone()];
    let scan = scan_of(&cmux_backends);
    assert_eq!(
        observed_pane_in_scan(Some("cmux:s1".into()), 400, &cmux_backends, &scan, |_| None),
        Some((
            "cmux:s1".into(),
            CollaborationPaneEvidence::ProcessEnvironment
        ))
    );
    assert_eq!(
        observed_pane_in_scan(None, 400, &cmux_backends, &scan, |_| None),
        None
    );
    assert_eq!(
        cmux.counts(),
        (1, 1, 1),
        "one scan; native resolve and pid map"
    );
}

#[test]
fn observed_environment_is_canonical_and_cross_host_or_socket_ambiguity_is_not_evidence() {
    let rmux: SharedBackend =
        CountingPaneBackend::new(HostKind::Rmux, vec![pid_pane("rmux:%5", 0)]);
    let tmux: SharedBackend = CountingPaneBackend::new(HostKind::Tmux, vec![pid_pane("%5", 0)]);
    let backends = vec![rmux, tmux];
    let scan = scan_of(&backends);
    assert_eq!(
        observed_pane_in_scan(Some("%5".into()), 1, &backends, &scan, |_| None),
        None
    );
    let mut one = pid_pane("rmux:%5", 0);
    one.socket = Some("one".into());
    let mut two = one.clone();
    two.socket = Some("two".into());
    let backends: Vec<SharedBackend> =
        vec![CountingPaneBackend::new(HostKind::Rmux, vec![one, two])];
    let scan = scan_of(&backends);
    assert!(scan.resolve_unique(&backends, "%5").is_none());
    let mut actor = CollaborationConnectionActor {
        client_kind: CollaborationClientKind::Mcp,
        caller_pid: None,
        caller_born: None,
        caller_uid: None,
        caller_gid: None,
        executable: None,
        observed_pane: Some("rmux:%5".into()),
        pane_evidence: Some(CollaborationPaneEvidence::ProcessEnvironment),
        pane_observed: true,
        pane_scan_ok: true,
        request_panes: None,
    };
    let origin = CollaborationOrigin {
        exact_session: false,
        pane: "rmux:%5".into(),
        socket: None,
        console: false,
        agent_session_id: None,
    };
    assert_eq!(
        actor.provenance(&origin).origin_match,
        CollaborationOriginMatch::Matched
    );
    actor.observed_pane = Some("%5".into());
    assert_eq!(
        actor.provenance(&origin).origin_match,
        CollaborationOriginMatch::Mismatched
    );
}

#[cfg(unix)]
#[tokio::test]
async fn restart_preflight_refusal_does_not_signal_shutdown_and_success_pins_target() {
    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().join("tendd");
    let config = dir.path().join("cfg");
    std::fs::write(&config, "").unwrap();
    crate::test_support::write_executable(&target, "#!/bin/sh\nexit 1\n", 0o755);
    let (tx, mut rx) = broadcast::channel(4);
    let controller = RestartController::new(0, tx).with_upgrade_check(Some(
        crate::binary_upgrade::UpgradeCheck::new(
            target.clone(),
            vec!["--config".into(), config.into_os_string()],
        ),
    ));
    assert!(controller.request_checked_restart().await.is_err());
    assert!(!controller.restart_requested());
    assert!(rx.try_recv().is_err());
    crate::test_support::replace_executable(&target, "#!/bin/sh\nexit 0\n", 0o755);
    assert!(controller.request_checked_restart().await.unwrap());
    assert!(rx.try_recv().is_ok());
    assert_eq!(
        controller.validated_launch().await.unwrap().target,
        std::fs::canonicalize(&target).unwrap()
    );
    controller.stop();
    assert!(!controller.request_checked_restart().await.unwrap());
}

#[tokio::test]
async fn observed_scan_is_handed_off_once() {
    let backend: SharedBackend =
        CountingPaneBackend::new(HostKind::Tmux, vec![pid_pane("%3", 300)]);
    let mut actor = CollaborationConnectionActor {
        client_kind: CollaborationClientKind::Cli,
        caller_pid: Some(std::process::id()),
        caller_born: crate::adapters::proc_ancestry::process_born(std::process::id()),
        caller_uid: None,
        caller_gid: None,
        executable: None,
        observed_pane: None,
        pane_evidence: None,
        pane_observed: false,
        pane_scan_ok: true,
        request_panes: None,
    };
    actor.observe_pane(std::slice::from_ref(&backend)).await;
    assert_eq!(
        actor.take_request_panes().map(|scan| scan.panes().len()),
        Some(1)
    );
    assert!(actor.take_request_panes().is_none());
    // A connection observes its caller once; later requests scan afresh.
    actor.observe_pane(&[backend]).await;
    assert!(actor.take_request_panes().is_none());
}

/// Two tmux servers each have a `%1`. A caller naming its server gets
/// that server's room, and one naming a server the scan does not cover
/// gets none — not the other server's room by pane id alone.
#[test]
fn a_named_server_picks_its_own_pane_from_equal_ids() {
    let mut other = collaboration_test_pane("%1", "0");
    other.socket = Some("other".into());
    other.window_id = "@9".into();
    let mut own = collaboration_test_pane("%1", "0");
    own.socket = Some("restore".into());
    own.window_id = "@2".into();
    let mut topology = promote_topology(&[]);
    topology.panes = vec![other, own];

    let room = topology
        .room_of("%1", Some("/tmp/tmux-1000/restore"))
        .expect("the named server has a %1");
    assert_eq!(room.window_id, "@2");
    assert_eq!(room.socket.as_deref(), Some("restore"));
    assert!(topology
        .room_of("%1", Some("/tmp/tmux-1000/elsewhere"))
        .is_none());
    // Callers that name no server keep the old first-match behaviour.
    assert_eq!(topology.room_of("%1", None).unwrap().window_id, "@9");
}

#[tokio::test]
async fn collaboration_wait_falls_back_for_legacy_daemon() {
    let dir = tempdir().unwrap();
    let socket = dir.path().join("legacy-collaboration.sock");
    let listener = Listener::bind(&socket).unwrap();
    let terminal_request = serde_json::json!({
        "id": "legacy-request",
        "from": {
            "agent_kind": "codex",
            "agent_session_id": "sender",
            "pane": "%1",
            "socket": "default",
            "room": { "host": "tmux", "socket": "default", "window_id": "@1" },
            "state": "idle"
        },
        "to": {
            "agent_kind": "claude_code",
            "agent_session_id": "recipient",
            "pane": "%2",
            "socket": "default",
            "room": { "host": "tmux", "socket": "default", "window_id": "@1" },
            "state": "idle"
        },
        "kind": "question",
        "body": "legacy",
        "expects_reply": true,
        "work_mode": "read_only",
        "status": "completed",
        "created_at": "2026-08-25T00:00:00Z",
        "reply": {
            "status": "completed",
            "body": "done",
            "at": "2026-08-25T00:00:01Z"
        }
    });
    let server = tokio::spawn(async move {
        for expected_kind in ["collaboration_wait", "collaboration_get"] {
            let stream = listener.accept().await.unwrap();
            let (reader, mut writer) = stream.into_split();
            let mut reader = BufReader::new(reader);
            let mut line = String::new();
            reader.read_line(&mut line).await.unwrap();
            writer.write_all(b"{\"ok\":true}\n").await.unwrap();
            writer.flush().await.unwrap();

            line.clear();
            reader.read_line(&mut line).await.unwrap();
            let request: serde_json::Value = serde_json::from_str(line.trim()).unwrap();
            assert_eq!(request["kind"], expected_kind);
            let response = if expected_kind == "collaboration_wait" {
                serde_json::json!({
                    "ok": false,
                    "error": "bad request: unknown variant `collaboration_wait`, expected `collaboration_get`"
                })
            } else {
                serde_json::json!({
                    "ok": true,
                    "collaboration_request": terminal_request
                })
            };
            let mut bytes = serde_json::to_vec(&response).unwrap();
            bytes.push(b'\n');
            writer.write_all(&bytes).await.unwrap();
            writer.flush().await.unwrap();
        }
    });

    let client = Client::new(socket);
    let origin = CollaborationOrigin {
        exact_session: false,
        pane: "%1".into(),
        socket: Some("default".into()),
        console: false,
        agent_session_id: None,
    };
    let request = client
        .collaboration_wait(&origin, "legacy-request", 2)
        .await
        .unwrap();
    assert_eq!(request.status, RequestStatus::Completed);
    assert_eq!(request.reply.unwrap().body, "done");
    server.await.unwrap();
}

#[test]
fn collaboration_wait_fallback_only_matches_unknown_request_kind() {
    assert!(collaboration_wait_is_unsupported(
        "bad request: unknown variant `collaboration_wait`, expected `collaboration_get`"
    ));
    assert!(!collaboration_wait_is_unsupported(
        "collaboration wait failed: request not found"
    ));
}

#[test]
fn caller_pane_mismatch_is_audit_evidence_not_a_refusal() {
    let actor = CollaborationConnectionActor {
        client_kind: CollaborationClientKind::Cli,
        caller_pid: Some(77),
        caller_born: None,
        caller_uid: Some(1000),
        caller_gid: Some(1000),
        executable: Some("tend".into()),
        observed_pane: Some("%9".into()),
        pane_evidence: Some(CollaborationPaneEvidence::ProcessEnvironment),
        pane_observed: true,
        pane_scan_ok: true,
        request_panes: None,
    };
    let provenance = actor.provenance(&CollaborationOrigin {
        exact_session: false,
        pane: "%1".into(),
        socket: Some("default".into()),
        console: false,
        agent_session_id: None,
    });
    assert_eq!(
        provenance.origin_match,
        CollaborationOriginMatch::Mismatched
    );
    assert_eq!(provenance.observed_pane.as_deref(), Some("%9"));
}

#[test]
fn a_list_request_without_a_scope_stays_caller_scoped() {
    // Every tend built before scoped listing omits the field. Defaulting
    // it to anything wider would hand those clients other agents' mail.
    let body: RequestBody = serde_json::from_value(serde_json::json!({
        "kind": "collaboration_list",
        "origin": { "pane": "%1", "socket": "default" },
        "mailbox": "incoming",
    }))
    .expect("an old client's list request still parses");
    match body {
        RequestBody::CollaborationList { scope, .. } => {
            assert_eq!(scope, MailboxScope::Caller);
        }
        other => panic!("expected a collaboration_list request, got {other:?}"),
    }
}

#[tokio::test]
async fn request_updates_round_trip_between_fleet_console_and_recipient() {
    let dir = tempdir().unwrap();
    let socket = dir.path().join("request-updates.sock");
    let store = Store::shared();
    add_collaboration_agent(&store, "%1", "recipient", AgentKind::Codex).await;
    add_collaboration_agent(&store, "%2", "unrelated", AgentKind::ClaudeCode).await;
    let backend: SharedBackend = Arc::new(CollaborationTestBackend {
        panes: vec![
            collaboration_test_pane("%1", "0"),
            collaboration_test_pane("%2", "1"),
        ],
    });
    let audit = CollaborationAuditLog::in_memory();
    let server = Server::new(socket.clone(), store)
        .with_backends(vec![backend])
        .with_collaboration(CollaborationStore::in_memory(
            CollaborationOptions::default(),
        ))
        .with_collaboration_audit(audit.clone());
    let (shutdown, rx) = broadcast::channel(1);
    let serving = tokio::spawn(async move { server.run(rx).await.unwrap() });
    wait_for_socket(&socket).await;
    let client = Client::new(socket);
    let origin = |pane: &str, console| CollaborationOrigin {
        exact_session: false,
        pane: pane.into(),
        socket: Some("default".into()),
        console,
        agent_session_id: None,
    };
    let request = client
        .collaboration_send(
            &origin("%1", true),
            "pane:%1",
            &NewRequest {
                task_contract: None,
                supersedes_request_id: None,
                body: "review".into(),
                ..NewRequest::default()
            },
        )
        .await
        .unwrap();
    assert!(request.from.console);
    assert!(
        request.to_slot.is_none(),
        "a pane target pins a session, no slot"
    );
    client
        .collaboration_inbox(&origin("%1", false))
        .await
        .unwrap();
    let progress = client
        .collaboration_update(&origin("%1", false), &request.id, "Tests running")
        .await
        .unwrap();
    assert_eq!(progress.status, RequestStatus::Claimed);
    assert!(progress.reply.is_none());
    let guidance = client
        .collaboration_update(&origin("%1", true), &request.id, "Include the retry path")
        .await
        .unwrap();
    assert_eq!(guidance.updates.len(), 2);
    assert!(client
        .collaboration_update(&origin("%2", false), &request.id, "unrelated")
        .await
        .is_err());
    let completed = client
        .collaboration_reply(
            &origin("%1", false),
            &request.id,
            RequestStatus::Completed,
            "verified",
            &[],
        )
        .await
        .unwrap();
    assert_eq!(completed.updates[0].body, "Tests running");
    assert_eq!(completed.updates[1].author.pane, "console");
    assert!(client
        .collaboration_update(&origin("%1", true), &request.id, "late")
        .await
        .is_err());
    let entries = audit.entries().await;
    assert!(entries
        .iter()
        .all(|entry| entry.response_bytes.is_some_and(|bytes| bytes > 0)
            && entry.elapsed_us.is_some()));
    assert_eq!(
        entries
            .iter()
            .filter(|e| e.operation == CollaborationAuditOperation::Update && e.ok)
            .count(),
        2
    );
    shutdown.send(()).unwrap();
    serving.await.unwrap();
}

#[tokio::test]
async fn progress_peek_over_ipc_preserves_unread_reply_and_checks_participation() {
    let dir = tempdir().unwrap();
    let socket = dir.path().join("peek.sock");
    let store = Store::shared();
    add_collaboration_agent(&store, "%1", "sender", AgentKind::Codex).await;
    add_collaboration_agent(&store, "%2", "recipient", AgentKind::ClaudeCode).await;
    add_collaboration_agent(&store, "%3", "stranger", AgentKind::Antigravity).await;
    let backend: SharedBackend = Arc::new(CollaborationTestBackend {
        panes: vec![
            collaboration_test_pane("%1", "0"),
            collaboration_test_pane("%2", "1"),
            collaboration_test_pane("%3", "2"),
        ],
    });
    let mailbox = CollaborationStore::in_memory(CollaborationOptions::default());
    let audit = CollaborationAuditLog::in_memory();
    let server = Server::new(socket.clone(), store)
        .with_backends(vec![backend])
        .with_collaboration(mailbox.clone())
        .with_collaboration_audit(audit.clone());
    let (shutdown, rx) = broadcast::channel(1);
    let daemon = tokio::spawn(async move { server.run(rx).await.unwrap() });
    wait_for_socket(&socket).await;
    let client = Client::new(socket);
    let origin = |pane: &str| CollaborationOrigin {
        exact_session: false,
        pane: pane.into(),
        socket: Some("default".into()),
        console: false,
        agent_session_id: None,
    };
    let request = client
        .collaboration_send(
            &origin("%1"),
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
    client.collaboration_inbox(&origin("%2")).await.unwrap();
    client
        .collaboration_reply(
            &origin("%2"),
            &request.id,
            RequestStatus::Completed,
            "final report",
            &[],
        )
        .await
        .unwrap();
    let peek = client
        .collaboration_peek(&origin("%1"), &request.id)
        .await
        .unwrap();
    assert!(peek.reply_read_at.is_none());
    assert!(peek.reply_notified_at.is_none());
    assert_eq!(mailbox.unread_reply_count(&request.from).await, 1);
    assert_eq!(mailbox.pending_reply_unnotified().await.len(), 1);
    assert!(client
        .collaboration_peek(&origin("%3"), &request.id)
        .await
        .is_err());
    assert!(audit
        .entries()
        .await
        .iter()
        .any(|entry| entry.operation == CollaborationAuditOperation::Peek && entry.ok));
    assert!(client
        .collaboration_get(&origin("%1"), &request.id)
        .await
        .unwrap()
        .reply_read_at
        .is_some());
    shutdown.send(()).unwrap();
    daemon.await.unwrap();
}

#[tokio::test]
#[allow(clippy::too_many_lines)] // explicit wire-compatibility request fixtures
async fn widening_a_listing_over_ipc_is_console_only() {
    let dir = tempdir().unwrap();
    let sock = dir.path().join("tend-collaboration-scope.sock");
    let store = Store::shared();
    add_collaboration_agent(&store, "%1", "sender", AgentKind::Codex).await;
    add_collaboration_agent(&store, "%2", "recipient", AgentKind::ClaudeCode).await;
    add_collaboration_agent(&store, "%3", "elsewhere", AgentKind::Antigravity).await;
    add_collaboration_agent(&store, "%4", "elsewhere-peer", AgentKind::Codex).await;
    // %3 and %4 sit in a second window, so they form a room of their own.
    let other_window = |pane_id: &str, pane_index: &str| PaneInfo {
        window_id: "@2".into(),
        window_name: "other".into(),
        window_index: "1".into(),
        ..collaboration_test_pane(pane_id, pane_index)
    };
    let backend: SharedBackend = Arc::new(CollaborationTestBackend {
        panes: vec![
            collaboration_test_pane("%1", "0"),
            collaboration_test_pane("%2", "1"),
            other_window("%3", "0"),
            other_window("%4", "1"),
        ],
    });
    let mailbox = CollaborationStore::in_memory(CollaborationOptions::default());
    let server = Server::new(sock.clone(), store)
        .with_backends(vec![backend])
        .with_collaboration(mailbox.clone());
    let (tx, rx) = broadcast::channel(1);
    let handle = tokio::spawn(async move { server.run(rx).await.unwrap() });
    wait_for_socket(&sock).await;

    let client = Client::new(sock).with_collaboration_client_kind(CollaborationClientKind::Watch);
    let origin = |pane: &str, console: bool| CollaborationOrigin {
        exact_session: false,
        pane: pane.into(),
        socket: Some("default".into()),
        console,
        agent_session_id: None,
    };
    let ask = |from: CollaborationOrigin, to: &'static str, body: &'static str| {
        let client = client.clone();
        async move {
            client
                .collaboration_send(
                    &from,
                    to,
                    &NewRequest {
                        fyi: false,
                        allow_path_overlap: false,
                        decision: None,
                        user_authorized: false,
                        task_contract: None,
                        supersedes_request_id: None,
                        dispatch_id: None,
                        source_node_id: None,
                        delegation_parent: None,
                        human_action: None,
                        initiator: None,
                        kind: collaboration::RequestKind::Question,
                        body: body.into(),
                        expects_reply: true,
                        notify: None,
                        work_mode: collaboration::WorkMode::ReadOnly,
                        thread_id: None,
                        parent_request_id: None,
                        workspace_id: None,
                        work_id: None,
                        run_id: None,
                        paths: Vec::new(),
                        artifacts: Vec::new(),
                        links: Vec::new(),
                        withdraw_reply_wakes: Vec::new(),
                        recipient_slot: None,
                        external_expires_at: None,
                    },
                )
                .await
                .unwrap();
        }
    };
    ask(origin("%1", false), "%2", "inside window one").await;
    ask(origin("%3", false), "%4", "inside window two").await;

    // The console dispatched neither, so its own mailbox is empty.
    let console = origin("%1", true);
    assert!(client
        .collaboration_list(&console, RequestMailbox::All)
        .await
        .unwrap()
        .is_empty());
    assert_eq!(
        client
            .collaboration_list_scoped(&console, RequestMailbox::All, MailboxScope::Room)
            .await
            .unwrap()
            .len(),
        1
    );
    let fleet = client
        .collaboration_list_scoped(&console, RequestMailbox::All, MailboxScope::All)
        .await
        .unwrap();
    assert_eq!(fleet.len(), 2);
    // Every row carries the window it happened in, which is what a
    // fleet-wide listing has to render.
    let windows: HashSet<_> = fleet
        .iter()
        .map(|request| request.from.room.window_id.clone())
        .collect();
    assert_eq!(windows.len(), 2);

    // The same call from an agent is refused, room-mate or not.
    let denied = client
        .collaboration_list_scoped(&origin("%1", false), RequestMailbox::All, MailboxScope::All)
        .await
        .expect_err("an agent may not read the fleet's mail");
    assert!(
        denied.to_string().contains("operator-console"),
        "unexpected error: {denied}"
    );

    // Recovery states ride only the console's whole-fleet metadata page and
    // stay scoped to that page's originals; every other read gets none.
    let (meta, full) = (
        collaboration::CollaborationReadView::Metadata,
        collaboration::CollaborationReadView::Full,
    );
    let (all, incoming) = (RequestMailbox::All, RequestMailbox::Incoming);
    let query = collaboration::CollaborationQuery {
        limit: Some(1),
        ..Default::default()
    };
    let eligible = client
        .collaboration_query_result(&console, all, MailboxScope::All, &query, 0, meta, false)
        .await
        .unwrap();
    assert_eq!(eligible.page.total, 2);
    let page_ids: HashSet<_> = eligible.page.requests.iter().map(|r| &r.id).collect();
    assert!(eligible
        .recovery_states
        .keys()
        .all(|id| page_ids.contains(id)));
    for (origin, mailbox, scope, view, hide_external) in [
        (console.clone(), all, MailboxScope::All, full, false),
        (console.clone(), all, MailboxScope::All, meta, true),
        (console.clone(), all, MailboxScope::Room, meta, false),
        (console.clone(), incoming, MailboxScope::All, meta, false),
        (origin("%1", false), all, MailboxScope::Caller, meta, false),
    ] {
        let query = collaboration::CollaborationQuery {
            hide_external,
            ..query.clone()
        };
        let result = client
            .collaboration_query_result(&origin, mailbox, scope, &query, 0, view, false)
            .await
            .unwrap();
        assert!(
            result.recovery_states.is_empty(),
            "{mailbox:?}/{scope:?}/{view:?}/{hide_external} leaked recovery states"
        );
    }
    let agent = origin("%1", false);
    assert!(client
        .collaboration_query_result(&agent, all, MailboxScope::All, &query, 0, meta, false)
        .await
        .is_err());

    tx.send(()).unwrap();
    handle.await.unwrap();
}

#[tokio::test]
#[allow(clippy::too_many_lines)] // one IPC lifecycle verifies send, reply, read, and cancellation state
async fn collaboration_round_trip_over_ipc_tracks_reply_and_cancellation() {
    let dir = tempdir().unwrap();
    let sock = dir.path().join("tend-collaboration.sock");
    let store = Store::shared();
    add_collaboration_agent(&store, "%1", "sender", AgentKind::Codex).await;
    add_collaboration_agent(&store, "%2", "recipient", AgentKind::ClaudeCode).await;
    add_collaboration_agent(&store, "%3", "verifier", AgentKind::Antigravity).await;
    let backend: SharedBackend = Arc::new(CollaborationTestBackend {
        panes: vec![
            collaboration_test_pane("%1", "0"),
            collaboration_test_pane("%2", "1"),
            collaboration_test_pane("%3", "2"),
        ],
    });
    let mailbox = CollaborationStore::in_memory(CollaborationOptions::default());
    let audit = CollaborationAuditLog::in_memory();
    let server = Server::new(sock.clone(), store)
        .with_backends(vec![backend])
        .with_collaboration(mailbox.clone())
        .with_collaboration_audit(audit.clone());
    let (tx, rx) = broadcast::channel(1);
    let handle = tokio::spawn(async move { server.run(rx).await.unwrap() });
    wait_for_socket(&sock).await;

    let client = Client::new(sock).with_collaboration_client_kind(CollaborationClientKind::Watch);
    let sender = CollaborationOrigin {
        exact_session: false,
        pane: "%1".into(),
        socket: Some("default".into()),
        console: false,
        agent_session_id: None,
    };
    let recipient = CollaborationOrigin {
        exact_session: false,
        pane: "%2".into(),
        socket: Some("default".into()),
        console: false,
        agent_session_id: None,
    };
    let verifier = CollaborationOrigin {
        exact_session: false,
        pane: "%3".into(),
        socket: Some("default".into()),
        console: false,
        agent_session_id: None,
    };
    client
        .collaboration_set_identity(
            &recipient,
            Some("reviewer"),
            &["review".into(), "rust".into()],
        )
        .await
        .unwrap();
    assert!(client
        .collaboration_set_identity(&verifier, Some("reviewer"), &[])
        .await
        .is_err());
    client
        .collaboration_set_identity(&verifier, Some("verifier"), &["review".into()])
        .await
        .unwrap();
    let room = client.collaboration_context(&sender).await.unwrap();
    assert_eq!(room.peers.len(), 2);
    assert_eq!(
        room.peers
            .iter()
            .find(|peer| peer.pane == "%2")
            .unwrap()
            .alias
            .as_deref(),
        Some("reviewer")
    );
    assert!(client
        .collaboration_send(
            &sender,
            "role:review",
            &NewRequest {
                fyi: false,
                allow_path_overlap: false,
                decision: None,
                user_authorized: false,
                task_contract: None,
                supersedes_request_id: None,
                dispatch_id: None,
                source_node_id: None,
                delegation_parent: None,
                human_action: None,
                initiator: None,
                kind: collaboration::RequestKind::Question,
                body: "ambiguous".into(),
                expects_reply: true,
                notify: None,
                work_mode: collaboration::WorkMode::ReadOnly,
                thread_id: None,
                parent_request_id: None,
                workspace_id: None,
                work_id: None,
                run_id: None,
                paths: Vec::new(),
                artifacts: Vec::new(),
                links: Vec::new(),
                withdraw_reply_wakes: Vec::new(),
                recipient_slot: None,
                external_expires_at: None,
            },
        )
        .await
        .is_err());

    let request = client
        .collaboration_send(
            &sender,
            "@reviewer",
            &NewRequest {
                fyi: false,
                allow_path_overlap: false,
                decision: None,
                user_authorized: false,
                task_contract: None,
                supersedes_request_id: None,
                dispatch_id: None,
                source_node_id: None,
                delegation_parent: None,
                human_action: None,
                initiator: None,
                kind: collaboration::RequestKind::Review,
                body: "review this".into(),
                expects_reply: true,
                notify: None,
                work_mode: collaboration::WorkMode::ReadOnly,
                thread_id: None,
                parent_request_id: None,
                workspace_id: None,
                work_id: None,
                run_id: None,
                paths: vec!["src/**".into()],
                artifacts: Vec::new(),
                links: Vec::new(),
                withdraw_reply_wakes: Vec::new(),
                recipient_slot: None,
                external_expires_at: None,
            },
        )
        .await
        .unwrap();
    assert_eq!(request.workspace_id.as_deref(), Some("webapp"));
    assert_eq!(request.work_id.as_deref(), Some("ENG-7345"));
    // `@reviewer` names a slot, recorded beside the session it reached.
    let slot = request
        .to_slot
        .as_ref()
        .expect("an alias target records its slot");
    assert_eq!(slot.alias.as_deref(), Some("reviewer"));
    assert_eq!(slot.room, request.to.room);
    assert_eq!(request.run_id.as_deref(), Some("tmux:default:@1"));
    let provenance = request.provenance.as_ref().unwrap();
    assert_eq!(provenance.client_kind, CollaborationClientKind::Watch);
    // The pid comes from the transport (`transport::PeerIdentity`);
    // `client_kind` above is declared by the client itself.
    assert_eq!(provenance.caller_pid, Some(std::process::id()));
    assert_eq!(
        provenance.origin_match,
        CollaborationOriginMatch::Unverifiable
    );
    assert_eq!(
        client
            .collaboration_context(&recipient)
            .await
            .unwrap()
            .unread,
        1
    );
    assert!(
        client
            .collaboration_inbox(&recipient)
            .await
            .unwrap()
            .is_empty(),
        "primary inbox must not auto-claim peer work"
    );
    let accepted = client
        .collaboration_claim(&recipient, &request.id)
        .await
        .unwrap();
    assert_eq!(accepted.len(), 1);
    assert_eq!(accepted[0].id, request.id);
    client
        .collaboration_purpose(&recipient, collaboration::LaunchPurpose::Worker)
        .await
        .unwrap();
    let inbox = client.collaboration_inbox(&recipient).await.unwrap();
    assert_eq!(inbox[0].status, RequestStatus::Claimed);
    let waiting_client = client.clone();
    let waiting_sender = sender.clone();
    let waiting_request_id = request.id.clone();
    let waiter = tokio::spawn(async move {
        waiting_client
            .collaboration_wait(&waiting_sender, &waiting_request_id, 2)
            .await
    });
    tokio::task::yield_now().await;
    client
        .collaboration_reply(
            &recipient,
            &request.id,
            RequestStatus::Completed,
            "looks good",
            &[],
        )
        .await
        .unwrap();
    let observed = tokio::time::timeout(Duration::from_millis(200), waiter)
        .await
        .expect("IPC wait should resume from the mailbox revision")
        .expect("IPC wait task should not panic")
        .expect("IPC wait should succeed");
    assert_eq!(observed.status, RequestStatus::Completed);
    assert!(observed.reply_notified_at.is_some());
    assert!(observed.reply_read_at.is_some());
    let sent = client
        .collaboration_list(&sender, RequestMailbox::Sent)
        .await
        .unwrap();
    assert_eq!(sent[0].status, RequestStatus::Completed);
    // The waiting read acknowledges the result and suppresses a later
    // idle-only reply wake.
    assert!(observed.reply_notified_at.is_some());
    assert!(observed.reply_read_at.is_some());
    assert_eq!(
        client
            .collaboration_context(&sender)
            .await
            .unwrap()
            .unread_replies,
        0
    );

    let queued = client
        .collaboration_send(
            &sender,
            "role:rust",
            &NewRequest {
                fyi: false,
                allow_path_overlap: false,
                decision: None,
                user_authorized: false,
                task_contract: None,
                supersedes_request_id: None,
                dispatch_id: None,
                source_node_id: None,
                delegation_parent: None,
                human_action: None,
                initiator: None,
                kind: collaboration::RequestKind::Question,
                body: "obsolete question".into(),
                expects_reply: true,
                notify: None,
                work_mode: collaboration::WorkMode::ReadOnly,
                thread_id: None,
                parent_request_id: None,
                workspace_id: Some("explicit-workspace".into()),
                work_id: Some("explicit-work".into()),
                run_id: Some("explicit-run".into()),
                paths: Vec::new(),
                artifacts: Vec::new(),
                links: Vec::new(),
                withdraw_reply_wakes: Vec::new(),
                recipient_slot: None,
                external_expires_at: None,
            },
        )
        .await
        .unwrap();
    let console_origin = CollaborationOrigin {
        console: true,
        ..sender.clone()
    };
    let overview = client
        .collaboration_overview(&console_origin)
        .await
        .unwrap();
    assert!(overview
        .participants
        .iter()
        .any(|peer| peer.alias.as_deref() == Some("reviewer")));
    assert!(overview
        .links
        .iter()
        .any(|link| link.request_id == queued.id && link.status == RequestStatus::Queued));
    let wire = serde_json::to_value(&overview).unwrap();
    assert!(wire["links"][0].get("body").is_none());
    assert!(client.collaboration_overview(&sender).await.is_err());
    assert_eq!(queued.workspace_id.as_deref(), Some("explicit-workspace"));
    assert_eq!(
        queued
            .to_slot
            .as_ref()
            .and_then(|slot| slot.role.as_deref()),
        Some("rust"),
        "a role target records its slot"
    );
    assert_eq!(queued.work_id.as_deref(), Some("explicit-work"));
    assert_eq!(queued.run_id.as_deref(), Some("explicit-run"));
    assert_eq!(
        client
            .collaboration_cancel(&sender, &queued.id)
            .await
            .unwrap()
            .status,
        RequestStatus::Cancelled
    );
    assert!(client
        .collaboration_inbox(&recipient)
        .await
        .unwrap()
        .is_empty());

    // Giving up on a request: the replacement withdraws its reply wake in
    // the same send, and a standalone withdrawal releases another one.
    // Only the sender may do either; neither touches the work.
    assert!(client
        .hello(Duration::from_secs(2))
        .await
        .unwrap()
        .capabilities
        .iter()
        .any(|tag| tag == collaboration::REPLY_WAKE_WITHDRAW_CAPABILITY));
    let abandoned = client
        .collaboration_send(
            &sender,
            "@reviewer",
            &NewRequest {
                task_contract: None,
                supersedes_request_id: None,
                body: "first attempt".into(),
                ..NewRequest::default()
            },
        )
        .await
        .unwrap();
    let replacement = client
        .collaboration_send(
            &sender,
            "@reviewer",
            &NewRequest {
                task_contract: None,
                supersedes_request_id: None,
                body: "second attempt".into(),
                withdraw_reply_wakes: vec![abandoned.id.clone()],
                ..NewRequest::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(
        replacement.withdrew_reply_wakes,
        std::slice::from_ref(&abandoned.id)
    );
    assert!(client
        .collaboration_withdraw_reply_wakes(&recipient, std::slice::from_ref(&replacement.id))
        .await
        .is_err());
    let withdrawn = client
        .collaboration_withdraw_reply_wakes(&sender, std::slice::from_ref(&replacement.id))
        .await
        .unwrap();
    assert_eq!(withdrawn.len(), 1);
    assert_eq!(withdrawn[0].status, RequestStatus::Queued);
    for request in [&abandoned, &replacement] {
        let observed = client
            .collaboration_list(&sender, RequestMailbox::Sent)
            .await
            .unwrap()
            .into_iter()
            .find(|candidate| candidate.id == request.id)
            .unwrap();
        assert!(matches!(
            observed.reply_wake,
            Some(collaboration::ReplyWake::Released {
                reason: collaboration::ReplyWakeRelease::Withdrawn,
                ..
            })
        ));
    }
    for request in [&abandoned, &replacement] {
        client
            .collaboration_cancel(&sender, &request.id)
            .await
            .unwrap();
    }

    // The console may target the pane it was opened from. That pane stays
    // audit provenance, but the represented identity must remain the
    // console rather than being inferred from the matching recipient.
    let console_request = client
        .collaboration_send(
            &CollaborationOrigin {
                exact_session: false,
                pane: "%1".into(),
                socket: Some("default".into()),
                console: true,
                agent_session_id: None,
            },
            "pane:%1",
            &NewRequest {
                fyi: false,
                allow_path_overlap: false,
                decision: None,
                user_authorized: false,
                task_contract: None,
                supersedes_request_id: None,
                dispatch_id: None,
                source_node_id: None,
                delegation_parent: None,
                human_action: None,
                initiator: None,
                kind: collaboration::RequestKind::Task,
                body: "dispatch to launch pane".into(),
                expects_reply: true,
                notify: None,
                work_mode: collaboration::WorkMode::ReadOnly,
                thread_id: None,
                parent_request_id: None,
                workspace_id: None,
                work_id: None,
                run_id: None,
                paths: Vec::new(),
                artifacts: Vec::new(),
                links: Vec::new(),
                withdraw_reply_wakes: Vec::new(),
                recipient_slot: None,
                external_expires_at: None,
            },
        )
        .await
        .unwrap();
    assert_eq!(console_request.workspace_id.as_deref(), Some("webapp"));
    assert_eq!(console_request.work_id.as_deref(), Some("ENG-7345"));
    assert_eq!(console_request.run_id.as_deref(), Some("tmux:default:@1"));

    let audit_entries = audit.entries().await;
    assert!(audit_entries.iter().any(|entry| {
        entry.operation == CollaborationAuditOperation::Send
            && entry.request_id.as_deref() == Some(request.id.as_str())
            && entry.actor.client_kind == CollaborationClientKind::Watch
            && entry.message_bytes == Some("review this".len())
    }));
    assert!(audit_entries
        .iter()
        .any(|entry| entry.operation == CollaborationAuditOperation::Reply));
    assert!(audit_entries.iter().any(|entry| {
        entry.operation == CollaborationAuditOperation::Wait
            && entry.request_id.as_deref() == Some(request.id.as_str())
    }));
    assert!(audit_entries.iter().any(|entry| {
        entry.operation == CollaborationAuditOperation::Send
            && entry.request_id.as_deref() == Some(console_request.id.as_str())
            && entry.represented_session_id.as_deref() == Some(collaboration::CONSOLE_SESSION_ID)
    }));

    tx.send(()).unwrap();
    handle.await.unwrap();
}

#[tokio::test]
async fn forget_agent_removes_exact_cmux_record_and_notifies_watch() {
    let dir = tempdir().unwrap();
    let sock = dir.path().join("forget.sock");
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
    let client = Client::new(sock);
    let target = AgentId {
        kind: AgentKind::Codex,
        session_id: "old-cmux".into(),
        pane: Some("cmux:surface-1".into()),
        tmux_socket: Some("/tmp/cmux.sock".into()),
        surface: Some(crate::event::SurfaceRef {
            kind: crate::event::SurfaceKind::Cmux,
            id: "surface-1".into(),
            workspace: Some("workspace-1".into()),
        }),
        cwd: None,
    };
    for id in [
        target.clone(),
        AgentId {
            session_id: "old-cmux-other".into(),
            pane: Some("cmux:surface-2".into()),
            surface: None,
            ..target.clone()
        },
    ] {
        client
            .ingest(&AgentEvent::Started {
                id,
                at: OffsetDateTime::now_utc() - time::Duration::days(10),
            })
            .await
            .unwrap();
    }
    // Ordinary orphan pruning cannot remove either pane-bound record.
    assert_eq!(client.prune(std::time::Duration::ZERO).await.unwrap(), 0);
    let mut changes = store.subscribe_changes();
    let dirty = store.dirty();
    // Consume notifications from fixture setup before checking deletion.
    dirty.notified().await;
    assert!(!client.forget_agent("old").await.unwrap());
    assert!(!changes.has_changed().unwrap());
    assert!(client.forget_agent("old-cmux").await.unwrap());
    tokio::time::timeout(std::time::Duration::from_secs(1), changes.changed())
        .await
        .unwrap()
        .unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(1), dirty.notified())
        .await
        .unwrap();
    assert!(store.by_session("old-cmux").await.is_none());
    assert!(store.by_session("old-cmux-other").await.is_some());
    assert!(!client.forget_agent("old-cmux").await.unwrap());
    // Forget is cleanup, not a persistent block against a live agent.
    client
        .ingest(&AgentEvent::Started {
            id: target,
            at: OffsetDateTime::now_utc(),
        })
        .await
        .unwrap();
    assert!(store.by_session("old-cmux").await.is_some());
    tx.send(()).unwrap();
    handle.await.unwrap();
}

#[tokio::test]
async fn prune_clears_missing_native_surface_without_reconciler() {
    let dir = tempdir().unwrap();
    let sock = dir.path().join("tend-prune-native.sock");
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
    let client = Client::new(sock);
    for (sid, at) in [
        (
            "old-native",
            OffsetDateTime::now_utc() - time::Duration::days(2),
        ),
        ("fresh-native", OffsetDateTime::now_utc()),
    ] {
        client
            .ingest(&AgentEvent::Started {
                id: AgentId {
                    kind: AgentKind::Codex,
                    session_id: sid.into(),
                    surface: Some(crate::event::SurfaceRef {
                        kind: crate::event::SurfaceKind::Pty,
                        id: format!("pty:{sid}"),
                        workspace: None,
                    }),
                    pane: None,
                    tmux_socket: None,
                    cwd: None,
                },
                at,
            })
            .await
            .unwrap();
    }
    assert_eq!(
        client
            .prune(std::time::Duration::from_secs(3600))
            .await
            .unwrap(),
        1
    );
    assert!(store.by_session("old-native").await.is_none());
    let fresh = store.by_session("fresh-native").await.unwrap();
    assert!(fresh.surface.is_none());
    assert_eq!(fresh.state, AgentState::Stopped);
    assert_eq!(client.prune(std::time::Duration::ZERO).await.unwrap(), 1);
    tx.send(()).unwrap();
    handle.await.unwrap();
}

#[tokio::test]
async fn end_to_end_ingest_and_query() {
    let dir = tempdir().unwrap();
    let sock = dir.path().join("tend-test.sock");
    let store = Store::shared();
    let server = Server::new(sock.clone(), store.clone());
    let (tx, rx) = broadcast::channel(1);

    let sock_for_server = sock.clone();
    let handle = tokio::spawn(async move {
        server.run(rx).await.unwrap();
        drop(sock_for_server);
    });

    // Wait for the socket to appear.
    for _ in 0..50 {
        if sock.exists() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }

    let client = Client::new(sock.clone());
    client
        .ingest(&AgentEvent::Started {
            id: AgentId {
                tmux_socket: None,
                kind: AgentKind::ClaudeCode,
                session_id: "sess-a".into(),
                surface: None,
                pane: Some("%1".into()),
                cwd: None,
            },
            at: OffsetDateTime::now_utc(),
        })
        .await
        .unwrap();

    let agents = client.by_pane("%1").await.unwrap();
    assert_eq!(agents.len(), 1);
    assert_eq!(agents[0].session_id, "sess-a");

    tx.send(()).unwrap();
    handle.await.unwrap();
}

#[tokio::test]
async fn expiry_summary_handles_4671_large_requests_over_ipc() {
    let dir = tempdir().unwrap();
    let socket = dir.path().join("expiry-summary.sock");
    let store = Store::shared();
    add_collaboration_agent(&store, "%1", "caller", AgentKind::Codex).await;
    add_collaboration_agent(&store, "%2", "peer", AgentKind::ClaudeCode).await;
    let mailbox = CollaborationStore::in_memory(CollaborationOptions::default());
    let (stop, serving) = wait_test_server(&socket, &store, &mailbox).await;
    let client = Client::new(socket);
    let context = client
        .collaboration_context(&pane_origin("%1"))
        .await
        .unwrap();
    // Both operator questions and recovery decisions must survive broad cleanup.
    for recovery in [false, true] {
        let mut sender = context.current.clone();
        if recovery {
            sender.agent_session_id = "tend:peer-recovery".into();
        }
        mailbox
            .create(
                sender,
                collaboration::Participant::console(context.current.room.clone()),
                collaboration::NewRequest {
                    body: "human decision".into(),
                    kind: collaboration::RequestKind::Question,
                    human_action: Some(collaboration::HumanAction::Choice),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
    }
    let mut ids = Vec::new();
    for index in 0..4671 {
        let request = mailbox
            .create(
                context.current.clone(),
                context.peers[0].clone(),
                collaboration::NewRequest {
                    kind: collaboration::RequestKind::Notice,
                    expects_reply: false,
                    body: format!("PRIVATE {index} {}", "x".repeat(2048)),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        ids.push(request.id);
    }
    // A zero-second API cutoff makes the fixture eligible without sleeps.
    // The CLI still requires a positive age.
    let preview = client
        .collaboration_expire_summary(0, true, true, None)
        .await
        .unwrap();
    assert_eq!(preview.total, 4671);
    assert_eq!(preview.requests.len(), 100);
    assert!(preview.truncated);
    assert!(!serde_json::to_string(&preview).unwrap().contains("PRIVATE"));
    let exact = client
        .collaboration_expire_summary(0, false, true, Some(&ids[0]))
        .await
        .unwrap();
    assert_eq!(exact.total, 1);
    assert_eq!(exact.requests[0].id, ids[0]);
    assert!(!exact.truncated);
    let expired = client
        .collaboration_expire_summary(0, false, true, None)
        .await
        .unwrap();
    assert_eq!(expired.total, 4670, "preview must not mutate rows");
    let empty = client
        .collaboration_expire_summary(0, true, false, None)
        .await
        .unwrap();
    assert_eq!(empty.total, 0);
    assert!(empty.requests.is_empty());
    assert!(!empty.truncated);
    stop.send(()).unwrap();
    serving.await.unwrap();
}

#[tokio::test]
async fn expiry_summary_falls_back_to_filtered_operation_and_preserves_errors() {
    for dry_run in [true, false] {
        for size_error in [false, true] {
            let dir = tempdir().unwrap();
            let socket = dir.path().join("fallback.sock");
            let listener = crate::transport::Listener::bind(&socket).unwrap();
            let server = tokio::spawn(async move {
                loop {
                    let stream = listener.accept().await.unwrap();
                    let mut reader = BufReader::new(stream);
                    loop {
                        let mut line = String::new();
                        if reader.read_line(&mut line).await.unwrap() == 0 {
                            break;
                        }
                        let request: serde_json::Value = serde_json::from_str(&line).unwrap();
                        if request["kind"] == "hello" {
                            reader.get_mut().write_all(b"{\"ok\":true,\"protocol\":6,\"capabilities\":[\"collaboration_expire_filtered_v2\"]}\n").await.unwrap();
                        } else {
                            assert_eq!(request["kind"], "collaboration_expire_filtered");
                            assert_eq!(request["older_than_secs"], 86400);
                            assert_eq!(request["dry_run"], dry_run);
                            assert_eq!(request["quiet_only"], true);
                            assert_eq!(request["request_id"], "quiet-notice");
                            let reply = if size_error {
                                "{\"ok\":false,\"error\":\"ipc message exceeds 8388608 bytes\"}\n"
                            } else {
                                "{\"ok\":true,\"collaboration_requests\":[]}\n"
                            };
                            reader.get_mut().write_all(reply.as_bytes()).await.unwrap();
                            return;
                        }
                    }
                }
            });
            let result = Client::new(socket)
                .collaboration_expire_summary(86400, dry_run, true, Some("quiet-notice"))
                .await;
            if size_error {
                assert!(result
                    .unwrap_err()
                    .to_string()
                    .contains("ipc message exceeds 8388608 bytes"));
            } else {
                let summary = result.unwrap();
                assert_eq!(summary.total, 0);
                assert!(summary.requests.is_empty());
            }
            server.await.unwrap();
        }
    }
}

#[tokio::test]
async fn quiet_group_expiry_round_trips_the_previewed_recipient_key_over_ipc() {
    let dir = tempdir().unwrap();
    let socket = dir.path().join("quiet-group.sock");
    let store = Store::shared();
    add_collaboration_agent(&store, "%1", "caller", AgentKind::Codex).await;
    add_collaboration_agent(&store, "%2", "peer", AgentKind::ClaudeCode).await;
    let mailbox = CollaborationStore::in_memory(CollaborationOptions::default());
    let (stop, serving) = wait_test_server(&socket, &store, &mailbox).await;
    let client = Client::new(socket);
    let context = client
        .collaboration_context(&pane_origin("%1"))
        .await
        .unwrap();
    let mut rows = Vec::new();
    for _ in 0..3 {
        let mut row = mailbox
            .create(
                context.current.clone(),
                context.peers[0].clone(),
                collaboration::NewRequest {
                    kind: collaboration::RequestKind::Notice,
                    expects_reply: false,
                    body: "quiet".into(),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        row.created_at -= time::Duration::days(2);
        rows.push(row);
    }
    mailbox.put_rows_for_test(&rows).await;
    let preview = client
        .collaboration_expire_summary(86_400, true, true, None)
        .await
        .unwrap();
    let key = preview.requests[0].recipient_key.clone().unwrap();
    assert!(!key.contains("peer"));
    let ids = vec![rows[0].id.clone(), rows[1].id.clone()];
    assert!(client
        .collaboration_expire_quiet_group(86_400, "rcpt-bogus", &ids)
        .await
        .is_err());
    let done = client
        .collaboration_expire_quiet_group(86_400, &key, &ids)
        .await
        .unwrap();
    assert_eq!(done.total, 2);
    assert!(done.requests.iter().all(|s| s.recipient_key.is_none()));
    let untouched = mailbox.row_for_test(&rows[2].id).await.unwrap();
    assert_eq!(untouched.status, collaboration::RequestStatus::Queued);
    stop.send(()).unwrap();
    serving.await.unwrap();
}

#[tokio::test]
async fn quiet_group_expiry_fails_closed_on_a_daemon_without_the_operation() {
    let dir = tempdir().unwrap();
    let socket = dir.path().join("quiet-group-old.sock");
    let listener = crate::transport::Listener::bind(&socket).unwrap();
    let server = tokio::spawn(async move {
        let stream = listener.accept().await.unwrap();
        let mut reader = BufReader::new(stream);
        let mut line = String::new();
        while reader.read_line(&mut line).await.unwrap() != 0 {
            let request: serde_json::Value = serde_json::from_str(&line).unwrap();
            assert_eq!(
                request["kind"], "hello",
                "no mutation may reach an old daemon"
            );
            reader.get_mut().write_all(b"{\"ok\":true,\"protocol\":6,\"capabilities\":[\"collaboration_expire_filtered_v2\",\"collaboration_expire_summary_v1\"]}\n").await.unwrap();
            line.clear();
        }
    });
    let error = Client::new(socket)
        .collaboration_expire_quiet_group(86_400, "rcpt-0", &["quiet-notice".to_string()])
        .await
        .unwrap_err();
    assert!(error.to_string().contains("quiet group expiry"));
    server.await.unwrap();
}

#[tokio::test]
async fn a_session_pin_reaches_that_session_or_nothing() {
    let dir = tempdir().unwrap();
    let socket = dir.path().join("session-pin.sock");
    let store = Store::shared();
    // `%1` now runs `s-new`, which replaced `s-old`.
    add_collaboration_agent(&store, "%1", "s-new", AgentKind::ClaudeCode).await;
    let mailbox = CollaborationStore::in_memory(CollaborationOptions::default());
    let (stop, serving) = wait_test_server(&socket, &store, &mailbox).await;
    let client = Client::new(socket);
    let console = CollaborationOrigin {
        console: true,
        ..pane_origin("%1")
    };
    let request = || NewRequest {
        body: "follow-up".into(),
        expects_reply: false,
        notify: Some(true),
        kind: collaboration::RequestKind::Task,
        ..NewRequest::default()
    };
    // The replaced session, a path-shaped id (never read as a slot), and an
    // empty id: refused, and nothing is stored.
    for target in [
        "session:s-old",
        "session:webapp/ENG-7345/reviewer",
        "session:webapp/ENG-7345/@s-new",
        "session:",
    ] {
        assert!(
            client
                .collaboration_send(&console, target, &request())
                .await
                .is_err(),
            "{target}"
        );
    }
    assert!(mailbox.undelivered_requests().await.is_empty());
    let sent = client
        .collaboration_send(&console, "session:s-new", &request())
        .await
        .unwrap();
    assert_eq!(sent.to.agent_session_id, "s-new");
    assert!(sent.to_slot.is_none(), "a session pin records no slot");
    let _ = stop.send(());
    serving.await.unwrap();
}

/// A paired device's peek and answer over IPC: every free-text field that
/// is one of tend's external wake prompts reads the placeholder (as well as
/// external ids being redacted), the answer's echo included.
#[tokio::test]
async fn device_peek_and_reply_hide_external_wake_text() {
    let dir = tempdir().unwrap();
    let socket = dir.path().join("device-wake.sock");
    let store = Store::shared();
    add_collaboration_agent(&store, "%1", "caller", AgentKind::Codex).await;
    let backend: SharedBackend =
        CountingPaneBackend::new(HostKind::Tmux, vec![collaboration_test_pane("%1", "0")]);
    let mailbox = CollaborationStore::in_memory(CollaborationOptions::default());
    let server = Server::new(socket.clone(), store)
        .with_backends(vec![backend])
        .with_collaboration(mailbox.clone());
    let (shutdown, rx) = broadcast::channel(1);
    let serving = tokio::spawn(async move { server.run(rx).await.unwrap() });
    wait_for_socket(&socket).await;
    let client = Client::new(socket.clone());
    let origin = CollaborationOrigin {
        pane: "%1".into(),
        socket: Some("default".into()),
        console: true,
        agent_session_id: None,
        exact_session: false,
    };
    let context = client.collaboration_context(&origin).await.unwrap();
    let wake = "[tend] a question from an external participant: which repo?";
    assert!(crate::collaboration::external_wake_prompt(wake));
    let request = mailbox
        .create(
            context.peers[0].clone(),
            context.current.clone(),
            collaboration::NewRequest {
                body: wake.into(),
                kind: collaboration::RequestKind::Question,
                human_action: Some(collaboration::HumanAction::Choice),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let placeholder = crate::collaboration::redact::PLACEHOLDER;
    let peek = client
        .collaboration_peek_for_device(&origin, &request.id)
        .await
        .unwrap();
    assert_eq!(peek.body, placeholder);
    // An endpoint's generated id glued to an external row's id, in either
    // order, and three in one word: none is left in a device's peek.
    let identity = crate::collaboration::redact::SAMPLE_IDENTITY;
    let participant = &identity["external:".len()..identity.rfind(':').unwrap()];
    let engagement = &identity[identity.rfind(':').unwrap() + 1..];
    let row = "xreq_18f16a13f0f4cec8_6_x";
    let glued = mailbox
        .create(
            context.peers[0].clone(),
            context.current.clone(),
            collaboration::NewRequest {
                body: format!(
                    "see {participant}-{row} and {row}-{engagement} and {participant}-{row}-{engagement}"
                ),
                kind: collaboration::RequestKind::Question,
                human_action: Some(collaboration::HumanAction::Choice),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let peek = client
        .collaboration_peek_for_device(&origin, &glued.id)
        .await
        .unwrap();
    assert_eq!(
        peek.body,
        format!("see {placeholder} and {placeholder} and {placeholder}")
    );
    let replied = raw_call(
        &socket,
        &serde_json::json!({
            "protocol": crate::ipc::PROTOCOL_VERSION,
            "kind": "collaboration_reply",
            "origin": origin,
            "request_id": request.id,
            "status": "completed",
            "body": "[tend] reply for an external participant: use main",
            "artifacts": [],
            "device": true,
        }),
    )
    .await;
    assert_eq!(replied["ok"], true, "{replied}");
    let text = replied["collaboration_request"].to_string();
    assert!(!text.contains("external participant"), "{replied}");
    assert_eq!(replied["collaboration_request"]["body"], placeholder);
    shutdown.send(()).unwrap();
    serving.await.unwrap();
}

/// Only the operator console reads the decision queue and history whole.
/// Any other IPC caller (an agent's pane) reads them as a paired device
/// does, whatever it asks for: a review summary naming an external row
/// reads generic, external cards stay out, and no card carries its
/// operator-only legacy revision. The console's ordinary read keeps the
/// operator's words.
#[tokio::test]
async fn a_non_console_ipc_read_of_the_queue_is_the_devices() {
    let dir = tempdir().unwrap();
    let socket = dir.path().join("queue-scope.sock");
    let store = Store::shared();
    let mailbox = CollaborationStore::in_memory(CollaborationOptions::default());
    let (stop, serving) = wait_test_server(&socket, &store, &mailbox).await;
    let call = |request: serde_json::Value| {
        let socket = socket.clone();
        async move {
            let mut full = serde_json::json!({"protocol": PROTOCOL_VERSION});
            full.as_object_mut()
                .unwrap()
                .extend(request.as_object().unwrap().clone());
            let reply = raw_call(&socket, &full).await;
            assert_eq!(reply["ok"], true, "{reply}");
            reply
        }
    };
    let hidden = "Merged after xreq_18e7f3fc81ee47e8_36_x";
    call(serde_json::json!({"kind": "review_create", "review": {
        "target": {"kind": "session", "session_id": "s1"},
        "summary": hidden,
        "requested_by": {"kind": "agent"},
    }}))
    .await;
    let console = serde_json::json!({"pane": "", "console": true});
    let pane = serde_json::json!({"pane": "%1", "console": false});
    let owner = call(serde_json::json!({"kind": "decision_queue", "limit": 10,
        "origin": console}))
    .await;
    let owner = owner.to_string();
    assert!(
        owner.contains(hidden) && owner.contains("legacy_revision"),
        "{owner}"
    );
    // The operator's ordinary read (`decision_ordinary_v1`) is in the
    // operator's words; asked by anyone else, it is the device's.
    assert!(crate::ipc::protocol::CAPABILITIES
        .contains(&crate::decision_queue::DECISION_ORDINARY_CAPABILITY));
    let ordinary = call(serde_json::json!({"kind": "decision_queue", "limit": 10,
        "origin": console, "external": "ordinary"}))
    .await
    .to_string();
    assert!(
        ordinary.contains(hidden) && ordinary.contains("legacy_revision"),
        "{ordinary}"
    );
    for external in ["include", "only", "hide", "ordinary"] {
        let read = call(serde_json::json!({"kind": "decision_queue", "limit": 10,
            "origin": pane, "external": external}))
        .await;
        let text = read.to_string();
        assert!(!text.contains("xreq_"), "{external}: {text}");
        assert!(!text.contains("legacy_revision"), "{external}: {text}");
        assert!(text.contains("card_keys"), "{external}: {text}");
    }
    call(
        serde_json::json!({"kind": "review_record", "disposition": "accepted",
        "review": {"target": {"kind": "session", "session_id": "s2"}, "summary": hidden,
                   "idempotency_key": "decided:1", "requested_by": {"kind": "agent"}}}),
    )
    .await;
    let owner = call(serde_json::json!({"kind": "decision_history", "limit": 10,
        "origin": console}))
    .await;
    assert!(owner.to_string().contains(hidden), "{owner}");
    let history = call(serde_json::json!({"kind": "decision_history", "limit": 10,
        "origin": pane}))
    .await;
    assert!(!history.to_string().contains("xreq_"), "{history}");
    let _ = stop.send(());
    serving.await.unwrap();
}

const BATCH_REVIEW: &str = "Merged after xreq_18e7f3fc81ee47e8_36_x";
const BATCH_QUESTION: &str = "Which repository should the participant use?";

/// A server whose `hide`, `ordinary` and `only` queues all differ: a review
/// a device reads in other words, and an external participant's question.
async fn queue_batch_server(
    socket: &Path,
) -> (
    Arc<CollaborationAuditLog>,
    broadcast::Sender<()>,
    tokio::task::JoinHandle<()>,
) {
    let audit = CollaborationAuditLog::in_memory();
    let mailbox = CollaborationStore::in_memory(CollaborationOptions::default());
    let from: collaboration::Participant = serde_json::from_value(serde_json::json!({
        "agent_kind": "codex", "agent_session_id": "external:p1:e1", "pane": "%1",
        "room": {"host": "tmux", "window_id": "@1"}, "state": "idle",
    }))
    .unwrap();
    mailbox
        .create(
            from,
            collaboration::Participant::operator_console(),
            collaboration::NewRequest {
                body: BATCH_QUESTION.into(),
                human_action: Some(collaboration::HumanAction::Choice),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let server = Server::new(socket.to_path_buf(), Store::shared())
        .with_collaboration(mailbox)
        .with_collaboration_audit(audit.clone());
    let (stop, rx) = broadcast::channel(1);
    let serving = tokio::spawn(async move { server.run(rx).await.unwrap() });
    wait_for_socket(socket).await;
    let created = raw_call(
        socket,
        &serde_json::json!({
            "protocol": PROTOCOL_VERSION, "kind": "review_create", "review": {
                "target": {"kind": "session", "session_id": "s1"},
                "summary": BATCH_REVIEW,
                "requested_by": {"kind": "agent"},
            },
        }),
    )
    .await;
    assert_eq!(created["ok"], true, "{created}");
    (audit, stop, serving)
}

/// Each read of a `decision_queues` batch answers what its own
/// `decision_queue` read would, against its own validator only, and leaves
/// that outcome on its own ledger line.
#[tokio::test]
async fn a_queue_batch_answers_and_audits_each_read_as_its_own() {
    use crate::fleet::{DecisionQueueBatchRead, FleetCommandResult};
    let dir = tempdir().unwrap();
    let socket = dir.path().join("queue-batch.sock");
    let (audit, stop, serving) = queue_batch_server(&socket).await;
    let origin = crate::decision_queue::operator_origin();

    // A single read is stamped with a token only when it sends a validator,
    // so each sends a stale one; the batch stamps every read.
    let mut singles = HashMap::new();
    for external in ["hide", "ordinary", "only"] {
        let single = raw_call(
            &socket,
            &serde_json::json!({
                "protocol": PROTOCOL_VERSION, "kind": "decision_queue", "limit": 10,
                "origin": origin, "external": external, "if_unchanged": "dq1:stale",
            }),
        )
        .await;
        assert_eq!(single["ok"], true, "{single}");
        let queue: crate::decision_queue::PendingQueue =
            serde_json::from_value(single["decision_queue"].clone()).unwrap();
        let token = single["decision_queue_token"].as_str().unwrap().to_owned();
        let text = single.to_string();
        assert_eq!(text.contains(BATCH_REVIEW), external == "ordinary");
        assert_eq!(text.contains(BATCH_QUESTION), external == "only");
        assert!(external != "hide" || !text.contains("xreq_"), "{text}");
        singles.insert(external, (queue, token));
    }
    let token = |external: &str| Some(singles[external].1.as_str());

    // (filter, validator sent, conditional outcome). The second batch swaps
    // two filters' validators: neither may match the other's queue.
    for reads in [
        vec![
            ("hide", Some("dq1:stale"), Some(false)),
            ("ordinary", token("ordinary"), Some(true)),
            ("only", None, None),
        ],
        vec![
            ("ordinary", token("hide"), Some(false)),
            ("hide", token("ordinary"), Some(false)),
            ("only", token("only"), Some(true)),
        ],
        vec![
            ("only", token("only"), Some(true)),
            ("ordinary", None, None),
        ],
    ] {
        audit.flush().await;
        let before = audit.entries().await.len();
        let sent: Vec<DecisionQueueBatchRead> = reads
            .iter()
            .map(|(external, held, _)| DecisionQueueBatchRead {
                request_id: format!("read-{external}"),
                limit: 10,
                external: serde_json::from_value((*external).into()).unwrap(),
                if_unchanged: held.map(str::to_owned),
            })
            .collect();
        let reply = raw_call(
            &socket,
            &serde_json::json!({
                "protocol": PROTOCOL_VERSION, "kind": "decision_queues",
                "origin": origin, "reads": sent,
            }),
        )
        .await;
        assert_eq!(reply["ok"], true, "{reply}");
        assert!(reply.get("decision_queues_split").is_none(), "{reply}");
        let expected: Vec<_> = reads
            .iter()
            .map(|(external, held, _)| {
                let (queue, token) = &singles[external];
                let result = FleetCommandResult::decision_queue_since(queue.clone(), *held);
                assert_eq!(result.decision_queue_token.as_ref(), Some(token));
                serde_json::json!({
                    "request_id": format!("read-{external}"), "external": external,
                    "result": {"Ok": result},
                })
            })
            .collect();
        assert_eq!(reply["decision_queues"], serde_json::json!(expected));

        audit.flush().await;
        let entries = audit.entries().await.split_off(before);
        assert_eq!(entries.len(), reads.len(), "{entries:?}");
        for (read, (external, _, outcome)) in sent.iter().zip(&reads) {
            let line = entries
                .iter()
                .find(|entry| entry.decision_filter == Some(read.external))
                .unwrap();
            assert!(line.ok && line.decision_relay, "{line:?}");
            assert_eq!(line.conditional_unchanged, *outcome, "{external}");
        }
    }
    stop.send(()).unwrap();
    serving.await.unwrap();
}

/// Only the operator console reads a batch. Unlike `decision_queue`, which
/// gives another caller the device's view, a batch is refused whole: no
/// queue text or external card in the reply, no read in the ledger.
#[tokio::test]
async fn a_queue_batch_shows_a_non_console_caller_nothing() {
    let dir = tempdir().unwrap();
    let socket = dir.path().join("queue-batch-refused.sock");
    let (audit, stop, serving) = queue_batch_server(&socket).await;
    let denied = collaboration::CollaborationError::ScopeDenied.to_string();
    for origin in [
        serde_json::Value::Null,
        serde_json::json!({"pane": "%1", "console": false}),
    ] {
        let reply = raw_call(
            &socket,
            &serde_json::json!({
                "protocol": PROTOCOL_VERSION, "kind": "decision_queues", "origin": origin,
                "reads": [
                    {"request_id": "a", "limit": 10, "external": "ordinary"},
                    {"request_id": "b", "limit": 10, "external": "only"},
                ],
            }),
        )
        .await;
        assert_eq!(reply["ok"], false, "{reply}");
        assert_eq!(reply["error"], denied);
        assert!(reply.get("decision_queues").is_none(), "{reply}");
        let text = reply.to_string();
        assert!(
            !text.contains(BATCH_REVIEW) && !text.contains(BATCH_QUESTION),
            "{text}"
        );
    }
    audit.flush().await;
    let entries = audit.entries().await;
    assert!(
        entries
            .iter()
            .all(|entry| entry.operation != CollaborationAuditOperation::DecisionQueue),
        "{entries:?}"
    );
    stop.send(()).unwrap();
    serving.await.unwrap();
}
