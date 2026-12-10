//! Boundary tests for the external participant mailbox endpoint (P1 stream B).
//!
//! Every test here guards one line of the contract's "메일박스에 필요한 변경":
//! external endpoints are excluded from wake/hook/adoption/successor/slot, a
//! `RecipientSlot` never reassigns external work, reply wakes accrue only for
//! pane senders, the dispatched attempt gates claim/update/submit, generation
//! is required, cancel is allowed after claim and late submissions are recorded
//! but not promoted, events share the mutation's transaction with a per-endpoint
//! monotonic seq, and existing pane/console rows still decode.

use super::*;

fn pane(pane: &str, session: &str) -> Participant {
    Participant {
        launch_purpose: LaunchPurpose::Worker,
        verified_launch_id: None,
        draining: false,
        agent_kind: AgentKind::Codex,
        agent_session_id: session.into(),
        pane: pane.into(),
        socket: Some("default".into()),
        room: RoomId {
            host: "tmux".into(),
            socket: Some("default".into()),
            window_id: "@1".into(),
        },
        tmux_session_id: Some("$1".into()),
        tmux_session_name: Some("main".into()),
        window_name: Some("feature".into()),
        state: AgentState::Idle,
        cwd: Some(crate::test_paths::abs("/repo")),
        alias: None,
        roles: Vec::new(),
        console: false,
        external: None,
    }
}

fn contract() -> TaskContract {
    TaskContract {
        version: 1,
        task_id: "T-1".into(),
        objective: "do the thing".into(),
        acceptance_criteria: vec!["it works".into()],
        basis_revision: None,
        inputs: Vec::new(),
    }
}

fn dispatch_input() -> NewRequest {
    NewRequest {
        kind: RequestKind::Task,
        body: "subtask body".into(),
        expects_reply: true,
        task_contract: Some(contract()),
        ..Default::default()
    }
}

fn passing_report(attempt_id: &str) -> TaskReport {
    TaskReport {
        attempt_id: attempt_id.into(),
        basis_revision: None,
        criteria: vec![CriterionReport {
            criterion: 0,
            outcome: CriterionOutcome::Pass,
            evidence: vec![EvidenceReference {
                kind: EvidenceKind::AgentEvent,
                locator: "log://run/1".into(),
                sha256: None,
            }],
        }],
        evidence: Vec::new(),
    }
}

#[tokio::test]
async fn dispatch_requires_a_contract_and_an_external_endpoint() {
    let store = CollaborationStore::in_memory(CollaborationOptions::default());
    let from = pane("%1", "owner");
    let endpoint = Participant::external("dots", "eng-1");

    // No contract: refused.
    let mut no_contract = dispatch_input();
    no_contract.task_contract = None;
    assert!(matches!(
        store
            .external_dispatch(from.clone(), endpoint.clone(), no_contract)
            .await,
        Err(CollaborationError::InvalidTaskContract(_))
    ));

    // A pane recipient is not an external endpoint: refused before any write.
    assert!(matches!(
        store
            .external_dispatch(from.clone(), pane("%2", "worker"), dispatch_input())
            .await,
        Err(CollaborationError::NotParticipant(_))
    ));

    // Console is not external either.
    assert!(matches!(
        store
            .external_dispatch(
                from.clone(),
                Participant::console(from.room.clone()),
                dispatch_input()
            )
            .await,
        Err(CollaborationError::NotParticipant(_))
    ));

    let request = store
        .external_dispatch(from, endpoint, dispatch_input())
        .await
        .unwrap();
    assert_eq!(request.status, RequestStatus::Queued);
    assert!(request.attempt.is_some(), "dispatch creates the attempt");
    // The external request reserves no local checkout path.
    assert!(request.execute_scope.as_ref().is_none_or(Vec::is_empty));
}

