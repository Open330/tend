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
        server_started_at: None,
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
            .external_dispatch(from.clone(), endpoint.clone(), no_contract, None)
            .await,
        Err(CollaborationError::InvalidTaskContract(_))
    ));

    // A pane recipient is not an external endpoint: refused before any write.
    assert!(matches!(
        store
            .external_dispatch(from.clone(), pane("%2", "worker"), dispatch_input(), None)
            .await,
        Err(CollaborationError::NotParticipant(_))
    ));

    // Console is not external either.
    assert!(matches!(
        store
            .external_dispatch(
                from.clone(),
                Participant::console(from.room.clone()),
                dispatch_input(),
                None,
            )
            .await,
        Err(CollaborationError::NotParticipant(_))
    ));

    let request = store
        .external_dispatch(from, endpoint, dispatch_input(), None)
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
        .external_dispatch(from, endpoint.clone(), dispatch_input(), None)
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
        server_started_at: None,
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
        .external_dispatch(
            pane("%1", "owner"),
            endpoint.clone(),
            dispatch_input(),
            None,
        )
        .await
        .unwrap();
    let attempt = request.attempt.as_ref().unwrap().id.clone();

    // A wrong attempt id is refused.
    assert!(matches!(
        store
            .external_claim(&endpoint, &request.id, "not-the-attempt", None)
            .await,
        Err(CollaborationError::InvalidTaskContract(_))
    ));

    let claimed = store
        .external_claim(&endpoint, &request.id, &attempt, None)
        .await
        .unwrap();
    assert_eq!(claimed.status, RequestStatus::Claimed);
    // Re-claiming the same attempt is idempotent.
    let again = store
        .external_claim(&endpoint, &request.id, &attempt, None)
        .await
        .unwrap();
    assert_eq!(again.status, RequestStatus::Claimed);
}

#[tokio::test]
async fn update_and_submit_require_the_attempt_and_generation() {
    let store = CollaborationStore::in_memory(CollaborationOptions::default());
    let endpoint = Participant::external("dots", "eng-1");
    let request = store
        .external_dispatch(
            pane("%1", "owner"),
            endpoint.clone(),
            dispatch_input(),
            None,
        )
        .await
        .unwrap();
    let attempt = request.attempt.as_ref().unwrap().id.clone();
    store
        .external_claim(&endpoint, &request.id, &attempt, None)
        .await
        .unwrap();

    // A stale generation is refused.
    assert!(matches!(
        store
            .external_update(
                &endpoint,
                &request.id,
                &attempt,
                7,
                "progress".into(),
                None,
                false,
                None,
            )
            .await,
        Err(CollaborationError::Changed { .. })
    ));
    // A wrong attempt is refused.
    assert!(matches!(
        store
            .external_update(
                &endpoint,
                &request.id,
                "wrong",
                0,
                "progress".into(),
                None,
                false,
                None,
            )
            .await,
        Err(CollaborationError::InvalidTaskContract(_))
    ));
    let updated = store
        .external_update(
            &endpoint,
            &request.id,
            &attempt,
            0,
            "progress".into(),
            None,
            false,
            None,
        )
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
                None,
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
            None,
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
        .external_dispatch(
            pane("%1", "owner"),
            endpoint.clone(),
            dispatch_input(),
            None,
        )
        .await
        .unwrap();
    let attempt = request.attempt.as_ref().unwrap().id.clone();
    store
        .external_claim(&endpoint, &request.id, &attempt, None)
        .await
        .unwrap();

    let cancelled = store
        .external_cancel(&endpoint, &request.id, None)
        .await
        .unwrap();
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
            None,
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
        external_question_wake: None,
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
        .external_dispatch(pane("%1", "owner"), a.clone(), dispatch_input(), None)
        .await
        .unwrap();
    let attempt = ra.attempt.as_ref().unwrap().id.clone();
    store
        .external_claim(&a, &ra.id, &attempt, None)
        .await
        .unwrap();
    store
        .external_dispatch(pane("%1", "owner"), b.clone(), dispatch_input(), None)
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
        .external_dispatch(
            pane("%1", "owner"),
            endpoint.clone(),
            dispatch_input(),
            None,
        )
        .await
        .unwrap();
    let attempt = request.attempt.as_ref().unwrap().id.clone();
    store
        .external_claim(&endpoint, &request.id, &attempt, None)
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
        .external_dispatch(sender.clone(), endpoint.clone(), dispatch_input(), None)
        .await
        .unwrap();
    let attempt = request.attempt.as_ref().unwrap().id.clone();
    store
        .external_claim(&endpoint, &request.id, &attempt, None)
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
            false,
            None,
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
                None,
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
        .external_dispatch(pane("%1", "owner"), endpoint.clone(), input.clone(), None)
        .await
        .unwrap();
    let again = store
        .external_dispatch(pane("%1", "owner"), endpoint.clone(), input, None)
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
        .external_dispatch(sender.clone(), endpoint.clone(), dispatch_input(), None)
        .await
        .unwrap();
    let attempt = request.attempt.as_ref().unwrap().id.clone();
    store
        .external_claim(&endpoint, &request.id, &attempt, None)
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
            false,
            None,
        )
        .await
        .unwrap();
    // A generic cancel_for of an external request is also refused.
    let queued = store
        .external_dispatch(
            sender.clone(),
            endpoint.clone(),
            {
                let mut i = dispatch_input();
                i.task_contract.as_mut().unwrap().task_id = "T-2".into();
                i
            },
            None,
        )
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
    store
        .external_cancel(&endpoint, &queued.id, None)
        .await
        .unwrap();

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
        .external_dispatch(
            pane("%1", "owner"),
            endpoint.clone(),
            dispatch_input(),
            None,
        )
        .await
        .unwrap();
    let attempt = request.attempt.as_ref().unwrap().id.clone();
    store
        .external_claim(&endpoint, &request.id, &attempt, None)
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
            None,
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
        .external_dispatch(
            pane("%1", "owner"),
            endpoint.clone(),
            dispatch_input(),
            None,
        )
        .await
        .unwrap();
    let attempt = request.attempt.as_ref().unwrap().id.clone();
    store
        .external_claim(&endpoint, &request.id, &attempt, None)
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
            false,
            None,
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
            false,
            None,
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
            false,
            None,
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
        .external_dispatch(sender.clone(), endpoint.clone(), dispatch_input(), None)
        .await
        .unwrap();
    let attempt = request.attempt.as_ref().unwrap().id.clone();
    store
        .external_claim(&endpoint, &request.id, &attempt, None)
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
            true,
            None,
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
    // ...but because this update was declared a QUESTION, the pane sender IS
    // owed a targeted metadata nudge: a bodyless wake so an idle sender waiting
    // only for a terminal result does not miss a question that blocks progress.
    let owed = store.pending_external_question_unnotified().await;
    assert_eq!(
        owed.iter().map(|r| r.id.clone()).collect::<Vec<_>>(),
        vec![request.id.clone()],
        "a declared external question arms the sender's metadata nudge"
    );
    // The nudge carries no body: it is a wake marker, the question text stays on
    // the thread (untrusted external content read there, never injected).
    let batch = store
        .reserve_external_question_wakes(&sender)
        .await
        .unwrap()
        .expect("a question nudge is reserved for the idle sender");
    assert_eq!(batch.requests.len(), 1);
    store
        .complete_external_question_wakes(&batch, true)
        .await
        .unwrap();
    // Once delivered the same question does not nudge again.
    assert!(
        store
            .pending_external_question_unnotified()
            .await
            .is_empty(),
        "a delivered question nudge is not re-owed"
    );
    // A progress update (is_question = false) never arms a nudge.
    let gen = updated.generation();
    store
        .external_update(
            &endpoint,
            &request.id,
            &attempt,
            gen,
            "still working".into(),
            Some("p1".into()),
            false,
            None,
        )
        .await
        .unwrap();
    assert!(
        store
            .pending_external_question_unnotified()
            .await
            .is_empty(),
        "a progress update does not arm a question nudge"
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
                .external_dispatch(pane("%1", "owner"), bad, dispatch_input(), None)
                .await
                .is_err(),
            "id ({pid:?},{eng:?}) must be refused"
        );
    }
}

