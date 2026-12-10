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
            .external_update(&endpoint, &request.id, &attempt, 7, "progress".into(), None)
            .await,
        Err(CollaborationError::Changed { .. })
    ));
    // A wrong attempt is refused.
    assert!(matches!(
        store
            .external_update(&endpoint, &request.id, "wrong", 0, "progress".into(), None)
            .await,
        Err(CollaborationError::InvalidTaskContract(_))
    ));
    let updated = store
        .external_update(&endpoint, &request.id, &attempt, 0, "progress".into(), None)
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

    let events_a = store.external_events(&a, 0, 256).await.unwrap().events;
    assert_eq!(
        events_a.iter().map(|e| e.seq).collect::<Vec<_>>(),
        vec![1, 2],
        "per-endpoint seq is dense and increasing"
    );
    assert_eq!(events_a[0].kind, ExternalEventKind::Dispatched);
    assert_eq!(events_a[1].kind, ExternalEventKind::Claimed);
    // The other endpoint has its own independent sequence.
    let events_b = store.external_events(&b, 0, 256).await.unwrap().events;
    assert_eq!(events_b.len(), 1);
    assert_eq!(events_b[0].seq, 1);

    // The cursor skips already-seen events.
    assert_eq!(
        store
            .external_events(&a, 1, 256)
            .await
            .unwrap()
            .events
            .len(),
        1
    );

    // Events are durable: a reload reads the same feed (same transaction as the
    // mailbox mutation means they are always present together).
    let reloaded = CollaborationStore::load(options).await.unwrap();
    let after_reload = reloaded.external_events(&a, 0, 256).await.unwrap().events;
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
    // The endpoint leaves an update, advancing generation to 1. (After the
    // Round 4 security fix only the endpoint's own API writes the thread; the
    // generation still advances, which is what the fence checks.)
    store
        .external_update(
            &endpoint,
            &request.id,
            &attempt,
            request.generation(),
            "noting progress".into(),
            Some("g1".into()),
        )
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
    let events = store
        .external_events(&endpoint, 0, 256)
        .await
        .unwrap()
        .events;
    assert_eq!(
        events.iter().map(|e| e.kind).collect::<Vec<_>>(),
        vec![ExternalEventKind::Dispatched],
        "a retried dispatch adds no second event"
    );
}