#[tokio::test]
async fn external_endpoints_are_excluded_from_wake_and_successor_and_slot() {
    let store = CollaborationStore::in_memory(CollaborationOptions::default());
    let from = pane("%1", "owner");
    let endpoint = Participant::external("dots", "eng-1");
    let request = store
        .external_dispatch(from, endpoint.clone(), dispatch_input())
        .await
        .unwrap();

    // Never offered to the pane waker.
    assert!(
        store.pending_unnotified().await.is_empty(),
        "external request must not be a pane wake"
    );
    assert!(
        store
            .undelivered_requests()
            .await
            .iter()
            .all(|r| r.id != request.id),
        "external request must not be rebindable to a pane"
    );

    // No pane agent, console, or slot can address the endpoint.
    assert!(!addresses(&request.to, &pane("%2", "worker")));
    assert!(!addresses(
        &request.to,
        &Participant::console(request.to.room.clone())
    ));
    assert!(successor_for(&request, &[pane("%2", "worker")], &[], &[]).is_none());
    let slot = RecipientSlot {
        room: pane("%2", "worker").room,
        workspace_id: None,
        work_id: None,
        role: None,
        alias: None,
    };
    assert!(
        !slot.held_by(&endpoint, &[]),
        "an external endpoint never holds a pane-based slot"
    );
    assert!(
        !peer_input_ready(&endpoint, &[]),
        "a no-pane endpoint is never ready for input"
    );
}

#[tokio::test]
async fn claim_accepts_only_the_dispatched_attempt() {
    let store = CollaborationStore::in_memory(CollaborationOptions::default());
    let endpoint = Participant::external("dots", "eng-1");
    let request = store
        .external_dispatch(pane("%1", "owner"), endpoint.clone(), dispatch_input())
        .await
        .unwrap();
    let attempt = request.attempt.as_ref().unwrap().id.clone();

    // A wrong attempt id is refused.
    assert!(matches!(
        store
            .external_claim(&endpoint, &request.id, "not-the-attempt")
            .await,
        Err(CollaborationError::InvalidTaskContract(_))
    ));

    let claimed = store
        .external_claim(&endpoint, &request.id, &attempt)
        .await
        .unwrap();
    assert_eq!(claimed.status, RequestStatus::Claimed);
    // Re-claiming the same attempt is idempotent.
    let again = store
        .external_claim(&endpoint, &request.id, &attempt)
        .await
        .unwrap();
    assert_eq!(again.status, RequestStatus::Claimed);
}

#[tokio::test]
async fn update_and_submit_require_the_attempt_and_generation() {
    let store = CollaborationStore::in_memory(CollaborationOptions::default());
    let endpoint = Participant::external("dots", "eng-1");
    let request = store
        .external_dispatch(pane("%1", "owner"), endpoint.clone(), dispatch_input())
        .await
        .unwrap();
    let attempt = request.attempt.as_ref().unwrap().id.clone();
    store
        .external_claim(&endpoint, &request.id, &attempt)
        .await
        .unwrap();

    // A stale generation is refused.
    assert!(matches!(
        store
            .external_update(&endpoint, &request.id, &attempt, 7, "progress".into())
            .await,
        Err(CollaborationError::Changed { .. })
    ));
    // A wrong attempt is refused.
    assert!(matches!(
        store
            .external_update(&endpoint, &request.id, "wrong", 0, "progress".into())
            .await,
        Err(CollaborationError::InvalidTaskContract(_))
    ));
    let updated = store
        .external_update(&endpoint, &request.id, &attempt, 0, "progress".into())
        .await
        .unwrap();
    assert_eq!(updated.generation(), 1);
    // The update appended a conversation entry authored by the endpoint; it is
    // metadata on the request, not a pane wake (no pane to wake).
    assert!(store.pending_unnotified().await.is_empty());

    // Submit against the stale generation 0 is refused.
    assert!(matches!(
        store
            .external_submit(
                &endpoint,
                &request.id,
                &attempt,
                0,
                RequestStatus::Completed,
                "done".into(),
                passing_report(&attempt),
            )
            .await,
        Err(CollaborationError::Changed { .. })
    ));
    let done = store
        .external_submit(
            &endpoint,
            &request.id,
            &attempt,
            1,
            RequestStatus::Completed,
            "done".into(),
            passing_report(&attempt),
        )
        .await
        .unwrap();
    assert_eq!(done.status, RequestStatus::Completed);
    assert!(done.reply.is_some());
}