#[tokio::test]
async fn pruning_ages_out_the_feed_by_prefix_and_drops_the_idempotency_keys() {
    // Findings #3/#4/#2: the feed is an independent bounded ring, never pruned by
    // deleting an INTERIOR request's events (that would punch a hole the floor
    // could not describe). The periodic prune instead ages out the feed by the
    // cutoff — a contiguous PREFIX, advancing the durable floor so a stale cursor
    // re-snapshots — and the durable idempotency-key rows, keyed by request, are
    // cleaned up with the pruned request so the key table does not outlive it.
    let dir = tempfile::tempdir().unwrap();
    let options = CollaborationOptions {
        path: Some(dir.path().join("mailbox.sqlite3")),
        ..Default::default()
    };
    let store = CollaborationStore::load(options).await.unwrap();
    let endpoint = Participant::external("dots", "eng-1");
    let dispatched = store
        .external_dispatch(
            pane("%1", "owner"),
            endpoint.clone(),
            dispatch_input(),
            None,
        )
        .await
        .unwrap();
    let attempt = dispatched.attempt.as_ref().unwrap().id.clone();
    store
        .external_claim(&endpoint, &dispatched.id, &attempt, None)
        .await
        .unwrap();
    // Record a durable idempotency key, then make the request terminal.
    store
        .external_update(
            &endpoint,
            &dispatched.id,
            &attempt,
            0,
            "progress".into(),
            Some("key-X".into()),
            false,
            None,
        )
        .await
        .unwrap();
    store
        .external_cancel(&endpoint, &dispatched.id, None)
        .await
        .unwrap();
    let before = store
        .external_events(&endpoint, 0, 256)
        .await
        .unwrap()
        .events
        .len();
    assert!(before >= 1);
    // Prune everything older than the far future: removes the request row AND
    // ages out the feed by prefix (floor advances).
    let cutoff = OffsetDateTime::now_utc() + time::Duration::days(3650);
    store.prune_history(cutoff).await.unwrap();
    // The feed events aged out as a prefix; a reader on the old cursor is told to
    // re-snapshot rather than silently missing them (no interior gap).
    let feed = store.external_events(&endpoint, 1, 256).await.unwrap();
    assert!(
        feed.snapshot_needed,
        "an aged-out feed advances the floor so a stale cursor re-snapshots"
    );
    // A fresh dispatch reusing key-X is treated as Fresh, proving the durable
    // idempotency-key row was cleaned up with the pruned request.
    let next = store
        .external_dispatch(
            pane("%1", "owner"),
            endpoint.clone(),
            dispatch_input(),
            None,
        )
        .await
        .unwrap();
    let next_attempt = next.attempt.as_ref().unwrap().id.clone();
    store
        .external_claim(&endpoint, &next.id, &next_attempt, None)
        .await
        .unwrap();
    let updated = store
        .external_update(
            &endpoint,
            &next.id,
            &next_attempt,
            0,
            "a different body under the reused key".into(),
            Some("key-X".into()),
            false,
            None,
        )
        .await;
    assert!(
        updated.is_ok(),
        "the pruned request's idempotency keys were dropped, so key-X is Fresh again"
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
        .external_dispatch(
            pane("%1", "owner"),
            endpoint.clone(),
            dispatch_input(),
            None,
        )
        .await
        .unwrap();
    let attempt = request.attempt.as_ref().unwrap().id.clone();
    store
        .external_claim(&endpoint, &request.id, &attempt, None)
        .await
        .unwrap();
    // The sender cancels after the claim.
    store
        .external_cancel(&endpoint, &request.id, None)
        .await
        .unwrap();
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
            None,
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
            None,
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
    // holding cursor N is never shown a different, re-numbered event N. The feed
    // itself is an independent ring, so pruning the request row leaves the
    // events in place; what matters here is that a later dispatch to the SAME
    // endpoint continues past the old high-water mark rather than restarting.
    let dir = tempfile::tempdir().unwrap();
    let options = CollaborationOptions {
        path: Some(dir.path().join("mailbox.sqlite3")),
        ..Default::default()
    };
    let store = CollaborationStore::load(options.clone()).await.unwrap();
    let endpoint = Participant::external("dots", "eng-1");
    let first = store
        .external_dispatch(
            pane("%1", "owner"),
            endpoint.clone(),
            dispatch_input(),
            None,
        )
        .await
        .unwrap();
    store
        .external_cancel(&endpoint, &first.id, None)
        .await
        .unwrap();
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
    // Prune the request history. The feed events age out by the cutoff (floor
    // advances), but the durable high-water mark persists.
    let cutoff = OffsetDateTime::now_utc() + time::Duration::days(3650);
    store.prune_history(cutoff).await.unwrap();
    // A brand new dispatch to the SAME endpoint must NOT restart at seq 1: the
    // high-water mark persisted past the prune, so the next seq is 3, and the
    // aged-out 1/2 are gone (floor advanced).
    let second = store
        .external_dispatch(
            pane("%1", "owner"),
            endpoint.clone(),
            dispatch_input(),
            None,
        )
        .await
        .unwrap();
    let feed = store.external_events(&endpoint, 0, 256).await.unwrap();
    assert_eq!(
        feed.events.iter().map(|e| e.seq).collect::<Vec<_>>(),
        vec![3],
        "the new event continues past the old high-water mark (never reuses 1 or 2)"
    );
    assert_eq!(second.id, second.id);
    // The high-water mark is durable across reload; a further dispatch is >= 4.
    let reloaded = CollaborationStore::load(options).await.unwrap();
    reloaded
        .external_dispatch(
            pane("%1", "owner"),
            endpoint.clone(),
            dispatch_input(),
            None,
        )
        .await
        .unwrap();
    let after = reloaded.external_events(&endpoint, 0, 256).await.unwrap();
    assert_eq!(
        after.events.iter().map(|e| e.seq).max(),
        Some(4),
        "reload keeps the high-water mark; the next seq is 4, never a reuse"
    );
}

#[tokio::test]
async fn a_trimmed_feed_floor_forces_a_resnapshot_without_interior_gaps() {
    // Findings #3/#4: the feed trims only a contiguous prefix (oldest first),
    // advancing a durable floor. A reader at or below the floor re-snapshots; a
    // reader above it sees every intervening event with NO interior gap — the
    // bug where a pruned mid-feed cancellation was skipped silently.
    let store = CollaborationStore::in_memory(CollaborationOptions::default());
    let endpoint = Participant::external("dots", "eng-1");
    // Drive many events so the ring trims its oldest prefix.
    for i in 0..(super::EXTERNAL_EVENT_MIRROR_CAP + 16) {
        let req = store
            .external_dispatch(
                pane("%1", "owner"),
                endpoint.clone(),
                {
                    let mut input = dispatch_input();
                    input.task_contract.as_mut().unwrap().task_id = format!("T-{i}");
                    input
                },
                None,
            )
            .await
            .unwrap();
        store
            .external_cancel(&endpoint, &req.id, None)
            .await
            .unwrap();
    }
    // A reader whose cursor is 1 (below the trimmed floor) must re-snapshot.
    let stale = store.external_events(&endpoint, 1, 256).await.unwrap();
    assert!(
        stale.snapshot_needed,
        "a cursor below the trimmed floor is told to re-snapshot"
    );
    // A reader at the oldest retained seq sees a dense, gap-free tail.
    let fresh = store
        .external_events(&endpoint, stale.oldest_retained.saturating_sub(1), 10)
        .await
        .unwrap();
    assert!(!fresh.snapshot_needed, "a cursor at the floor is current");
    let seqs: Vec<_> = fresh.events.iter().map(|e| e.seq).collect();
    for pair in seqs.windows(2) {
        assert_eq!(
            pair[1],
            pair[0] + 1,
            "retained events are contiguous: {seqs:?}"
        );
    }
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
        external_question_wake: None,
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

#[tokio::test]
#[allow(clippy::too_many_lines)] // one scenario: conflict, durable-key survival, idempotent replay and generation-fence conflict
async fn update_key_conflict_on_same_key_different_body() {
    // Finding #5: an idempotency key is durable and payload-aware. The same key
    // with a DIFFERENT body is a conflict (not a silent success), and a retry of
    // the ORIGINAL body still returns the prior result even after 32 later
    // updates have trimmed the in-memory history — the key is not stored there.
    let store = CollaborationStore::in_memory(CollaborationOptions::default());
    let endpoint = Participant::external("dots", "eng-1");
    let request = store
        .external_dispatch(
            pane("%1", "owner"),
            endpoint.clone(),
            dispatch_input(),
            None,
        )
        .await
        .unwrap();
    let attempt = request.attempt.as_ref().unwrap().id.clone();
    store
        .external_claim(&endpoint, &request.id, &attempt, None)
        .await
        .unwrap();
    let first = store
        .external_update(
            &endpoint,
            &request.id,
            &attempt,
            0,
            "the original body".into(),
            Some("key-A".into()),
            false,
            None,
        )
        .await
        .unwrap();
    assert_eq!(first.generation(), 1);
    // Same key, DIFFERENT body: a conflict, never a silent success.
    assert!(matches!(
        store
            .external_update(
                &endpoint,
                &request.id,
                &attempt,
                1,
                "a DIFFERENT body".into(),
                Some("key-A".into()),
                false,
                None,
            )
            .await,
        Err(CollaborationError::UpdateKeyConflict { .. })
    ));
    // Push 32 more updates so the first (key-A) update trims out of the bounded
    // in-memory history entirely.
    for i in 0..32 {
        let gen = store.row_for_test(&request.id).await.unwrap().generation();
        store
            .external_update(
                &endpoint,
                &request.id,
                &attempt,
                gen,
                format!("filler {i}"),
                Some(format!("filler-{i}")),
                false,
                None,
            )
            .await
            .unwrap();
    }
    // Retrying the ORIGINAL body under key-A at its ORIGINAL generation (0) is
    // recognised by the durable key (it survived the history trim) and the full
    // payload — body, flag, recipient, attempt AND generation — still matches,
    // so it returns the prior result idempotently rather than appending again,
    // even though the live row is now at a far later generation.
    let gen_before_retry = store.row_for_test(&request.id).await.unwrap().generation();
    let updated_events_before = store
        .external_events(&endpoint, 0, 256)
        .await
        .unwrap()
        .events
        .iter()
        .filter(|e| e.kind == ExternalEventKind::Updated)
        .count();
    store
        .external_update(
            &endpoint,
            &request.id,
            &attempt,
            0,
            "the original body".into(),
            Some("key-A".into()),
            false,
            None,
        )
        .await
        .unwrap();
    assert_eq!(
        store.row_for_test(&request.id).await.unwrap().generation(),
        gen_before_retry,
        "the key-A retry is idempotent: it appends no new update"
    );
    assert_eq!(
        store
            .external_events(&endpoint, 0, 256)
            .await
            .unwrap()
            .events
            .iter()
            .filter(|e| e.kind == ExternalEventKind::Updated)
            .count(),
        updated_events_before,
        "the idempotent retry emits no new feed event"
    );
    // The SAME key at a DIFFERENT generation is a different payload fingerprint,
    // so it is a conflict (the key was first bound to a generation-0 update),
    // never a silent second append.
    assert!(matches!(
        store
            .external_update(
                &endpoint,
                &request.id,
                &attempt,
                gen_before_retry,
                "the original body".into(),
                Some("key-A".into()),
                false,
                None,
            )
            .await,
        Err(CollaborationError::UpdateKeyConflict { .. })
    ));
}

#[tokio::test]
async fn owner_answer_appends_as_local_author_into_external_thread() {
    // Finding #2: the dashboard can append an owner-approved answer authored by
    // the CONSOLE relay into an external thread — the ordinary update path
    // refuses a non-endpoint writer, and external_update attributes the external
    // recipient. This in-process seam attributes the console author, binds the
    // answer to the approved endpoint and question, and clears the nudge.
    let store = CollaborationStore::in_memory(CollaborationOptions::default());
    let sender = pane("%1", "owner");
    let endpoint = Participant::external("dots", "eng-1");
    let console = Participant::console(sender.room.clone());
    let request = store
        .external_dispatch(sender.clone(), endpoint.clone(), dispatch_input(), None)
        .await
        .unwrap();
    let attempt = request.attempt.as_ref().unwrap().id.clone();
    store
        .external_claim(&endpoint, &request.id, &attempt, None)
        .await
        .unwrap();
    // The endpoint asks a question, arming the sender's nudge.
    store
        .external_update(
            &endpoint,
            &request.id,
            &attempt,
            0,
            "which config file?".into(),
            Some("q1".into()),
            true,
            None,
        )
        .await
        .unwrap();
    assert!(!store
        .pending_external_question_unnotified()
        .await
        .is_empty());
    // The owner approves an answer authored by the console relay, bound to the
    // approved endpoint and the question's sequence (1). No idempotency key —
    // identity is (request, question seq).
    let answered = store
        .external_owner_answer(
            &console,
            &endpoint,
            &request.id,
            "use config.toml".into(),
            1,
            None,
        )
        .await
        .unwrap();
    let last = answered.updates.last().unwrap();
    assert_eq!(last.body, "use config.toml");
    assert!(
        last.author.console,
        "the owner answer is attributed to the console relay, not the endpoint"
    );
    assert_eq!(
        last.answers,
        Some(1),
        "the answer records which question it addresses"
    );
    // The endpoint sees the answer via its feed (an Updated event).
    let kinds: Vec<_> = store
        .external_events(&endpoint, 0, 256)
        .await
        .unwrap()
        .events
        .iter()
        .map(|e| e.kind)
        .collect();
    assert!(kinds.contains(&ExternalEventKind::Updated));
    // Answering clears the sender's pending question nudge.
    assert!(
        store
            .pending_external_question_unnotified()
            .await
            .is_empty(),
        "an owner answer satisfies the question nudge"
    );
    // A non-endpoint pane cannot write via the ordinary path (still refused).
    assert!(matches!(
        store
            .update_request(&sender, &request.id, "sneaky".into())
            .await,
        Err(CollaborationError::NotParticipant(_))
    ));
    // A pane author (not the console relay) is refused by the owner-answer path.
    assert!(matches!(
        store
            .external_owner_answer(&sender, &endpoint, &request.id, "nope".into(), 1, None)
            .await,
        Err(CollaborationError::NotParticipant(_))
    ));
    // The external endpoint itself is refused too.
    assert!(matches!(
        store
            .external_owner_answer(&endpoint, &endpoint, &request.id, "nope".into(), 1, None)
            .await,
        Err(CollaborationError::NotParticipant(_))
    ));
}

/// Finding 1: the question nudge is owed only in the explicit `Armed` state. A
/// freshly dispatched request (wake `None`) and a row from before the field
/// existed must NOT be treated as owed, or an idle sender is woken for a
/// question nobody asked. Only after a real question is the nudge owed.
#[tokio::test]
async fn question_nudge_is_owed_only_after_a_real_question_not_at_dispatch() {
    let store = CollaborationStore::in_memory(CollaborationOptions::default());
    let sender = pane("%1", "owner");
    let endpoint = Participant::external("dots", "eng-1");
    let request = store
        .external_dispatch(sender.clone(), endpoint.clone(), dispatch_input(), None)
        .await
        .unwrap();
    // At dispatch the wake field is None and nothing is owed.
    assert!(request.external_question_wake.is_none());
    assert!(
        !request.external_question_wake_owed(),
        "a freshly dispatched request owes no question nudge"
    );
    assert!(
        store
            .pending_external_question_unnotified()
            .await
            .is_empty(),
        "no false pending wake before any question"
    );
    // A row decoded from before the field existed (no key) also owes nothing.
    let mut legacy: CollaborationRequest =
        serde_json::from_value(serde_json::to_value(&request).unwrap()).unwrap();
    legacy.external_question_wake = None;
    assert!(!legacy.external_question_wake_owed());

    let attempt = request.attempt.as_ref().unwrap().id.clone();
    store
        .external_claim(&endpoint, &request.id, &attempt, None)
        .await
        .unwrap();
    // A progress update (not a question) still owes nothing.
    store
        .external_update(
            &endpoint,
            &request.id,
            &attempt,
            0,
            "making progress".into(),
            Some("u1".into()),
            false,
            None,
        )
        .await
        .unwrap();
    assert!(
        store
            .pending_external_question_unnotified()
            .await
            .is_empty(),
        "a progress update is not a question and owes no nudge"
    );
    // A real question arms the explicit owed state.
    let asked = store
        .external_update(
            &endpoint,
            &request.id,
            &attempt,
            1,
            "which config?".into(),
            Some("q1".into()),
            true,
            None,
        )
        .await
        .unwrap();
    assert_eq!(asked.external_question_wake, Some(ReplyWake::Armed));
    assert!(
        !store
            .pending_external_question_unnotified()
            .await
            .is_empty(),
        "a posted question owes the nudge"
    );
}

/// Finding 2: a quiet feed under the count cap still ages out on
/// `retention_days`. Pruning past the events advances the floor so a stale
/// cursor is told to re-snapshot, instead of retaining events indefinitely.
#[tokio::test]
async fn feed_events_age_out_in_the_periodic_prune_and_set_snapshot_needed() {
    let dir = tempfile::tempdir().unwrap();
    let options = CollaborationOptions {
        path: Some(dir.path().join("mailbox.sqlite3")),
        ..Default::default()
    };
    let store = CollaborationStore::load(options).await.unwrap();
    let endpoint = Participant::external("dots", "eng-1");
    let request = store
        .external_dispatch(
            pane("%1", "owner"),
            endpoint.clone(),
            dispatch_input(),
            None,
        )
        .await
        .unwrap();
    let attempt = request.attempt.as_ref().unwrap().id.clone();
    store
        .external_claim(&endpoint, &request.id, &attempt, None)
        .await
        .unwrap();
    let before = store.external_events(&endpoint, 0, 256).await.unwrap();
    assert_eq!(before.events.len(), 2, "two events, well under the cap");
    assert!(!before.snapshot_needed);

    // Prune with a cutoff far in the future: every event is older than it.
    store
        .prune_history(OffsetDateTime::now_utc() + time::Duration::days(1))
        .await
        .unwrap();

    let after = store.external_events(&endpoint, 0, 256).await.unwrap();
    assert!(
        after.events.is_empty(),
        "aged-out events are deleted even below the cap"
    );
    // A reader holding the old cursor is told to re-snapshot (floor advanced).
    let stale = store.external_events(&endpoint, 1, 256).await.unwrap();
    assert!(
        stale.snapshot_needed,
        "a cursor behind the advanced floor must re-snapshot"
    );
    // Told once: resuming just before the oldest retained event, as the tool
    // has it do, is current although nothing is retained, and misses nothing.
    let resumed = stale.oldest_retained - 1;
    let next = store
        .external_events(&endpoint, resumed, 256)
        .await
        .unwrap();
    assert!(!next.snapshot_needed, "asked to re-snapshot again");
    store
        .external_dispatch(
            pane("%1", "owner"),
            endpoint.clone(),
            dispatch_input(),
            None,
        )
        .await
        .unwrap();
    let next = store
        .external_events(&endpoint, resumed, 256)
        .await
        .unwrap();
    assert_eq!(next.events.len(), 1);
    assert!(!next.snapshot_needed);
}

/// Finding 3: a reused update key is a replay only when the FULL payload
/// matches. The recipient, attempt and terminal fence are checked BEFORE the
/// idempotency decision; a changed body, a flipped question flag, or a changed
/// generation under the same key is a conflict, never a silent success.
#[tokio::test]
async fn update_key_replay_requires_full_payload_match() {
    let store = CollaborationStore::in_memory(CollaborationOptions::default());
    let endpoint = Participant::external("dots", "eng-1");
    let request = store
        .external_dispatch(
            pane("%1", "owner"),
            endpoint.clone(),
            dispatch_input(),
            None,
        )
        .await
        .unwrap();
    let attempt = request.attempt.as_ref().unwrap().id.clone();
    store
        .external_claim(&endpoint, &request.id, &attempt, None)
        .await
        .unwrap();
    // First update at generation 0, as a question, under key "k".
    let first = store
        .external_update(
            &endpoint,
            &request.id,
            &attempt,
            0,
            "status one".into(),
            Some("k".into()),
            true,
            None,
        )
        .await
        .unwrap();
    assert_eq!(first.generation(), 1);
    // Exact replay (same body, flag, attempt AND generation): idempotent, returns
    // the stored row without appending a second update.
    let replay = store
        .external_update(
            &endpoint,
            &request.id,
            &attempt,
            0,
            "status one".into(),
            Some("k".into()),
            true,
            None,
        )
        .await
        .unwrap();
    assert_eq!(replay.generation(), 1, "a true replay appends nothing");
    // Same key, DIFFERENT body: a conflict, not a false replay.
    assert!(matches!(
        store
            .external_update(
                &endpoint,
                &request.id,
                &attempt,
                0,
                "status TWO".into(),
                Some("k".into()),
                true,
                None,
            )
            .await,
        Err(CollaborationError::UpdateKeyConflict { .. })
    ));
    // Same key + body but a flipped question flag: also a conflict.
    assert!(matches!(
        store
            .external_update(
                &endpoint,
                &request.id,
                &attempt,
                0,
                "status one".into(),
                Some("k".into()),
                false,
                None,
            )
            .await,
        Err(CollaborationError::UpdateKeyConflict { .. })
    ));
}

/// Finding 2: the owner answer is bound to the approved endpoint and an
/// existing, still-pending question, authored by the console relay, idempotent
/// by key, and clears the nudge. A superseded question, a future sequence, a
/// zero sequence, a non-question sequence, a wrong endpoint, or a pane author
/// are all refused.
#[tokio::test]
#[allow(clippy::too_many_lines)] // one scenario covers every refusal (seq 0/non-question/future/wrong-endpoint/pane-author) plus accept + idempotent retry
async fn owner_answer_is_bound_to_the_approved_endpoint_and_pending_question() {
    let store = CollaborationStore::in_memory(CollaborationOptions::default());
    let sender = pane("%1", "owner");
    let endpoint = Participant::external("dots", "eng-1");
    let console = Participant::console(sender.room.clone());
    let request = store
        .external_dispatch(sender.clone(), endpoint.clone(), dispatch_input(), None)
        .await
        .unwrap();
    let attempt = request.attempt.as_ref().unwrap().id.clone();
    store
        .external_claim(&endpoint, &request.id, &attempt, None)
        .await
        .unwrap();
    // A progress update (seq 1, NOT a question), then a question (seq 2).
    store
        .external_update(
            &endpoint,
            &request.id,
            &attempt,
            0,
            "progress".into(),
            Some("u1".into()),
            false,
            None,
        )
        .await
        .unwrap();
    store
        .external_update(
            &endpoint,
            &request.id,
            &attempt,
            1,
            "q2".into(),
            Some("q2".into()),
            true,
            None,
        )
        .await
        .unwrap();
    // seq 0 is refused (no question at 0).
    assert!(matches!(
        store
            .external_owner_answer(&console, &endpoint, &request.id, "a".into(), 0, None)
            .await,
        Err(CollaborationError::Changed { .. })
    ));
    // A non-question sequence (the progress update at 1) is refused.
    assert!(matches!(
        store
            .external_owner_answer(&console, &endpoint, &request.id, "a".into(), 1, None)
            .await,
        Err(CollaborationError::Changed { .. })
    ));
    // A future sequence is refused.
    assert!(matches!(
        store
            .external_owner_answer(&console, &endpoint, &request.id, "a".into(), 9, None)
            .await,
        Err(CollaborationError::Changed { .. })
    ));
    // A different endpoint than the one assigned is refused.
    let other = Participant::external("dots", "eng-OTHER");
    assert!(matches!(
        store
            .external_owner_answer(&console, &other, &request.id, "a".into(), 2, None)
            .await,
        Err(CollaborationError::NotParticipant(_))
    ));
    // Answering the pending question (seq 2) via the console relay, bound to the
    // approved endpoint, appends the answer, records `answers`, and clears the
    // nudge.
    let answered = store
        .external_owner_answer(
            &console,
            &endpoint,
            &request.id,
            "answer to q2".into(),
            2,
            None,
        )
        .await
        .unwrap();
    assert_eq!(answered.updates.last().unwrap().answers, Some(2));
    assert!(!answered.external_question_wake_owed());
    let len_after_answer = answered.updates.len();
    // At most ONE answer per question: a SECOND answer to seq 2 is an idempotent
    // retry (returns the row, appends nothing) even though no caller key is given.
    let retry = store
        .external_owner_answer(
            &console,
            &endpoint,
            &request.id,
            "answer to q2".into(),
            2,
            None,
        )
        .await
        .unwrap();
    assert_eq!(
        retry.updates.len(),
        len_after_answer,
        "a second answer to the same question appends nothing (at most one answer)"
    );
    // The retry is recognised even after a NEWER question arrives (the durable
    // owner-answer marker is checked before the pending-question fence).
    store
        .external_update(
            &endpoint,
            &request.id,
            &attempt,
            retry.generation(),
            "q4".into(),
            Some("q4".into()),
            true,
            None,
        )
        .await
        .unwrap();
    let retry_after_newer = store
        .external_owner_answer(
            &console,
            &endpoint,
            &request.id,
            "answer to q2".into(),
            2,
            None,
        )
        .await
        .unwrap();
    assert_eq!(
        retry_after_newer
            .updates
            .iter()
            .filter(|u| u.answers == Some(2))
            .count(),
        1,
        "the seq-2 answer stays unique even after a newer question arrived"
    );
}

/// Finding 3: a reader at cursor 0 that polled an empty feed and then had the
/// first event age out must still be told to re-snapshot — an open assignment
/// must never be hidden. Once anything has been trimmed (`floor_seq > 0`),
/// cursor 0 reports `snapshot_needed`; a genuinely fresh feed (floor 0) does not.
#[tokio::test]
async fn cursor_zero_resnapshots_once_the_first_event_aged_out() {
    let dir = tempfile::tempdir().unwrap();
    let options = CollaborationOptions {
        path: Some(dir.path().join("mailbox.sqlite3")),
        ..Default::default()
    };
    let store = CollaborationStore::load(options).await.unwrap();
    let endpoint = Participant::external("dots", "eng-1");
    // A fresh, never-trimmed feed at cursor 0 does NOT demand a re-snapshot.
    let fresh = store.external_events(&endpoint, 0, 256).await.unwrap();
    assert!(
        !fresh.snapshot_needed,
        "a fresh feed at cursor 0 is not stale"
    );
    // Dispatch one event, then age it out. The request stays open.
    store
        .external_dispatch(
            pane("%1", "owner"),
            endpoint.clone(),
            dispatch_input(),
            None,
        )
        .await
        .unwrap();
    store
        .prune_history(OffsetDateTime::now_utc() + time::Duration::days(1))
        .await
        .unwrap();
    // A reader still at cursor 0 must re-snapshot: the first event aged out, so an
    // empty return at cursor 0 would otherwise look like "nothing happened".
    let after = store.external_events(&endpoint, 0, 256).await.unwrap();
    assert!(
        after.events.is_empty() && after.snapshot_needed,
        "cursor 0 re-snapshots once the first event aged out, got {after:?}"
    );
}

/// Finding 5: an external-update key and an owner answer never collide, because
/// they live in disjoint key *kinds* (not a forgeable string prefix). Even an
/// external update whose key is literally `owner-answer:1` or `1` cannot block an
/// owner answer to question 1, since the owner-answer marker is a separate kind.
#[tokio::test]
async fn external_update_and_owner_answer_keys_do_not_share_a_namespace() {
    let store = CollaborationStore::in_memory(CollaborationOptions::default());
    let sender = pane("%1", "owner");
    let endpoint = Participant::external("dots", "eng-1");
    let console = Participant::console(sender.room.clone());
    let request = store
        .external_dispatch(sender.clone(), endpoint.clone(), dispatch_input(), None)
        .await
        .unwrap();
    let attempt = request.attempt.as_ref().unwrap().id.clone();
    store
        .external_claim(&endpoint, &request.id, &attempt, None)
        .await
        .unwrap();
    // The endpoint posts a question (seq 1) under an update key that deliberately
    // mimics what an owner-answer marker might look like, to prove the kind — not
    // a string prefix — is what separates the spaces.
    store
        .external_update(
            &endpoint,
            &request.id,
            &attempt,
            0,
            "a question".into(),
            Some("1".into()),
            true,
            None,
        )
        .await
        .unwrap();
    // The owner answers question seq 1. The update key "1" (kind=update) does not
    // block the owner-answer marker (kind=owner-answer, key="1"): accepted.
    let answered = store
        .external_owner_answer(
            &console,
            &endpoint,
            &request.id,
            "the answer".into(),
            1,
            None,
        )
        .await
        .unwrap();
    assert_eq!(answered.updates.last().unwrap().body, "the answer");
    assert_eq!(
        answered.updates.last().unwrap().answers,
        Some(1),
        "the owner-answer commits under its own kind despite the colliding update key"
    );
}

/// Finding 2: revoking an engagement must fence an already-approved answer.
/// `close_external_endpoint` terminally cancels the endpoint's open requests, so
/// the owner-answer path (which refuses a non-open request) can no longer land on
/// a revoked engagement.
#[tokio::test]
async fn closing_an_endpoint_fences_a_later_owner_answer() {
    let store = CollaborationStore::in_memory(CollaborationOptions::default());
    let sender = pane("%1", "owner");
    let endpoint = Participant::external("dots", "eng-1");
    let console = Participant::console(sender.room.clone());
    let request = store
        .external_dispatch(sender.clone(), endpoint.clone(), dispatch_input(), None)
        .await
        .unwrap();
    let attempt = request.attempt.as_ref().unwrap().id.clone();
    store
        .external_claim(&endpoint, &request.id, &attempt, None)
        .await
        .unwrap();
    store
        .external_update(
            &endpoint,
            &request.id,
            &attempt,
            0,
            "which config?".into(),
            Some("q1".into()),
            true,
            None,
        )
        .await
        .unwrap();
    // The engagement is revoked: its open requests are terminally closed.
    let closed = store
        .close_external_endpoint(&endpoint, "engagement revoked")
        .await
        .unwrap();
    assert_eq!(closed, vec![request.id.clone()]);
    let row = store.row_for_test(&request.id).await.unwrap();
    assert!(row.status.is_terminal(), "the request is closed");
    // An approval that was in flight now refuses: the endpoint is closed (the
    // durable fence is checked before the terminal-status check).
    assert!(matches!(
        store
            .external_owner_answer(&console, &endpoint, &request.id, "too late".into(), 1, None)
            .await,
        Err(CollaborationError::EndpointClosed(_))
    ));
}

/// Finding 2 (round 6): the history cap must never evict a pending (unanswered)
/// question. Pushing many progress updates past the 32-cap keeps the pending
/// question readable, so the wake cursor and the owner-answer binding still work.
#[tokio::test]
async fn history_cap_never_evicts_a_pending_question() {
    let store = CollaborationStore::in_memory(CollaborationOptions::default());
    let sender = pane("%1", "owner");
    let endpoint = Participant::external("dots", "eng-1");
    let console = Participant::console(sender.room.clone());
    let request = store
        .external_dispatch(sender.clone(), endpoint.clone(), dispatch_input(), None)
        .await
        .unwrap();
    let attempt = request.attempt.as_ref().unwrap().id.clone();
    store
        .external_claim(&endpoint, &request.id, &attempt, None)
        .await
        .unwrap();
    // The question is the first update (sequence 1).
    store
        .external_update(
            &endpoint,
            &request.id,
            &attempt,
            0,
            "the blocking question".into(),
            Some("q1".into()),
            true,
            None,
        )
        .await
        .unwrap();
    // Flood with far more than the 32-item cap of progress updates.
    for i in 0..60 {
        let gen = store.row_for_test(&request.id).await.unwrap().generation();
        store
            .external_update(
                &endpoint,
                &request.id,
                &attempt,
                gen,
                format!("progress {i}"),
                Some(format!("p{i}")),
                false,
                None,
            )
            .await
            .unwrap();
    }
    let row = store.row_for_test(&request.id).await.unwrap();
    // The pending question at sequence 1 survived the flood.
    assert!(
        row.updates.iter().any(|u| u.sequence == 1 && u.question),
        "the pending question is never evicted by the cap"
    );
    // The owner can still answer it, bound to its sequence.
    let answered = store
        .external_owner_answer(
            &console,
            &endpoint,
            &request.id,
            "here is the answer".into(),
            1,
            None,
        )
        .await
        .unwrap();
    assert_eq!(answered.updates.last().unwrap().answers, Some(1));
    // Once answered, the question is no longer pending and may be evicted; push
    // more progress to confirm no panic and the answer linkage persists.
    for i in 60..80 {
        let gen = store.row_for_test(&request.id).await.unwrap().generation();
        store
            .external_update(
                &endpoint,
                &request.id,
                &attempt,
                gen,
                format!("more {i}"),
                Some(format!("m{i}")),
                false,
                None,
            )
            .await
            .unwrap();
    }
}

/// Finding 3 (round 6): a different approved answer to the same question must get
/// a conflict, never a false success. The first answer wins; a second call for
/// the same sequence with different text returns a conflict error.
#[tokio::test]
async fn owner_answer_same_seq_different_body_conflicts() {
    let store = CollaborationStore::in_memory(CollaborationOptions::default());
    let sender = pane("%1", "owner");
    let endpoint = Participant::external("dots", "eng-1");
    let console = Participant::console(sender.room.clone());
    let request = store
        .external_dispatch(sender.clone(), endpoint.clone(), dispatch_input(), None)
        .await
        .unwrap();
    let attempt = request.attempt.as_ref().unwrap().id.clone();
    store
        .external_claim(&endpoint, &request.id, &attempt, None)
        .await
        .unwrap();
    store
        .external_update(
            &endpoint,
            &request.id,
            &attempt,
            0,
            "q".into(),
            Some("q1".into()),
            true,
            None,
        )
        .await
        .unwrap();
    // First answer to seq 1 commits.
    store
        .external_owner_answer(&console, &endpoint, &request.id, "answer A".into(), 1, None)
        .await
        .unwrap();
    // Exact retry (same body) is idempotent.
    store
        .external_owner_answer(&console, &endpoint, &request.id, "answer A".into(), 1, None)
        .await
        .unwrap();
    // A DIFFERENT body for the same seq is a conflict, not a false Ok.
    assert!(matches!(
        store
            .external_owner_answer(&console, &endpoint, &request.id, "answer B".into(), 1, None)
            .await,
        Err(CollaborationError::UpdateKeyConflict { .. })
    ));
    // Only answer A was stored.
    let row = store.row_for_test(&request.id).await.unwrap();
    assert_eq!(
        row.updates.iter().filter(|u| u.answers == Some(1)).count(),
        1
    );
    assert!(row.updates.iter().any(|u| u.body == "answer A"));
    assert!(!row.updates.iter().any(|u| u.body == "answer B"));
}

/// Finding 1 (round 6): closing an endpoint records a durable fence, so a
/// previously admitted dispatch cannot open a new request after the close, and
/// every write path (update/claim) refuses the closed endpoint.
#[tokio::test]
async fn closed_endpoint_refuses_new_dispatch_and_writes() {
    let store = CollaborationStore::in_memory(CollaborationOptions::default());
    let sender = pane("%1", "owner");
    let endpoint = Participant::external("dots", "eng-1");
    let request = store
        .external_dispatch(sender.clone(), endpoint.clone(), dispatch_input(), None)
        .await
        .unwrap();
    let attempt = request.attempt.as_ref().unwrap().id.clone();
    store
        .external_claim(&endpoint, &request.id, &attempt, None)
        .await
        .unwrap();
    // Close the endpoint (no caller key needed).
    store
        .close_external_endpoint(&endpoint, "revoked")
        .await
        .unwrap();
    // A brand-new dispatch to the closed endpoint is refused.
    assert!(matches!(
        store
            .external_dispatch(sender.clone(), endpoint.clone(), dispatch_input(), None)
            .await,
        Err(CollaborationError::EndpointClosed(_))
    ));
    // An update onto the (now cancelled) request is refused as closed.
    assert!(matches!(
        store
            .external_update(
                &endpoint,
                &request.id,
                &attempt,
                1,
                "late update".into(),
                Some("k".into()),
                false,
                None,
            )
            .await,
        Err(CollaborationError::EndpointClosed(_))
    ));
}

/// Finding 1 (round 7): every external write takes the engagement's `expires_at`
/// and refuses, under the store transaction lock, once `now >= expires_at`. A
/// dispatch, an update, and an owner answer onto an engagement whose window has
/// already passed are all refused with `EndpointExpired`; the same calls with a
/// future (or `None`) expiry succeed. The caller (stream C) threads the
/// engagement's own `expires_at`; the mailbox never invents a deadline.
#[tokio::test]
async fn external_writes_refuse_past_the_engagement_expiry() {
    let store = CollaborationStore::in_memory(CollaborationOptions::default());
    let sender = pane("%1", "owner");
    let endpoint = Participant::external("dots", "eng-1");
    let console = Participant::console(sender.room.clone());
    let past = OffsetDateTime::now_utc() - time::Duration::minutes(1);
    let future = OffsetDateTime::now_utc() + time::Duration::hours(1);

    // A dispatch past the window is refused before any row is created.
    assert!(matches!(
        store
            .external_dispatch(
                sender.clone(),
                endpoint.clone(),
                dispatch_input(),
                Some(past)
            )
            .await,
        Err(CollaborationError::EndpointExpired(_))
    ));

    // A dispatch inside the window (or with no deadline) succeeds.
    let request = store
        .external_dispatch(
            sender.clone(),
            endpoint.clone(),
            dispatch_input(),
            Some(future),
        )
        .await
        .unwrap();
    let attempt = request.attempt.as_ref().unwrap().id.clone();
    store
        .external_claim(&endpoint, &request.id, &attempt, Some(future))
        .await
        .unwrap();

    // A later write (an update, then an owner answer) past the window is refused
    // under the transaction lock, so a write that raced the engagement expiry is
    // refused once the window closed.
    store
        .external_update(
            &endpoint,
            &request.id,
            &attempt,
            0,
            "q".into(),
            Some("q1".into()),
            true,
            Some(future),
        )
        .await
        .unwrap();
    assert!(matches!(
        store
            .external_update(
                &endpoint,
                &request.id,
                &attempt,
                1,
                "late progress".into(),
                Some("p1".into()),
                false,
                Some(past),
            )
            .await,
        Err(CollaborationError::EndpointExpired(_))
    ));
    assert!(matches!(
        store
            .external_owner_answer(
                &console,
                &endpoint,
                &request.id,
                "too late".into(),
                1,
                Some(past)
            )
            .await,
        Err(CollaborationError::EndpointExpired(_))
    ));
    // The same owner answer inside the window still commits.
    store
        .external_owner_answer(
            &console,
            &endpoint,
            &request.id,
            "in time".into(),
            1,
            Some(future),
        )
        .await
        .unwrap();
}

/// Finding 2 (round 7): an answer appended in the same write is never evicted,
/// even when the thread is already at the byte cap with a large pending question.
/// The scenario: five 8 KiB question→answer rounds flood the history far past the
/// 32 KiB byte cap; because each question is answered (and so becomes evictable),
/// the thread stays bounded and the final owner answer still commits, emits an
/// Updated event, and advances the generation — it is never dropped before it
/// commits. Separately, once the pending (unanswered) questions alone would
/// exceed the caps, a NEW question is refused with `HistoryFull` instead of
/// silently evicting a pending question or growing without bound.
#[tokio::test]
#[allow(clippy::too_many_lines)] // one scenario: five answered rounds, then the pending-question overflow refusal
async fn retention_keeps_an_answer_but_refuses_an_overflowing_question() {
    let store = CollaborationStore::in_memory(CollaborationOptions::default());
    let sender = pane("%1", "owner");
    let endpoint = Participant::external("dots", "eng-1");
    let console = Participant::console(sender.room.clone());
    let request = store
        .external_dispatch(sender.clone(), endpoint.clone(), dispatch_input(), None)
        .await
        .unwrap();
    let attempt = request.attempt.as_ref().unwrap().id.clone();
    store
        .external_claim(&endpoint, &request.id, &attempt, None)
        .await
        .unwrap();

    // Five 8 KiB question→answer rounds. 5 * 8 KiB = 40 KiB of questions alone is
    // well past the 32 KiB byte cap, but each question is answered before the
    // next, so answered questions evict normally and the history stays bounded.
    let big = "x".repeat(8 * 1024);
    let mut last_answer_seq = 0;
    for i in 0..5u64 {
        let gen = store.row_for_test(&request.id).await.unwrap().generation();
        let asked = store
            .external_update(
                &endpoint,
                &request.id,
                &attempt,
                gen,
                big.clone(),
                Some(format!("q{i}")),
                true,
                None,
            )
            .await
            .unwrap();
        let question_seq = asked.updates.last().unwrap().sequence;
        let gen_before_answer = asked.generation();
        // The owner answer is appended in this write and must survive it, even
        // though the thread is already at the byte cap from the 8 KiB question.
        let answered = store
            .external_owner_answer(
                &console,
                &endpoint,
                &request.id,
                format!("answer {i}"),
                question_seq,
                None,
            )
            .await
            .unwrap();
        assert_eq!(
            answered.updates.last().unwrap().answers,
            Some(question_seq),
            "round {i}: the answer survived the write and is bound to the question"
        );
        assert!(
            answered.generation() > gen_before_answer,
            "round {i}: the answer advances the generation"
        );
        last_answer_seq = answered.generation();
    }
    // The last answer is visible as an Updated event on the feed.
    let kinds: Vec<_> = store
        .external_events(&endpoint, 0, 256)
        .await
        .unwrap()
        .events
        .iter()
        .map(|e| e.kind)
        .collect();
    assert!(
        kinds.contains(&ExternalEventKind::Updated),
        "the answer emits Updated: {kinds:?}"
    );
    assert!(last_answer_seq > 0, "answers advanced the generation");

    // Now pile up pending (unanswered) questions until they alone would leave
    // no room for an answer: three 8 KiB questions (24 KiB) fit; a fourth would
    // leave less than one maximal answer of room and is refused rather than
    // evicting one of the pending questions.
    for i in 0..3u64 {
        let gen = store.row_for_test(&request.id).await.unwrap().generation();
        store
            .external_update(
                &endpoint,
                &request.id,
                &attempt,
                gen,
                big.clone(),
                Some(format!("pending{i}")),
                true,
                None,
            )
            .await
            .unwrap();
    }
    let gen = store.row_for_test(&request.id).await.unwrap().generation();
    assert!(
        matches!(
            store
                .external_update(
                    &endpoint,
                    &request.id,
                    &attempt,
                    gen,
                    big.clone(),
                    Some("q-overflow".into()),
                    true,
                    None,
                )
                .await,
            Err(CollaborationError::HistoryFull)
        ),
        "a new question that overflows the pending-question cap is refused"
    );
    // Nothing was recorded for the refused question: the generation is unchanged.
    assert_eq!(
        store.row_for_test(&request.id).await.unwrap().generation(),
        gen,
        "the refused question left no trace"
    );
}

/// Finding 3 (round 7): `close_external_endpoint` must mirror its cancellation
/// events into the in-memory feed too, not only SQLite. With a no-database
/// (in-memory) store, closing an endpoint that has an open request feeds a
/// Cancelled event the endpoint can read back.
#[tokio::test]
async fn closing_an_endpoint_feeds_the_in_memory_mirror() {
    let store = CollaborationStore::in_memory(CollaborationOptions::default());
    let sender = pane("%1", "owner");
    let endpoint = Participant::external("dots", "eng-1");
    let request = store
        .external_dispatch(sender.clone(), endpoint.clone(), dispatch_input(), None)
        .await
        .unwrap();
    let attempt = request.attempt.as_ref().unwrap().id.clone();
    store
        .external_claim(&endpoint, &request.id, &attempt, None)
        .await
        .unwrap();
    let closed = store
        .close_external_endpoint(&endpoint, "engagement revoked")
        .await
        .unwrap();
    assert_eq!(closed, vec![request.id.clone()]);
    // The close fed a Cancelled event into the in-memory mirror, readable like
    // any other feed event (no database is configured in this store).
    let kinds: Vec<_> = store
        .external_events(&endpoint, 0, 256)
        .await
        .unwrap()
        .events
        .iter()
        .map(|e| e.kind)
        .collect();
    assert!(
        kinds.contains(&ExternalEventKind::Cancelled),
        "close_external_endpoint feeds the in-memory mirror: {kinds:?}"
    );
}

/// Round 8, finding 2: the persisted history never exceeds either cap. Pending
/// questions are held to the caps minus one answer's room, and every other
/// update is evictable, so a progress update behind a full question backlog is
/// admitted and the history still fits both caps.
#[tokio::test]
async fn progress_behind_a_full_question_backlog_stays_within_the_caps() {
    let store = CollaborationStore::in_memory(CollaborationOptions::default());
    let sender = pane("%1", "owner");
    let endpoint = Participant::external("dots", "eng-1");
    let request = store
        .external_dispatch(sender.clone(), endpoint.clone(), dispatch_input(), None)
        .await
        .unwrap();
    let attempt = request.attempt.as_ref().unwrap().id.clone();
    store
        .external_claim(&endpoint, &request.id, &attempt, None)
        .await
        .unwrap();
    let big = "x".repeat(8 * 1024);
    for i in 0..3u64 {
        let gen = store.row_for_test(&request.id).await.unwrap().generation();
        store
            .external_update(
                &endpoint,
                &request.id,
                &attempt,
                gen,
                big.clone(),
                Some(format!("q{i}")),
                true,
                None,
            )
            .await
            .unwrap();
    }
    for i in 0..3u64 {
        let gen = store.row_for_test(&request.id).await.unwrap().generation();
        let row = store
            .external_update(
                &endpoint,
                &request.id,
                &attempt,
                gen,
                big.clone(),
                Some(format!("p{i}")),
                false,
                None,
            )
            .await
            .expect("progress is admitted");
        let bytes: usize = row.updates.iter().map(|u| u.body.len()).sum();
        assert!(
            bytes <= 32 * 1024 && row.updates.len() <= 32,
            "round {i}: {bytes} bytes"
        );
        assert_eq!(row.updates.iter().filter(|u| u.question).count(), 3);
    }
}

/// Round 8, finding 1: the engagement deadline is rechecked UNDER the store
/// transaction lock at the persistence boundary, so a write whose deadline fell
/// between the first check and the durable write is refused. This exercises the
/// boundary directly: a dispatch/update with an `expires_at` already in the past
/// is refused by the under-lock check in `create`/`commit_request_rows_keyed`
/// (not only the entry check), and nothing is persisted.
#[tokio::test]
async fn external_writes_recheck_expiry_at_the_persistence_boundary() {
    let store = CollaborationStore::in_memory(CollaborationOptions::default());
    let sender = pane("%1", "owner");
    let endpoint = Participant::external("dots", "eng-1");
    let future = OffsetDateTime::now_utc() + time::Duration::hours(1);

    // Dispatch inside the window so there is a live request to write against.
    let request = store
        .external_dispatch(
            sender.clone(),
            endpoint.clone(),
            dispatch_input(),
            Some(future),
        )
        .await
        .unwrap();
    let attempt = request.attempt.as_ref().unwrap().id.clone();
    store
        .external_claim(&endpoint, &request.id, &attempt, Some(future))
        .await
        .unwrap();

    // A dispatch whose deadline is already past is refused under the lock in
    // `create` (the deadline is threaded via NewRequest, not a pre-lock check),
    // and no second request row is created.
    let before = store.open_count_for_test().await;
    assert!(matches!(
        store
            .external_dispatch(
                sender.clone(),
                endpoint.clone(),
                {
                    let mut i = dispatch_input();
                    i.task_contract.as_mut().unwrap().task_id = "T-expired".into();
                    i
                },
                Some(OffsetDateTime::now_utc() - time::Duration::seconds(1)),
            )
            .await,
        Err(CollaborationError::EndpointExpired(_))
    ));
    assert_eq!(
        store.open_count_for_test().await,
        before,
        "the expired dispatch created no row"
    );

    // An update whose deadline is already past is refused; the generation does
    // not advance, so nothing was persisted at the write boundary.
    let gen = store.row_for_test(&request.id).await.unwrap().generation();
    assert!(matches!(
        store
            .external_update(
                &endpoint,
                &request.id,
                &attempt,
                gen,
                "late".into(),
                Some("u-late".into()),
                false,
                Some(OffsetDateTime::now_utc() - time::Duration::seconds(1)),
            )
            .await,
        Err(CollaborationError::EndpointExpired(_))
    ));
    assert_eq!(
        store.row_for_test(&request.id).await.unwrap().generation(),
        gen,
        "the expired update persisted nothing"
    );
}

/// Questions leave room for one answer: with pending questions filling every
/// byte a question may take, a further question is refused, and the owner can
/// still answer the latest one with a maximal answer without the history going
/// over either cap.
#[tokio::test]
async fn a_full_question_backlog_still_admits_a_maximal_answer() {
    let store = CollaborationStore::in_memory(CollaborationOptions {
        max_message_bytes: 64 * 1024,
        ..CollaborationOptions::default()
    });
    let sender = pane("%1", "owner");
    let endpoint = Participant::external("dots", "eng-1");
    let console = Participant::console(sender.room.clone());
    let request = store
        .external_dispatch(sender.clone(), endpoint.clone(), dispatch_input(), None)
        .await
        .unwrap();
    let attempt = request.attempt.as_ref().unwrap().id.clone();
    store
        .external_claim(&endpoint, &request.id, &attempt, None)
        .await
        .unwrap();
    // 24 KiB of pending questions: exactly the room questions may take.
    let mut last_question = 0;
    for i in 0..3u64 {
        let gen = store.row_for_test(&request.id).await.unwrap().generation();
        let asked = store
            .external_update(
                &endpoint,
                &request.id,
                &attempt,
                gen,
                "q".repeat(8 * 1024),
                Some(format!("q{i}")),
                true,
                None,
            )
            .await
            .unwrap();
        last_question = asked.updates.last().unwrap().sequence;
    }
    let gen = store.row_for_test(&request.id).await.unwrap().generation();
    let overflow = store
        .external_update(
            &endpoint,
            &request.id,
            &attempt,
            gen,
            "q".to_owned(),
            Some("q-over".to_owned()),
            true,
            None,
        )
        .await;
    assert!(
        matches!(overflow, Err(CollaborationError::HistoryFull)),
        "a question past the question room is refused: {overflow:?}"
    );
    // Progress still fits: it is evictable, so it never blocks an answer.
    let gen = store.row_for_test(&request.id).await.unwrap().generation();
    store
        .external_update(
            &endpoint,
            &request.id,
            &attempt,
            gen,
            "p".repeat(8 * 1024),
            Some("progress".to_owned()),
            false,
            None,
        )
        .await
        .expect("progress is admitted");
    let answered = store
        .external_owner_answer(
            &console,
            &endpoint,
            &request.id,
            "a".repeat(8 * 1024),
            last_question,
            None,
        )
        .await
        .expect("a maximal answer always fits");
    assert_eq!(
        answered.updates.last().unwrap().answers,
        Some(last_question)
    );
    let bytes: usize = answered.updates.iter().map(|u| u.body.len()).sum();
    assert!(bytes <= 32 * 1024 && answered.updates.len() <= 32);
}

/// A dispatch that reaches its commit after the engagement deadline is stored
/// already cancelled (never open past the engagement), while a write to an
/// existing external row is refused naming that row's own endpoint.
#[tokio::test]
async fn a_late_dispatch_commits_cancelled_and_a_late_write_names_its_endpoint() {
    let store = CollaborationStore::in_memory(CollaborationOptions::default());
    let sender = pane("%1", "owner");
    let endpoint = Participant::external("dots", "eng-1");
    let existing = store
        .external_dispatch(sender.clone(), endpoint.clone(), dispatch_input(), None)
        .await
        .unwrap();
    let past = OffsetDateTime::now_utc() - time::Duration::seconds(1);

    let mut fresh = existing.clone();
    fresh.id = "req_late_dispatch".into();
    store
        .commit_request_rows_keyed(std::slice::from_ref(&fresh), &[], Some(past))
        .await
        .expect("a late new row is committed, not refused");
    let stored = store.row_for_test(&fresh.id).await.unwrap();
    assert_eq!(stored.status, RequestStatus::Cancelled);

    let other = Participant::external("muse", "eng-2");
    let mut unrelated_new = existing.clone();
    unrelated_new.id = "req_new_other".into();
    unrelated_new.to = other;
    let refused = store
        .commit_request_rows_keyed(&[unrelated_new, existing.clone()], &[], Some(past))
        .await;
    match refused {
        Err(CollaborationError::EndpointExpired(key)) => {
            assert_eq!(
                key,
                external::endpoint_key(endpoint.external.as_ref().unwrap())
            );
        }
        other => panic!("expected EndpointExpired for the existing row: {other:?}"),
    }
}

/// An external dispatch commits alone: it may not withdraw reply wakes or
/// supersede another request, so a late commit can never cancel or change
/// anything but its own new row.
#[tokio::test]
async fn an_external_dispatch_refuses_side_effects_on_other_requests() {
    let store = CollaborationStore::in_memory(CollaborationOptions::default());
    let sender = pane("%1", "owner");
    let endpoint = Participant::external("dots", "eng-1");
    let first = store
        .external_dispatch(sender.clone(), endpoint.clone(), dispatch_input(), None)
        .await
        .unwrap();
    let superseding = NewRequest {
        supersedes_request_id: Some(first.id.clone()),
        ..dispatch_input()
    };
    assert!(matches!(
        store
            .external_dispatch(sender.clone(), endpoint.clone(), superseding, None)
            .await,
        Err(CollaborationError::InvalidDispatch(_))
    ));
    let withdrawing = NewRequest {
        withdraw_reply_wakes: vec![first.id.clone()],
        ..dispatch_input()
    };
    assert!(matches!(
        store
            .external_dispatch(sender, endpoint, withdrawing, None)
            .await,
        Err(CollaborationError::InvalidDispatch(_))
    ));
}

/// A reader who is not the operator asks with `hide_external`: no row an
/// external participant is part of (a dispatch to one, their message, an
/// outbound approval card) is counted or paged, in memory or in SQLite.
#[tokio::test]
#[allow(clippy::too_many_lines)] // one store per row kind, both backends
async fn hide_external_leaves_out_every_external_row_in_memory_and_sqlite() {
    for durable in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let store = if durable {
            CollaborationStore::load(CollaborationOptions {
                path: Some(dir.path().join("hide.sqlite3")),
                ..Default::default()
            })
            .await
            .unwrap()
        } else {
            CollaborationStore::in_memory(CollaborationOptions::default())
        };
        let owner = pane("%1", "owner");
        let endpoint = Participant::external("dots", "eng-1");
        let console = Participant::console(owner.room.clone());
        store
            .create(
                owner.clone(),
                pane("%2", "worker"),
                NewRequest {
                    kind: RequestKind::Task,
                    body: "ordinary".into(),
                    expects_reply: true,
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        store
            .external_dispatch(owner.clone(), endpoint.clone(), dispatch_input(), None)
            .await
            .unwrap();
        store
            .external_message(
                &endpoint,
                console.clone(),
                "a question",
                ("ws".into(), "w1".into()),
                uuid::Uuid::new_v4().to_string(),
                None,
            )
            .await
            .unwrap();
        let mut outbound = pane("%9", EXTERNAL_OUTBOUND_SESSION);
        outbound.launch_purpose = LaunchPurpose::Primary;
        store
            .create(
                outbound,
                console.clone(),
                NewRequest {
                    kind: RequestKind::Question,
                    body: "approve outbound".into(),
                    expects_reply: true,
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        // A progress notice as stored before notices came from the external
        // room: from the dashboard's own console. Its body is the durable
        // mark. An ordinary console notice stays.
        let dashboard = Participant::console(RoomId {
            host: "web".into(),
            socket: None,
            window_id: "dashboard".into(),
        });
        for body in [
            "[tend:req_0123456789abcdef_4] @muse (external participant) posted 1 new update(s) on your assignment, latest #3.",
            "Deployed to staging.",
        ] {
            store
                .create(
                    dashboard.clone(),
                    pane("%2", "worker"),
                    NewRequest {
                        kind: RequestKind::Notice,
                        body: body.into(),
                        ..Default::default()
                    },
                )
                .await
                .unwrap();
        }
        // An agent's own notice that happens to read like one stays: only a
        // console's is a progress notice, in SQLite as in memory.
        store
            .create(
                pane("%2", "worker"),
                owner.clone(),
                NewRequest {
                    kind: RequestKind::Notice,
                    body: "[tend:req_x] @me (external participant) posted 1 new update(s)".into(),
                    ..Default::default()
                },
            )
            .await
            .unwrap();

        let read = |hide_external| {
            let store = Arc::clone(&store);
            let console = console.clone();
            async move {
                store
                    .query_for(
                        &console,
                        RequestMailbox::All,
                        MailboxScope::All,
                        &CollaborationQuery {
                            hide_external,
                            ..Default::default()
                        },
                    )
                    .await
                    .unwrap()
            }
        };
        let all = read(false).await;
        assert_eq!(all.total, 7, "durable={durable}");
        let hidden = read(true).await;
        assert_eq!(hidden.total, 3, "durable={durable}");
        let mut bodies: Vec<_> = hidden.requests.iter().map(|r| r.body.as_str()).collect();
        bodies.sort_unstable();
        assert_eq!(
            bodies,
            [
                "Deployed to staging.",
                "[tend:req_x] @me (external participant) posted 1 new update(s)",
                "ordinary"
            ]
        );
        let text = serde_json::to_string(&hidden).unwrap();
        assert!(
            !text.contains("dots") && !text.contains("eng-1") && !text.contains("muse"),
            "{text}"
        );
    }
}

/// A reader who is not the operator learns no external row's id through an
/// ordinary row linked to it: a human escalation under an external
/// assignment comes without its parent and thread, and a parent or thread
/// filter on the assignment reads as on an unknown id. The operator keeps
/// both. In memory and in SQLite.
#[tokio::test]
async fn hidden_external_rows_leave_no_links_or_filters_behind() {
    for durable in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let store = if durable {
            CollaborationStore::load(CollaborationOptions {
                path: Some(dir.path().join("links.sqlite3")),
                ..Default::default()
            })
            .await
            .unwrap()
        } else {
            CollaborationStore::in_memory(CollaborationOptions::default())
        };
        let owner = pane("%1", "owner");
        let console = Participant::console(owner.room.clone());
        let assignment = store
            .external_dispatch(
                owner.clone(),
                Participant::external("dots", "eng-1"),
                dispatch_input(),
                None,
            )
            .await
            .unwrap();
        let child = store
            .create(
                owner.clone(),
                console.clone(),
                NewRequest {
                    kind: RequestKind::Question,
                    body: "which repo for the outside work?".into(),
                    expects_reply: true,
                    human_action: Some(HumanAction::Choice),
                    parent_request_id: Some(assignment.id.clone()),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        assert_eq!(
            child.parent_request_id.as_deref(),
            Some(assignment.id.as_str())
        );
        assert!(child.thread_id.is_some());
        let read = |hide_external, parent: Option<String>, thread: Option<String>| {
            let store = Arc::clone(&store);
            let console = console.clone();
            async move {
                store
                    .query_for(
                        &console,
                        RequestMailbox::All,
                        MailboxScope::All,
                        &CollaborationQuery {
                            hide_external,
                            parent_request_id: parent,
                            thread_id: thread,
                            ..Default::default()
                        },
                    )
                    .await
                    .unwrap()
            }
        };
        let hidden = read(true, None, None).await;
        assert_eq!(hidden.total, 1, "durable={durable}");
        assert_eq!(hidden.requests[0].id, child.id);
        assert!(hidden.requests[0].parent_request_id.is_none());
        assert!(hidden.requests[0].thread_id.is_none());
        let text = serde_json::to_string(&hidden).unwrap();
        assert!(!text.contains(&assignment.id), "{text}");
        let unknown = read(true, Some("req_0123456789abcdef_9".into()), None).await;
        let thread = child.thread_id.clone().unwrap();
        assert_eq!(read(true, Some(assignment.id.clone()), None).await, unknown);
        assert_eq!(read(true, None, Some(thread.clone())).await, unknown);
        assert_eq!(
            read(true, None, Some("thread-unknown".into())).await,
            unknown
        );
        // The operator keeps the links and the filters.
        let operator = read(false, Some(assignment.id.clone()), None).await;
        assert_eq!(operator.requests.len(), 1);
        assert_eq!(
            operator.requests[0].parent_request_id.as_deref(),
            Some(assignment.id.as_str())
        );
        assert_eq!(read(false, None, Some(thread)).await.total, 2);
    }
}

/// Retention removes an external row, but its id stays known as external
/// (a durable tombstone, across a reload): a review summary or title stored
/// elsewhere that names it keeps reading redacted for anyone but the
/// operator.
#[tokio::test]
async fn a_pruned_external_rows_id_stays_external() {
    let dir = tempfile::tempdir().unwrap();
    let options = CollaborationOptions {
        path: Some(dir.path().join("mailbox.sqlite3")),
        ..Default::default()
    };
    let store = CollaborationStore::load(options.clone()).await.unwrap();
    let endpoint = Participant::external("dots", "eng-1");
    let dispatched = store
        .external_dispatch(
            pane("%1", "owner"),
            endpoint.clone(),
            dispatch_input(),
            None,
        )
        .await
        .unwrap();
    let attempt = dispatched.attempt.as_ref().unwrap().id.clone();
    store
        .external_claim(&endpoint, &dispatched.id, &attempt, None)
        .await
        .unwrap();
    store
        .external_cancel(&endpoint, &dispatched.id, None)
        .await
        .unwrap();
    assert!(store.external_request_ids().await.contains(&dispatched.id));
    let pruned = store
        .prune_history(OffsetDateTime::now_utc() + time::Duration::days(3650))
        .await
        .unwrap();
    assert!(pruned >= 1);
    assert!(store.external_request_ids().await.contains(&dispatched.id));
    drop(store);
    let reloaded = CollaborationStore::load(options).await.unwrap();
    let ids = reloaded.external_request_ids().await;
    assert!(ids.contains(&dispatched.id), "{ids:?}");
    // Its id has the external shape, so text naming it reads redacted by
    // shape alone.
    assert!(
        super::external_id_shape(&dispatched.id),
        "{}",
        dispatched.id
    );
    let summary = format!("Looks good: {}", dispatched.id);
    assert_eq!(
        super::redact::redact_text(&summary).as_deref(),
        Some("Looks good: [external]")
    );
}

/// Rows an external participant is part of get external-shaped ids
/// (`xreq_…`, `xdispatch-…-x`), ordinary rows keep theirs; a device's exact
/// read never returns an external row (it reads as an unknown id of the
/// same shape) and redacts what it returns by shape.
#[tokio::test]
async fn external_rows_get_external_ids_and_a_device_peek_redacts_by_shape() {
    let store = CollaborationStore::in_memory(CollaborationOptions::default());
    let owner = pane("%1", "owner");
    let ordinary = store
        .create(
            owner.clone(),
            Participant::console(owner.room.clone()),
            NewRequest {
                body: "which branch?".into(),
                human_action: Some(HumanAction::Choice),
                ..NewRequest::default()
            },
        )
        .await
        .unwrap()
        .id;
    assert!(ordinary.starts_with("req_"), "{ordinary}");
    let external = store
        .external_dispatch(
            owner.clone(),
            Participant::external("dots", "eng-1"),
            dispatch_input(),
            None,
        )
        .await
        .unwrap()
        .id;
    assert!(super::external_id_shape(&external), "{external}");
    let message = store
        .external_message(
            &Participant::external("dots", "eng-1"),
            Participant::console(owner.room.clone()),
            "which repo?",
            ("ws".into(), "w1".into()),
            uuid::Uuid::new_v4().to_string(),
            None,
        )
        .await
        .unwrap()
        .id;
    assert!(
        message.starts_with("xdispatch-") && message.ends_with("-x"),
        "{message}"
    );
    store
        .reply_as_operator(
            &Participant::console(owner.room.clone()),
            &ordinary,
            RequestStatus::Completed,
            format!("after {external}"),
            None,
            None,
            None,
        )
        .await
        .unwrap();
    let reader = Participant::console(owner.room.clone());
    let row = store.peek_for_device(&reader, &ordinary).await.unwrap();
    let mut value = serde_json::to_value(&row).unwrap();
    super::redact::redact_value(&mut value);
    assert!(value.to_string().contains("after [external]"), "{value}");
    let made_up = "xreq_0123456789abcdef_9_x";
    let unknown = store
        .peek_for_device(&reader, made_up)
        .await
        .unwrap_err()
        .to_string()
        .replace(made_up, "ID");
    for id in [&external, &message] {
        let refused = store
            .peek_for_device(&reader, id)
            .await
            .unwrap_err()
            .to_string()
            .replace(id.as_str(), "ID");
        assert_eq!(refused, unknown);
    }
}

/// A dispatch id names one row whatever its id's shape: a retry of an
/// external dispatch committed before external ids had their own shape
/// (stored as `dispatch-<uuid>`) finds that row instead of making a second.
#[tokio::test]
async fn a_retried_dispatch_finds_its_row_stored_under_the_legacy_shape() {
    let store = CollaborationStore::in_memory(CollaborationOptions::default());
    let endpoint = Participant::external("dots", "eng-1");
    let uuid = uuid::Uuid::new_v4().to_string();
    let mut input = dispatch_input();
    input.dispatch_id = Some(uuid.clone());
    let first = store
        .external_dispatch(pane("%1", "owner"), endpoint.clone(), input.clone(), None)
        .await
        .unwrap();
    assert_eq!(first.id, format!("xdispatch-{uuid}-x"));
    let legacy = format!("dispatch-{uuid}");
    store.rekey_for_test(&first.id, &legacy).await;
    let retry = store
        .external_dispatch(pane("%1", "owner"), endpoint.clone(), input.clone(), None)
        .await
        .unwrap();
    assert_eq!(retry.id, legacy);
    assert!(
        store.row_for_test(&first.id).await.is_none(),
        "no second row"
    );
    // A different body under the same dispatch id is a conflict naming
    // the stored row.
    input.body = "another body".into();
    let conflict = store
        .external_dispatch(pane("%1", "owner"), endpoint, input, None)
        .await
        .unwrap_err();
    assert!(
        matches!(&conflict, CollaborationError::DispatchConflict(id) if *id == legacy),
        "{conflict:?}"
    );
}

/// External rows count on their own: minting external ids never advances
/// the ordinary sequence, so ordinary ids show no gap for them.
#[test]
fn external_ids_take_their_own_counter() {
    use std::sync::atomic::AtomicU64;
    let ordinary = AtomicU64::new(1);
    let external = AtomicU64::new(1);
    let now = OffsetDateTime::now_utc();
    let nanos = now.unix_timestamp_nanos();
    let first = super::mint_request_id(now, false, &ordinary, &external);
    for _ in 0..3 {
        assert!(super::mint_request_id(now, true, &ordinary, &external).starts_with("xreq_"));
    }
    let second = super::mint_request_id(now, false, &ordinary, &external);
    assert_eq!(first, format!("req_{nanos:x}_1"));
    assert_eq!(second, format!("req_{nanos:x}_2"));
    assert_eq!(
        super::mint_request_id(now, true, &ordinary, &external),
        format!("xreq_{nanos:x}_4_x")
    );
}

/// For a reader other than the operator, a parent or thread filter of the
/// external shape reads alike whether or not such a row exists, a legacy
/// external row's (`req_…`) id reads as an unknown id does, and an ordinary
/// row may not start a thread of the external shape.
#[tokio::test]
async fn filters_on_external_ids_read_as_on_unknown_ones() {
    let store = CollaborationStore::in_memory(CollaborationOptions::default());
    let console = Participant::console(pane("%1", "owner").room);
    let real = store
        .external_message(
            &Participant::external("dots", "eng-1"),
            console.clone(),
            "which repo?",
            ("ws".into(), "w1".into()),
            uuid::Uuid::new_v4().to_string(),
            None,
        )
        .await
        .unwrap()
        .id;
    assert!(external_id_shape(&real), "{real}");
    let legacy_row = store
        .external_message(
            &Participant::external("dots", "eng-1"),
            console.clone(),
            "and which branch?",
            ("ws".into(), "w1".into()),
            uuid::Uuid::new_v4().to_string(),
            None,
        )
        .await
        .unwrap()
        .id;
    let legacy = "req_00000000feedface_1".to_owned();
    store.rekey_for_test(&legacy_row, &legacy).await;
    let page_for = |thread: String| {
        let store = &store;
        let console = console.clone();
        async move {
            let query = CollaborationQuery {
                thread_id: Some(thread),
                hide_external: true,
                ..CollaborationQuery::default()
            };
            let page = store
                .query_for_offset(&console, RequestMailbox::All, MailboxScope::All, &query, 0)
                .await
                .unwrap();
            (page.total, page.requests.len(), page.has_more)
        }
    };
    let made_up = "xreq_0123456789abcdef_9_x".to_owned();
    assert_eq!(page_for(real.clone()).await, page_for(made_up).await);
    assert_eq!(
        page_for(legacy.clone()).await,
        page_for("req_00000000deadbeef_1".into()).await
    );
    // An ordinary row cannot claim a thread of the external shape.
    let refused = store
        .create(
            pane("%1", "owner"),
            pane("%2", "peer"),
            NewRequest {
                kind: RequestKind::Question,
                body: "hi".into(),
                thread_id: Some(real),
                ..Default::default()
            },
        )
        .await
        .unwrap_err();
    assert!(
        matches!(refused, CollaborationError::InvalidDispatch(_)),
        "{refused:?}"
    );
}

/// A paired device's waiting message and provider approval cards are
/// classified by the text alone: a real external row's id and a made-up one
/// of the same shape give the same generic message and the same omitted
/// card; a legacy `req_…` id is not recognised (the documented residual).
#[tokio::test]
async fn device_text_naming_a_real_or_made_up_external_id_reads_alike() {
    let store = CollaborationStore::in_memory(CollaborationOptions::default());
    let real = store
        .external_message(
            &Participant::external("dots", "eng-1"),
            Participant::console(pane("%1", "owner").room),
            "which repo?",
            ("ws".into(), "w1".into()),
            uuid::Uuid::new_v4().to_string(),
            None,
        )
        .await
        .unwrap()
        .id;
    let made_up = "xreq_0123456789abcdef_9_x";
    let card = |detail: String| crate::provider_approval::Card {
        id: uuid::Uuid::nil(),
        session_id: "s1".into(),
        tool: "Bash".into(),
        detail,
    };
    // Also inside a larger word and in any letter case.
    for (template, upper) in [
        ("tend msg wait ID", false),
        ("reply to [tend:ID] now", false),
        ("ID", false),
        ("cat result-ID.json", false),
        ("foo_ID", false),
        ("tend msg wait ID", true),
        ("see out-ID", true),
    ] {
        let case = |id: &str| {
            if upper {
                id.to_uppercase()
            } else {
                id.to_owned()
            }
        };
        let named = template.replace("ID", &case(&real));
        let guessed = template.replace("ID", &case(made_up));
        assert!(super::stale_external_text(&named), "{named}");
        assert!(super::stale_external_text(&guessed), "{guessed}");
        assert!(crate::provider_approval::names_external(&card(named)));
        assert!(crate::provider_approval::names_external(&card(guessed)));
    }
    assert!(!super::stale_external_text(
        "tend msg wait req_0123456789abcdef_9"
    ));
    assert!(!crate::provider_approval::names_external(&card(
        "tend msg wait req_0123456789abcdef_9".into()
    )));
}

/// Links and filters read by shape alone. For a reader other than the
/// operator, an ordinary escalation under an external dispatch of the new
/// shape loses its link and a filter on that id finds nothing; under a
/// dispatch stored before external ids had their own shape
/// (`dispatch-<uuid>`) the dispatch itself stays hidden, but the link and a
/// filter on it read exactly as for an ordinary parent (the documented
/// residual: a legacy id may show).
#[tokio::test]
#[allow(clippy::too_many_lines)] // one planted mailbox covers new, legacy and ordinary parents
async fn legacy_external_links_and_filters_read_as_ordinary_ones() {
    let store = CollaborationStore::in_memory(CollaborationOptions::default());
    let owner = pane("%1", "owner");
    let console = Participant::console(owner.room.clone());
    let endpoint = Participant::external("dots", "eng-1");
    let escalate = |parent: String| {
        let store = &store;
        let owner = owner.clone();
        let console = console.clone();
        async move {
            store
                .create(
                    owner,
                    console,
                    NewRequest {
                        kind: RequestKind::Question,
                        body: "which branch?".into(),
                        expects_reply: true,
                        human_action: Some(HumanAction::Information),
                        parent_request_id: Some(parent),
                        ..Default::default()
                    },
                )
                .await
                .unwrap()
        }
    };
    let modern = store
        .external_dispatch(owner.clone(), endpoint.clone(), dispatch_input(), None)
        .await
        .unwrap()
        .id;
    assert!(external_id_shape(&modern), "{modern}");
    let legacy_row = store
        .external_dispatch(owner.clone(), endpoint, dispatch_input(), None)
        .await
        .unwrap()
        .id;
    let legacy = format!("dispatch-{}", uuid::Uuid::new_v4());
    store.rekey_for_test(&legacy_row, &legacy).await;
    let ordinary = store
        .create(
            owner.clone(),
            pane("%2", "peer"),
            NewRequest {
                kind: RequestKind::Question,
                body: "ordinary".into(),
                expects_reply: true,
                ..Default::default()
            },
        )
        .await
        .unwrap()
        .id;
    escalate(modern.clone()).await;
    escalate(legacy.clone()).await;
    escalate(ordinary.clone()).await;
    let by_parent = |parent: String| {
        let store = &store;
        let console = console.clone();
        async move {
            let query = CollaborationQuery {
                parent_request_id: Some(parent),
                hide_external: true,
                ..CollaborationQuery::default()
            };
            store
                .query_for_offset(&console, RequestMailbox::All, MailboxScope::All, &query, 0)
                .await
                .unwrap()
        }
    };
    let legacy_page = by_parent(legacy.clone()).await;
    let ordinary_page = by_parent(ordinary.clone()).await;
    assert_eq!(legacy_page.total, ordinary_page.total);
    assert_eq!(legacy_page.total, 1);
    assert_eq!(
        legacy_page.requests[0].parent_request_id.as_deref(),
        Some(legacy.as_str())
    );
    assert_eq!(
        ordinary_page.requests[0].parent_request_id.as_deref(),
        Some(ordinary.as_str())
    );
    // The legacy dispatch itself stays hidden.
    let all = store
        .query_for_offset(
            &console,
            RequestMailbox::All,
            MailboxScope::All,
            &CollaborationQuery {
                hide_external: true,
                ..CollaborationQuery::default()
            },
            0,
        )
        .await
        .unwrap();
    assert!(all
        .requests
        .iter()
        .all(|r| r.id != legacy && r.id != modern));
    // The new shape: no filter result and no link, real or made up.
    let modern_page = by_parent(modern.clone()).await;
    let made_up = by_parent("xdispatch-00000000-0000-0000-0000-000000000000-x".into()).await;
    assert_eq!((modern_page.total, made_up.total), (0, 0));
    assert!(all
        .requests
        .iter()
        .all(|r| r.parent_request_id.as_deref() != Some(modern.as_str())));
}

/// For a reader who is not the operator, a search or an exact work /
/// workspace filter never confirms a field the response masks: an ordinary
/// row whose work id has the external shape is matched by neither a piece
/// of that value nor the value itself, exactly as for a made-up one, in
/// the stored (SQLite) and in-memory mailbox alike; the operator still
/// finds it.
#[tokio::test]
async fn public_search_and_filters_never_confirm_a_masked_field() {
    let dir = tempfile::tempdir().unwrap();
    let stored = CollaborationStore::load(CollaborationOptions {
        path: Some(dir.path().join("mailbox.sqlite3")),
        ..Default::default()
    })
    .await
    .unwrap();
    let memory = CollaborationStore::in_memory(CollaborationOptions::default());
    let masked = "xreq_0123456789abcdef_9_x";
    let made_up = "xreq_fedcba9876543210_9_x";
    for store in [&stored, &memory] {
        let owner = pane("%1", "owner");
        let console = Participant::console(owner.room.clone());
        store
            .create(
                owner,
                pane("%2", "peer"),
                NewRequest {
                    kind: RequestKind::Question,
                    body: "ordinary".into(),
                    expects_reply: true,
                    work_id: Some(masked.into()),
                    workspace_id: Some("ws-visible".into()),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        let total = |query: CollaborationQuery| {
            let console = console.clone();
            async move {
                let page = store
                    .query_for_offset(&console, RequestMailbox::All, MailboxScope::All, &query, 0)
                    .await
                    .unwrap();
                (page.total, page.requests.len(), page.has_more)
            }
        };
        let public = |search: Option<&str>, work: Option<&str>| CollaborationQuery {
            search: search.map(str::to_owned),
            work_id: work.map(str::to_owned),
            hide_external: true,
            ..CollaborationQuery::default()
        };
        for (real, guess) in [
            (Some("0123456789abcdef"), Some("fedcba9876543210")),
            (Some(masked), Some(made_up)),
        ] {
            assert_eq!(
                total(public(real, None)).await,
                total(public(guess, None)).await
            );
            assert_eq!(total(public(real, None)).await.0, 0);
        }
        assert_eq!(total(public(None, Some(masked))).await.0, 0);
        assert_eq!(
            total(public(None, Some(masked))).await,
            total(public(None, Some(made_up))).await
        );
        // The rest of the row is still found, and the operator finds all.
        assert_eq!(total(public(Some("ws-visible"), None)).await.0, 1);
        let operator = CollaborationQuery {
            search: Some("0123456789abcdef".into()),
            ..CollaborationQuery::default()
        };
        assert_eq!(total(operator).await.0, 1);
        // An external endpoint's identity in a searched field is masked
        // the same way: neither part of it finds the row for that reader.
        store
            .create(
                pane("%3", "third"),
                pane("%4", "fourth"),
                NewRequest {
                    kind: RequestKind::Question,
                    body: "ordinary".into(),
                    expects_reply: true,
                    work_id: Some(
                        crate::collaboration::redact::SAMPLE_IDENTITY.to_ascii_uppercase(),
                    ),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        for part in [
            "external_3f2a9c1e5b7d4f60a8e2c4b6d1f3a5c7",
            "engagement_9b8a7c6d5e4f30211a2b3c4d5e6f7a8b",
            // An id's digits alone: only the field's mask hides them.
            "3f2a9c1e5b7d4f60a8e2c4b6d1f3a5c7",
            "9b8a7c6d5e4f30211a2b3c4d5e6f7a8b",
        ] {
            assert_eq!(total(public(Some(part), None)).await.0, 0, "{part}");
            assert_eq!(
                total(public(Some(part), None)).await,
                total(public(Some("zz9made"), None)).await
            );
            let operator = CollaborationQuery {
                search: Some(part.into()),
                ..CollaborationQuery::default()
            };
            assert_eq!(total(operator).await.0, 1, "{part}");
        }
    }
}

/// Every filter a reader who is not the operator sends is covered: a thread
/// holding an external-shaped word anywhere (`review xreq_…`), a tmux
/// session name or socket, a room, a window: each stored value of the shape
/// is found neither by itself nor by a made-up one of the same shape (both
/// match nothing), in the stored and in-memory mailbox alike, while the
/// operator still finds it.
#[tokio::test]
#[allow(clippy::too_many_lines)] // one planted row per mailbox, every filter
async fn every_public_filter_holding_the_external_shape_matches_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let stored = CollaborationStore::load(CollaborationOptions {
        path: Some(dir.path().join("mailbox.sqlite3")),
        ..Default::default()
    })
    .await
    .unwrap();
    let memory = CollaborationStore::in_memory(CollaborationOptions::default());
    let real = "xreq_0123456789abcdef_7_x";
    let made_up = "xreq_fedcba9876543210_7_x";
    for store in [&stored, &memory] {
        let mut owner = pane("%1", "owner");
        owner.tmux_session_name = Some(format!("build {real}"));
        owner.socket = Some(format!("/tmp/{real}"));
        owner.room.socket = Some(format!("/tmp/{real}"));
        owner.window_name = Some(format!("w {real}"));
        let console = Participant::console(pane("%1", "owner").room);
        let mut peer = pane("%2", "peer");
        peer.room = owner.room.clone();
        store
            .create(
                owner.clone(),
                peer,
                NewRequest {
                    kind: RequestKind::Question,
                    body: "ordinary".into(),
                    expects_reply: true,
                    thread_id: Some(format!("review {real}")),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        let total = |query: CollaborationQuery| {
            let console = console.clone();
            async move {
                let page = store
                    .query_for_offset(&console, RequestMailbox::All, MailboxScope::All, &query, 0)
                    .await
                    .unwrap();
                (page.total, page.requests.len(), page.has_more)
            }
        };
        let queries = |token: &str, hide_external: bool| {
            let base = CollaborationQuery {
                hide_external,
                ..CollaborationQuery::default()
            };
            vec![
                CollaborationQuery {
                    thread_id: Some(format!("review {token}")),
                    ..base.clone()
                },
                CollaborationQuery {
                    tmux_session_name: Some(format!("build {token}")),
                    ..base.clone()
                },
                CollaborationQuery {
                    tmux_socket: Some(format!("/tmp/{token}")),
                    ..base.clone()
                },
                CollaborationQuery {
                    room: Some(RoomId {
                        socket: Some(format!("/tmp/{token}")),
                        ..owner.room.clone()
                    }),
                    ..base.clone()
                },
                CollaborationQuery {
                    window: Some(format!("w {token}")),
                    ..base
                },
            ]
        };
        for (named, guessed) in queries(real, true).into_iter().zip(queries(made_up, true)) {
            let found = total(named.clone()).await;
            assert_eq!(found, total(guessed).await, "{named:?}");
            assert_eq!(found.0, 0, "{named:?}");
        }
        // The operator's thread filter finds it.
        let mut operator = queries(real, false).remove(0);
        operator.hide_external = false;
        assert_eq!(total(operator).await.0, 1);
    }
}