#[tokio::test]
async fn external_mutators_emit_events_the_endpoint_can_see() {
    // Finding #4 + Round 4: changes to an external request must appear in the
    // feed — it is the only way the endpoint learns of them. After the Round 4
    // security fix the generic pane/console mutators (`update_request`,
    // `cancel_for`, `reply`) refuse to write into an external thread; the events
    // come only from the in-process external API the dashboard calls behind the
    // owner-approval gate.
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
    // A generic pane answer into the external thread is refused: only the
    // approved external API may write to it.
    assert!(
        matches!(
            store
                .update_request(&sender, &request.id, "here is the answer".into())
                .await,
            Err(CollaborationError::NotParticipant(_))
        ),
        "a pane update_request into an external thread must be refused"
    );
    // The endpoint's own update feeds an Updated event.
    store
        .external_update(
            &endpoint,
            &request.id,
            &attempt,
            request.generation(),
            "progress".into(),
            Some("u1".into()),
        )
        .await
        .unwrap();
    // A generic cancel_for of an external request is also refused.
    let queued = store
        .external_dispatch(sender.clone(), endpoint.clone(), {
            let mut i = dispatch_input();
            i.task_contract.as_mut().unwrap().task_id = "T-2".into();
            i
        })
        .await
        .unwrap();
    assert!(
        matches!(
            store.cancel_for(&sender, &queued.id).await,
            Err(CollaborationError::NotParticipant(_))
        ),
        "a generic cancel_for of an external request must be refused"
    );
    // external_cancel (the endpoint's own API) feeds a Cancelled event.
    store.external_cancel(&endpoint, &queued.id).await.unwrap();

    let events = store
        .external_events(&endpoint, 0, 256)
        .await
        .unwrap()
        .events;
    let kinds: Vec<_> = events.iter().map(|e| e.kind).collect();
    assert!(
        kinds.contains(&ExternalEventKind::Updated),
        "the endpoint's update feeds the endpoint: {kinds:?}"
    );
    assert!(
        kinds.contains(&ExternalEventKind::Cancelled),
        "external_cancel feeds the endpoint: {kinds:?}"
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
        .events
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
async fn update_retry_is_idempotent_by_explicit_key() {
    // Round 4: a network retry of a successful update arrives with the old
    // generation. It is recognised by the caller's explicit idempotency key —
    // not by matching text — and returns the prior result, not a Changed error.
    // Identical text under a NEW key is a new, separately recorded update.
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
        .external_update(
            &endpoint,
            &request.id,
            &attempt,
            0,
            "progress".into(),
            Some("k1".into()),
        )
        .await
        .unwrap();
    assert_eq!(first.generation(), 1);
    // Retry with the SAME key but the stale generation 0: idempotent, no error.
    let retry = store
        .external_update(
            &endpoint,
            &request.id,
            &attempt,
            0,
            "progress".into(),
            Some("k1".into()),
        )
        .await
        .unwrap();
    assert_eq!(
        retry.generation(),
        1,
        "a same-key retry returns the prior result"
    );
    // Identical text under a DIFFERENT key at the current generation is a NEW
    // update, recorded separately — text is never used to recognise a retry.
    let second = store
        .external_update(
            &endpoint,
            &request.id,
            &attempt,
            1,
            "progress".into(),
            Some("k2".into()),
        )
        .await
        .unwrap();
    assert_eq!(second.generation(), 2, "a new key records a new update");
    // Exactly two update events (the k1 retry added none).
    let updated = store
        .external_events(&endpoint, 0, 256)
        .await
        .unwrap()
        .events
        .iter()
        .filter(|e| e.kind == ExternalEventKind::Updated)
        .count();
    assert_eq!(updated, 2);
}

#[tokio::test]
async fn an_external_question_notifies_the_sender_by_metadata_not_a_wake() {
    // Round 4: an external endpoint's question/update must reach the local pane
    // sender as a metadata-only notification — the mailbox revision bumps so a
    // poller learns something changed and reads the body off the request
    // thread — never as a pane wake (there is no external pane to wake, and the
    // sender must not be woken on the endpoint's schedule either).
    let store = CollaborationStore::in_memory(CollaborationOptions::default());
    let sender = pane("%1", "owner");
    let endpoint = Participant::external("dots", "eng-1");
    let request = store
        .external_dispatch(sender.clone(), endpoint.clone(), dispatch_input())
        .await
        .unwrap();
    let attempt = request.attempt.as_ref().unwrap().id.clone();
    store
        .external_claim(&endpoint, &request.id, &attempt)
        .await
        .unwrap();
    let before = store.request_revision();
    let updated = store
        .external_update(
            &endpoint,
            &request.id,
            &attempt,
            request.generation(),
            "which config file?".into(),
            Some("q1".into()),
        )
        .await
        .unwrap();
    // The body is recorded on the thread (the sender reads it there)...
    assert_eq!(
        updated.updates.last().map(|u| u.body.as_str()),
        Some("which config file?")
    );
    // ...the revision moved, so a poller is notified without any body in the
    // signal itself (the revision carries none)...
    assert!(
        store.request_revision() > before,
        "an external update bumps the mailbox revision (the metadata notification)"
    );
    // ...and no pane wake is owed to anyone: not a direct-send wake, and not a
    // reply wake to the sender (the request is still open, not replied).
    assert!(store.pending_unnotified().await.is_empty());
    assert!(
        store.pending_reply_unnotified().await.is_empty(),
        "an open external request owes the sender no reply wake"
    );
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
            .events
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
            .events
            .is_empty(),
        "the feed is pruned with its request history"
    );
}

#[tokio::test]
async fn a_submission_after_cancel_is_recorded_late_regardless_of_generation() {
    // Round 4: once an external request is cancelled, any submission that lands
    // afterwards is recorded as history (never promoted), no matter what
    // generation it carries — the cancel-vs-submit decision and the generation
    // fence are made under the one `transaction_lock`, so a submit whose
    // generation was read before the cancel landed is still recorded late here
    // rather than rejected as `Changed`.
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
    // The sender cancels after the claim.
    store.external_cancel(&endpoint, &request.id).await.unwrap();
    // A submission that raced the cancel arrives with a now-irrelevant
    // generation (the endpoint still thought it was claimed at generation 0).
    // It must be recorded as a late reply, not rejected with Changed.
    let late = store
        .external_submit(
            &endpoint,
            &request.id,
            &attempt,
            0,
            RequestStatus::Completed,
            "work done anyway".into(),
            passing_report(&attempt),
        )
        .await
        .unwrap();
    assert_eq!(
        late.status,
        RequestStatus::Cancelled,
        "the request stays cancelled; the late report does not promote it"
    );
    assert!(late.reply.is_none(), "a late submission is never the reply");
    assert_eq!(
        late.late_replies.len(),
        1,
        "the late submission is retained as history"
    );
    // A second late submission with a *different* (equally irrelevant)
    // generation is still recorded late, confirming generation is ignored once
    // cancelled.
    let again = store
        .external_submit(
            &endpoint,
            &request.id,
            &attempt,
            99,
            RequestStatus::Failed,
            "actually failed".into(),
            passing_report(&attempt),
        )
        .await
        .unwrap();
    assert_eq!(again.late_replies.len(), 2);
    // The feed shows a Submitted event per late report, none promoted to Replied.
    let kinds: Vec<_> = store
        .external_events(&endpoint, 0, 256)
        .await
        .unwrap()
        .events
        .iter()
        .map(|e| e.kind)
        .collect();
    assert_eq!(
        kinds
            .iter()
            .filter(|k| **k == ExternalEventKind::Submitted)
            .count(),
        2
    );
    assert!(!kinds.contains(&ExternalEventKind::Replied));
}

#[tokio::test]
async fn pruning_never_reuses_a_sequence_number() {
    // Round 4: the per-endpoint high-water mark survives pruning, so a reader
    // holding cursor N is never shown a different, re-numbered event N. A cursor
    // older than what was retained is told to re-snapshot.
    let dir = tempfile::tempdir().unwrap();
    let options = CollaborationOptions {
        path: Some(dir.path().join("mailbox.sqlite3")),
        ..Default::default()
    };
    let store = CollaborationStore::load(options.clone()).await.unwrap();
    let endpoint = Participant::external("dots", "eng-1");
    let first = store
        .external_dispatch(pane("%1", "owner"), endpoint.clone(), dispatch_input())
        .await
        .unwrap();
    store.external_cancel(&endpoint, &first.id).await.unwrap();
    // The first endpoint feed has seqs 1 (dispatched) and 2 (cancelled).
    assert_eq!(
        store
            .external_events(&endpoint, 0, 256)
            .await
            .unwrap()
            .events
            .iter()
            .map(|e| e.seq)
            .collect::<Vec<_>>(),
        vec![1, 2]
    );
    // Prune the whole feed.
    let cutoff = OffsetDateTime::now_utc() + time::Duration::days(3650);
    store.prune_history(cutoff).await.unwrap();
    // A brand new dispatch to the SAME endpoint must NOT restart at seq 1: the
    // high-water mark persisted past the prune.
    let second = store
        .external_dispatch(pane("%1", "owner"), endpoint.clone(), dispatch_input())
        .await
        .unwrap();
    let feed = store.external_events(&endpoint, 0, 256).await.unwrap();
    assert_eq!(
        feed.events.iter().map(|e| e.seq).collect::<Vec<_>>(),
        vec![3],
        "a reused endpoint continues past the pruned high-water mark"
    );
    assert_eq!(second.id, second.id);
    // A reader whose cursor (1) is older than what is now retained learns it
    // must re-snapshot.
    let stale = store.external_events(&endpoint, 1, 256).await.unwrap();
    assert!(
        stale.snapshot_needed,
        "a cursor behind the retained window signals a re-snapshot"
    );
    // The high-water mark is durable across reload.
    let reloaded = CollaborationStore::load(options).await.unwrap();
    let third = reloaded
        .external_dispatch(pane("%1", "owner"), endpoint.clone(), dispatch_input())
        .await
        .unwrap();
    assert_eq!(third.id, third.id);
    let after = reloaded.external_events(&endpoint, 0, 256).await.unwrap();
    assert!(
        after.events.iter().all(|e| e.seq >= 3),
        "reload keeps the high-water mark; seqs never fall back"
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