#[tokio::test]
async fn cancel_is_allowed_after_claim_and_late_submission_is_not_promoted() {
    let store = CollaborationStore::in_memory(CollaborationOptions::default());
    let endpoint = Participant::external("dots", "eng-1");
    let request = store
        .external_dispatch(pane("%1", "owner"), endpoint.clone(), dispatch_input())
        .await
        .unwrap();
    let attempt = request.attempt.as_ref().unwrap().id.clone();
    store
        .external_claim(&endpoint, &request.id, &attempt)
        .await
        .unwrap();

    let cancelled = store.external_cancel(&endpoint, &request.id).await.unwrap();
    assert_eq!(cancelled.status, RequestStatus::Cancelled);

    // A submission after cancel is recorded as history, never promoted.
    let after = store
        .external_submit(
            &endpoint,
            &request.id,
            &attempt,
            0,
            RequestStatus::Completed,
            "late done".into(),
            passing_report(&attempt),
        )
        .await
        .unwrap();
    assert_eq!(after.status, RequestStatus::Cancelled, "stays cancelled");
    assert!(after.reply.is_none(), "late report is not the reply");
    assert_eq!(after.late_replies.len(), 1, "late report kept as history");
}

#[tokio::test]
async fn reply_wake_never_accrues_for_an_external_sender() {
    // An external endpoint is never owed a wake, even as a sender: it has no
    // pane. (It cannot dispatch via this path, but the predicate must hold.)
    let mut request = CollaborationRequest {
        from: Participant::external("dots", "eng-1"),
        to: pane("%1", "owner"),
        reply: Some(CollaborationReply {
            status: RequestStatus::Completed,
            body: "answer".into(),
            report: None,
            operator_approval: None,
            artifacts: Vec::new(),
            at: OffsetDateTime::now_utc(),
            submission: None,
        }),
        status: RequestStatus::Completed,
        reply_wake: None,
        ..skeleton()
    };
    assert!(
        !request.reply_wake_owed(),
        "external sender is never owed a reply wake"
    );
    // A pane sender in the same shape still is.
    request.from = pane("%2", "sender");
    assert!(request.reply_wake_owed());
}

#[tokio::test]
async fn events_are_monotonic_per_endpoint_and_survive_reload() {
    let dir = tempfile::tempdir().unwrap();
    let options = CollaborationOptions {
        path: Some(dir.path().join("mailbox.sqlite3")),
        ..Default::default()
    };
    let store = CollaborationStore::load(options.clone()).await.unwrap();
    let a = Participant::external("dots", "eng-1");
    let b = Participant::external("muse", "eng-2");

    let ra = store
        .external_dispatch(pane("%1", "owner"), a.clone(), dispatch_input())
        .await
        .unwrap();
    let attempt = ra.attempt.as_ref().unwrap().id.clone();
    store.external_claim(&a, &ra.id, &attempt).await.unwrap();
    store
        .external_dispatch(pane("%1", "owner"), b.clone(), dispatch_input())
        .await
        .unwrap();

    let events_a = store.external_events(&a, 0, 256).await.unwrap();
    assert_eq!(
        events_a.iter().map(|e| e.seq).collect::<Vec<_>>(),
        vec![1, 2],
        "per-endpoint seq is dense and increasing"
    );
    assert_eq!(events_a[0].kind, ExternalEventKind::Dispatched);
    assert_eq!(events_a[1].kind, ExternalEventKind::Claimed);
    // The other endpoint has its own independent sequence.
    let events_b = store.external_events(&b, 0, 256).await.unwrap();
    assert_eq!(events_b.len(), 1);
    assert_eq!(events_b[0].seq, 1);

    // The cursor skips already-seen events.
    assert_eq!(store.external_events(&a, 1, 256).await.unwrap().len(), 1);

    // Events are durable: a reload reads the same feed (same transaction as the
    // mailbox mutation means they are always present together).
    let reloaded = CollaborationStore::load(options).await.unwrap();
    let after_reload = reloaded.external_events(&a, 0, 256).await.unwrap();
    assert_eq!(after_reload, events_a);
}

#[tokio::test]
async fn legacy_pane_and_console_rows_decode_without_the_external_field() {
    // A row serialized before `external` existed has no such key. It must still
    // decode, with `external` defaulting to absent (a pane/console endpoint).
    let dir = tempfile::tempdir().unwrap();
    let options = CollaborationOptions {
        path: Some(dir.path().join("mailbox.sqlite3")),
        ..Default::default()
    };
    // Build a request, strip the `external` key from both participants' JSON to
    // emulate an older schema, and write it straight into the table.
    let store = CollaborationStore::load(options.clone()).await.unwrap();
    let request = store
        .create(
            pane("%1", "sender"),
            Participant::console(pane("%1", "sender").room),
            NewRequest {
                kind: RequestKind::Question,
                body: "legacy question".into(),
                expects_reply: true,
                human_action: Some(HumanAction::Information),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let mut value = serde_json::to_value(&request).unwrap();
    // Remove the field from the serialized `from`/`to` to mimic an old row.
    for side in ["from", "to"] {
        if let Some(obj) = value.get_mut(side).and_then(|v| v.as_object_mut()) {
            obj.remove("external");
        }
    }
    let legacy_json = serde_json::to_string(&value).unwrap();
    let decoded: CollaborationRequest = serde_json::from_str(&legacy_json).unwrap();
    assert!(decoded.from.external.is_none());
    assert!(decoded.to.external.is_none());
    assert!(!decoded.from.is_external());
    assert_eq!(decoded.body, "legacy question");
}

// ---- Regression tests for review findings -------------------------------

#[tokio::test]
async fn a_claimed_external_request_is_never_a_recovery_item() {
    // Finding #1: reconcile keyed on agents/sessions would see an external
    // endpoint (no agent row) as a broken binding and open a false human
    // recovery item. A claimed external request must stay quiet forever.
    let store = CollaborationStore::in_memory(CollaborationOptions::default());
    let endpoint = Participant::external("dots", "eng-1");
    let request = store
        .external_dispatch(pane("%1", "owner"), endpoint.clone(), dispatch_input())
        .await
        .unwrap();
    let attempt = request.attempt.as_ref().unwrap().id.clone();
    store
        .external_claim(&endpoint, &request.id, &attempt)
        .await
        .unwrap();
    // No live agents at all: the recovery window would otherwise fire.
    store.reconcile_peer_interruptions(&[]).await.unwrap();
    let row = store.row_for_test(&request.id).await.unwrap();
    assert!(
        !row.peer_interrupted(),
        "external claim must not be interrupted"
    );
    assert!(
        store.pending_human_notifications().await.is_empty(),
        "no false recovery item for an external request"
    );
}

#[tokio::test]
async fn submit_generation_fence_is_checked_at_the_write() {
    // Finding #2: the fence must hold against a concurrent local update between
    // a pre-check and the write. Submit against gen 0 must fail once the sender
    // has advanced the generation to 1.
    let store = CollaborationStore::in_memory(CollaborationOptions::default());
    let endpoint = Participant::external("dots", "eng-1");
    let sender = pane("%1", "owner");
    let request = store
        .external_dispatch(sender.clone(), endpoint.clone(), dispatch_input())
        .await
        .unwrap();
    let attempt = request.attempt.as_ref().unwrap().id.clone();
    store
        .external_claim(&endpoint, &request.id, &attempt)
        .await
        .unwrap();
    // The local sender leaves an update, advancing generation to 1.
    store
        .update_request(&sender, &request.id, "please also cover X".into())
        .await
        .unwrap();
    // A report built against the stale generation 0 is refused at the write.
    assert!(matches!(
        store
            .external_submit(
                &endpoint,
                &request.id,
                &attempt,
                0,
                RequestStatus::Completed,
                "done".into(),
                passing_report(&attempt),
            )
            .await,
        Err(CollaborationError::Changed { .. })
    ));
    let row = store.row_for_test(&request.id).await.unwrap();
    assert!(row.reply.is_none(), "stale report must not be promoted");
}

#[tokio::test]
async fn dispatch_retry_with_same_dispatch_id_adds_no_second_event() {
    // Finding #3: an idempotent re-create returns the stored row unchanged, so
    // no duplicate Dispatched event is written.
    let store = CollaborationStore::in_memory(CollaborationOptions::default());
    let endpoint = Participant::external("dots", "eng-1");
    let mut input = dispatch_input();
    input.dispatch_id = Some(uuid::Uuid::new_v4().to_string());
    let first = store
        .external_dispatch(pane("%1", "owner"), endpoint.clone(), input.clone())
        .await
        .unwrap();
    let again = store
        .external_dispatch(pane("%1", "owner"), endpoint.clone(), input)
        .await
        .unwrap();
    assert_eq!(first.id, again.id);
    let events = store.external_events(&endpoint, 0, 256).await.unwrap();
    assert_eq!(
        events.iter().map(|e| e.kind).collect::<Vec<_>>(),
        vec![ExternalEventKind::Dispatched],
        "a retried dispatch adds no second event"
    );
}

#[tokio::test]
async fn generic_paths_emit_events_the_endpoint_can_see() {
    // Finding #4: changes through the ordinary mutators (a console answer via
    // update_request, a generic cancel_for, a terminal reply) must appear in
    // the feed — they are the only way the endpoint learns of them.
    let store = CollaborationStore::in_memory(CollaborationOptions::default());
    let endpoint = Participant::external("dots", "eng-1");
    let sender = pane("%1", "owner");
    let request = store
        .external_dispatch(sender.clone(), endpoint.clone(), dispatch_input())
        .await
        .unwrap();
    let attempt = request.attempt.as_ref().unwrap().id.clone();
    store
        .external_claim(&endpoint, &request.id, &attempt)
        .await
        .unwrap();
    // The local sender answers the endpoint's thread with update_request.
    store
        .update_request(&sender, &request.id, "here is the answer".into())
        .await
        .unwrap();
    // A generic cancel_for (not external_cancel) still feeds the endpoint.
    // cancel_for only cancels Queued, so use a fresh queued request.
    let queued = store
        .external_dispatch(sender.clone(), endpoint.clone(), {
            let mut i = dispatch_input();
            i.task_contract.as_mut().unwrap().task_id = "T-2".into();
            i
        })
        .await
        .unwrap();
    store.cancel_for(&sender, &queued.id).await.unwrap();

    let events = store.external_events(&endpoint, 0, 256).await.unwrap();
    let kinds: Vec<_> = events.iter().map(|e| e.kind).collect();
    assert!(
        kinds.contains(&ExternalEventKind::Updated),
        "a console answer via update_request feeds the endpoint: {kinds:?}"
    );
    assert!(
        kinds.contains(&ExternalEventKind::Cancelled),
        "a generic cancel_for feeds the endpoint: {kinds:?}"
    );
}

#[tokio::test]
async fn submit_emits_replied_on_promotion() {
    // Finding #4: a promoted terminal reply emits Replied.
    let store = CollaborationStore::in_memory(CollaborationOptions::default());
    let endpoint = Participant::external("dots", "eng-1");
    let request = store
        .external_dispatch(pane("%1", "owner"), endpoint.clone(), dispatch_input())
        .await
        .unwrap();
    let attempt = request.attempt.as_ref().unwrap().id.clone();
    store
        .external_claim(&endpoint, &request.id, &attempt)
        .await
        .unwrap();
    store
        .external_submit(
            &endpoint,
            &request.id,
            &attempt,
            0,
            RequestStatus::Completed,
            "done".into(),
            passing_report(&attempt),
        )
        .await
        .unwrap();
    let kinds: Vec<_> = store
        .external_events(&endpoint, 0, 256)
        .await
        .unwrap()
        .iter()
        .map(|e| e.kind)
        .collect();
    assert_eq!(
        kinds,
        vec![
            ExternalEventKind::Dispatched,
            ExternalEventKind::Claimed,
            ExternalEventKind::Replied,
        ]
    );
}

#[tokio::test]
async fn update_retry_is_idempotent_before_the_generation_check() {
    // Finding #6: a network retry of a successful update arrives with the old
    // generation. It must return the prior result, not a Changed error.
    let store = CollaborationStore::in_memory(CollaborationOptions::default());
    let endpoint = Participant::external("dots", "eng-1");
    let request = store
        .external_dispatch(pane("%1", "owner"), endpoint.clone(), dispatch_input())
        .await
        .unwrap();
    let attempt = request.attempt.as_ref().unwrap().id.clone();
    store
        .external_claim(&endpoint, &request.id, &attempt)
        .await
        .unwrap();
    let first = store
        .external_update(&endpoint, &request.id, &attempt, 0, "progress".into())
        .await
        .unwrap();
    assert_eq!(first.generation(), 1);
    // Retry with the SAME (stale) generation 0 and body: idempotent, no error.
    let retry = store
        .external_update(&endpoint, &request.id, &attempt, 0, "progress".into())
        .await
        .unwrap();
    assert_eq!(retry.generation(), 1, "retry returns the prior result");
    // Only one update event.
    let updated = store
        .external_events(&endpoint, 0, 256)
        .await
        .unwrap()
        .iter()
        .filter(|e| e.kind == ExternalEventKind::Updated)
        .count();
    assert_eq!(updated, 1);
}

#[tokio::test]
async fn endpoint_ids_are_validated_and_keys_are_unambiguous() {
    // Finding #7: ids with ':' or whitespace are refused, so the composite feed
    // key cannot collide between two distinct endpoints.
    let store = CollaborationStore::in_memory(CollaborationOptions::default());
    for (pid, eng) in [("a:b", "c"), ("a", "b:c"), ("", "x"), ("with space", "y")] {
        let bad = Participant::external(pid, eng);
        assert!(
            store
                .external_dispatch(pane("%1", "owner"), bad, dispatch_input())
                .await
                .is_err(),
            "id ({pid:?},{eng:?}) must be refused"
        );
    }
}

#[tokio::test]
async fn pruning_history_drops_the_feed() {
    // Finding #8: events are pruned with their request history, not left behind.
    let dir = tempfile::tempdir().unwrap();
    let options = CollaborationOptions {
        path: Some(dir.path().join("mailbox.sqlite3")),
        ..Default::default()
    };
    let store = CollaborationStore::load(options).await.unwrap();
    let endpoint = Participant::external("dots", "eng-1");
    let dispatched = store
        .external_dispatch(pane("%1", "owner"), endpoint.clone(), dispatch_input())
        .await
        .unwrap();
    assert_eq!(
        store
            .external_events(&endpoint, 0, 256)
            .await
            .unwrap()
            .len(),
        1
    );
    // Make the request terminal so prune_history is eligible to remove it.
    store
        .external_cancel(&endpoint, &dispatched.id)
        .await
        .unwrap();
    // Prune everything older than the far future: removes the request and feed.
    let cutoff = OffsetDateTime::now_utc() + time::Duration::days(3650);
    store.prune_history(cutoff).await.unwrap();
    assert!(
        store
            .external_events(&endpoint, 0, 256)
            .await
            .unwrap()
            .is_empty(),
        "the feed is pruned with its request history"
    );
}

/// A minimal request with pane endpoints, for predicate-only tests.
fn skeleton() -> CollaborationRequest {
    CollaborationRequest {
        dispatch_id: None,
        source_node_id: None,
        delegation_parent: None,
        interruption: None,
        retirement: None,
        human_action: None,
        fyi: false,
        seen: None,
        waiting_on_you: None,
        source_wait_since: None,
        id: "r-1".into(),
        from: pane("%2", "sender"),
        to: pane("%1", "owner"),
        initiator: None,
        execution_observation: None,
        updates: Vec::new(),
        provenance: None,
        kind: RequestKind::Task,
        body: "b".into(),
        expects_reply: true,
        notify: None,
        work_mode: WorkMode::ReadOnly,
        thread_id: Some("r-1".into()),
        parent_request_id: None,
        workspace_id: None,
        work_id: None,
        run_id: None,
        paths: Vec::new(),
        artifacts: Vec::new(),
        links: Vec::new(),
        withdrew_reply_wakes: Vec::new(),
        status: RequestStatus::Queued,
        created_at: OffsetDateTime::now_utc(),
        claimed_at: None,
        wake_delivery: None,
        notified_at: None,
        wake_prompt_observed_at: None,
        protected_review: None,
        reply_notified_at: None,
        reply_read_at: None,
        to_slot: None,
        rebound_from: Vec::new(),
        reply_wake: None,
        reply: None,
        task_contract: None,
        attempt: None,
        supersedes_request_id: None,
        superseded_by: None,
        late_replies: Vec::new(),
        user_authorized: false,
        turn_offer: None,
        decision: None,
        allow_path_overlap: false,
        execute_scope: None,
        sender_follow: None,
        wake_retry: None,
        system_ask: None,
        subject_check: None,
        subject_bindings: std::collections::BTreeMap::default(),
        closure: None,
    }
}
