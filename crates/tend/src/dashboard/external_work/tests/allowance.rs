//! The owner's text allowance: what it covers, that a unit is charged once
//! per row and never past N, how it ends, and that every doubt asks the owner.
use super::super::store::{Row, Store, ENDED_NOTE, MAX_TEXT_ALLOWANCE};
use super::*;

/// A text-only assignment: no inputs, no basis revision.
fn text(objective: &str) -> Payload {
    Payload::Assignment {
        objective: objective.into(),
        acceptance_criteria: vec!["Answers it".into()],
        basis_revision: None,
        inputs: vec![],
        brief: None,
    }
}

async fn ask(env: &Env, engagement: &Engagement, payload: Payload) -> Value {
    ask_as(env, engagement, payload, None).await
}

async fn ask_as(
    env: &Env,
    engagement: &Engagement,
    payload: Payload,
    dispatch: Option<String>,
) -> Value {
    env.relay()
        .propose(&agent(None), engagement, "dots", payload, dispatch)
        .await
        .unwrap()
}

fn row(env: &Env, receipt: &Value) -> Row {
    env.state
        .outbound
        .get(receipt["outbound_id"].as_str().unwrap())
        .unwrap()
        .unwrap()
}

/// The owner approves `receipt`'s card on the dashboard, with or without an
/// allowance, and the sweep carries it out.
async fn approve(env: &Env, receipt: &Value, allow_text: Option<u32>) -> (StatusCode, Value) {
    let id = receipt["approval_request_id"].as_str().unwrap();
    let mut body = json!({"answer": "", "approval": "approved"});
    if let Some(allowed) = allow_text {
        body["allow_text"] = json!(allowed);
    }
    let reply = env
        .post(&format!("/api/decisions/requests/{id}"), TOKEN, &body)
        .await;
    env.relay().process_approvals().await;
    reply
}

/// The participant finishes `receipt`'s request, freeing its budget slot.
async fn finish(env: &Env, token: &str, receipt: &Value) {
    let id = row(env, receipt).request_id.unwrap();
    let (view, _) = env
        .tool(token, "ext_get_assignment", json!({"id": id}))
        .await;
    let attempt = view["attempt"]["id"].as_str().unwrap().to_owned();
    env.tool(
        token,
        "ext_claim",
        json!({"id": id, "key": format!("c-{id}")}),
    )
    .await;
    let (view, _) = env
        .tool(token, "ext_get_assignment", json!({"id": id}))
        .await;
    let (submitted, is_error) = env
        .tool(
            token,
            "ext_submit",
            json!({
                "id": id, "attempt": attempt, "key": format!("s-{id}"), "status": "failed",
                "generation": view["generation"], "summary": "Done",
                "report": {"attempt_id": attempt, "criteria": [{"criterion": 0, "outcome": "fail"}]},
            }),
        )
        .await;
    assert!(!is_error, "{submitted}");
}

/// An engagement whose first text-only send was approved with `allowed`
/// later ones, and is finished.
async fn allowed(env: &Env, allowed: Option<u32>) -> (Engagement, String) {
    let (pid, token) = env.participant("dots");
    let engagement = env.engage(&pid, "local", WORK, InputLevel::Excerpts);
    let first = ask(env, &engagement, text("First question")).await;
    assert_eq!(first["state"], "awaiting_approval", "{first}");
    let (status, reply) = approve(env, &first, allowed).await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(row(env, &first).state, State::Sent);
    finish(env, &token, &first).await;
    (engagement, token)
}

fn uses(env: &Env) -> usize {
    env.state.outbound.allowance_uses().unwrap().len()
}

#[tokio::test]
async fn approving_without_the_choice_still_asks_about_every_text() {
    let env = env().await;
    let (engagement, _) = allowed(&env, None).await;
    let next = ask(&env, &engagement, text("Second question")).await;
    assert_eq!(next["state"], "awaiting_approval", "{next}");
    assert!(env.state.outbound.allowances().unwrap().is_empty());
    assert_eq!(uses(&env), 0);
}

#[tokio::test]
async fn n_texts_go_out_and_the_next_one_asks_again() {
    let env = env().await;
    let (engagement, token) = allowed(&env, Some(2)).await;
    for left in [1, 0] {
        let sent = ask(&env, &engagement, text(&format!("With {left} left"))).await;
        assert_eq!(sent["state"], "sent", "{sent}");
        // The owner's list says so, and how many are left.
        let (status, listed) = env.get("/api/external/outbound", TOKEN).await;
        assert_eq!(status, StatusCode::OK);
        let listed = listed["outbound"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["id"] == sent["outbound_id"])
            .unwrap()
            .clone();
        assert_eq!(
            listed["text_allowance"],
            json!({"granted": 2, "remaining": left})
        );
        finish(&env, &token, &sent).await;
    }
    let asked = ask(&env, &engagement, text("One too many")).await;
    assert_eq!(asked["state"], "awaiting_approval", "{asked}");
    // Approving that one neither renews nor raises it.
    let (status, reply) = approve(&env, &asked, Some(5)).await;
    assert_eq!(status, StatusCode::CONFLICT, "{reply}");
    assert_eq!(row(&env, &asked).state, State::AwaitingApproval);
    let (status, _) = approve(&env, &asked, None).await;
    assert_eq!(status, StatusCode::OK);
    finish(&env, &token, &asked).await;
    let again = ask(&env, &engagement, text("And another")).await;
    assert_eq!(again["state"], "awaiting_approval", "{again}");
    assert_eq!(uses(&env), 2);
}

/// Sending a text under the allowance does not approve that text: the same
/// one again costs another unit, and asks once they are used up.
#[tokio::test]
async fn a_text_sent_under_the_allowance_is_not_an_approved_text() {
    let env = env().await;
    let (engagement, token) = allowed(&env, Some(1)).await;
    let sent = ask(&env, &engagement, text("Same words")).await;
    assert_eq!(sent["state"], "sent", "{sent}");
    finish(&env, &token, &sent).await;
    // Nor does the bookkeeping repair, not even after a released build ran on
    // this store and recorded it.
    let hash = text("Same words").approval_hash();
    let store = &env.state.outbound;
    store.approve_payload(&engagement.id, &hash, 1).unwrap();
    env.relay().process_approvals().await;
    assert!(!store.payload_approved(&engagement.id, &hash).unwrap());
    let approved = text("First question").approval_hash();
    assert!(store.payload_approved(&engagement.id, &approved).unwrap());
    let again = ask(&env, &engagement, text("Same words")).await;
    assert_eq!(again["state"], "awaiting_approval", "{again}");
}

/// A rollback: the last unit goes on a text, the released build records it as
/// approved and sends it again on its own, and this build comes back. Neither
/// that record nor the uncharged repeat is the owner's approval, before the
/// first repair or after it; the owner's own approval of the text is.
#[tokio::test]
async fn a_released_builds_repeat_of_an_unseen_text_is_no_approval() {
    let env = env().await;
    let (engagement, token) = allowed(&env, Some(1)).await;
    let sent = ask(&env, &engagement, text("Same words")).await;
    assert_eq!(sent["state"], "sent", "{sent}");
    finish(&env, &token, &sent).await;
    let store = &env.state.outbound;
    let hash = text("Same words").approval_hash();
    store.approve_payload(&engagement.id, &hash, 1).unwrap();
    let repeat = Row {
        id: format!("xo_{}", uuid::Uuid::new_v4().simple()),
        engagement_id: engagement.id.clone(),
        participant_id: engagement.participant_id.clone(),
        payload: text("Same words"),
        state: State::Sent,
        request_id: Some("xdispatch-00000000-0000-0000-0000-000000000009-x".into()),
        ..stored("", Some("repeat"))
    };
    store.insert(&repeat).unwrap();

    // Before any sweep: the gate itself.
    assert!(!store.payload_approved(&engagement.id, &hash).unwrap());
    env.relay()
        .repair_sent_bookkeeping(&mut super::super::Blocked::default());
    assert!(!store.payload_approved(&engagement.id, &hash).unwrap());
    assert_eq!(
        store.count_for_test(&format!(
            "SELECT COUNT(*) FROM approved_payloads WHERE payload_hash = '{hash}'"
        )),
        0,
        "nothing is left for the next rollback either"
    );
    let asked = ask(&env, &engagement, text("Same words")).await;
    assert_eq!(asked["state"], "awaiting_approval", "{asked}");

    // The owner approves exactly that text: from then on it goes directly.
    approve(&env, &asked, None).await;
    assert_eq!(row(&env, &asked).state, State::Sent);
    finish(&env, &token, &asked).await;
    env.relay().process_approvals().await;
    assert!(store.payload_approved(&engagement.id, &hash).unwrap());
    let again = ask(&env, &engagement, text("Same words")).await;
    assert_eq!(again["state"], "sent", "{again}");
    assert_eq!(uses(&env), 1);
}

/// The same rollback, stopped before the released build's repeat reached the
/// mailbox (waiting without a card, or marked on its way): this build asks the
/// owner before it writes it, once. A repeat the mailbox already has is kept.
#[tokio::test]
async fn an_interrupted_repeat_of_an_unseen_text_asks_unless_it_already_left() {
    for (on_its_way, already_left) in [(false, false), (true, false), (false, true), (true, true)] {
        let case = format!("on its way: {on_its_way}, already left: {already_left}");
        let env = env().await;
        let (engagement, token) = allowed(&env, Some(1)).await;
        let sent = ask(&env, &engagement, text("Same words")).await;
        finish(&env, &token, &sent).await;
        let store = &env.state.outbound;
        let hash = text("Same words").approval_hash();
        store.approve_payload(&engagement.id, &hash, 1).unwrap();
        let first = row(&env, &sent);
        let repeat = Row {
            id: format!("xo_{}", uuid::Uuid::new_v4().simple()),
            state: State::AwaitingApproval,
            request_id: None,
            approval_reason: None,
            dispatch_id: Some("repeat".into()),
            ..first
        };
        store.insert(&repeat).unwrap();
        if on_its_way {
            mark_dispatching(&env, &repeat.id);
        }
        if already_left {
            env.relay()
                .dispatch_assignment(&repeat, &engagement)
                .await
                .unwrap();
        }
        let events = || async {
            env.state
                .collaboration
                .external_events(&super::super::endpoint(&engagement), 0, 100)
                .await
                .unwrap()
                .events
                .iter()
                .filter(|event| {
                    event.kind == crate::collaboration::external::ExternalEventKind::Dispatched
                })
                .count()
        };
        let before = events().await;
        for _ in 0..3 {
            env.relay().process_approvals().await;
        }
        assert_eq!(events().await, before, "{case}");
        let now = store.get(&repeat.id).unwrap().unwrap();
        if already_left {
            assert_eq!(now.state, State::Sent, "{case}");
            assert!(now.approval_request_id.is_none(), "{case}");
            continue;
        }
        assert_eq!(now.state, State::AwaitingApproval, "{case}");
        assert_eq!((now.request_id, now.note), (None, None), "{case}");
        let card = json!({
            "outbound_id": repeat.id,
            "approval_request_id": now.approval_request_id.expect("a card asks the owner"),
        });
        // Approved, it goes out like any other.
        let (status, reply) = approve(&env, &card, None).await;
        assert_eq!(status, StatusCode::OK, "{case}: {reply}");
        assert_eq!(row(&env, &card).state, State::Sent, "{case}");
        assert_eq!(events().await, before + 1, "{case}");
        assert!(store.payload_approved(&engagement.id, &hash).unwrap());
    }
}

/// Whichever single table is lost, reopening the store gives no unit back.
#[test]
fn losing_any_one_table_gives_no_unit_back() {
    let tables = {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(&dir.path().join("outbound.sqlite3")).unwrap();
        store.tables_for_test()
    };
    assert!(tables.iter().any(|t| t == "text_allowance"), "{tables:?}");
    for table in tables {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("outbound.sqlite3");
        {
            let store = Store::open(&path).unwrap();
            store.choose_allowance("xo_first", 1, 1).unwrap();
            store.execute_for_test("UPDATE text_allowance SET engagement_id = 'e1'");
            assert!(store
                .insert_charged(&stored("xo_1", None))
                .unwrap()
                .is_some());
            store.execute_for_test(&format!("DROP TABLE {table}"));
        }
        let store = Store::open(&path).unwrap();
        assert!(
            store
                .insert_charged(&stored("xo_2", None))
                .unwrap()
                .is_none(),
            "{table} lost"
        );
    }
}

#[tokio::test]
async fn inputs_basis_and_answers_are_never_covered() {
    let env = env().await;
    let (engagement, token) = allowed(&env, Some(10)).await;
    let with = |inputs: Vec<Input>, basis: Option<&str>| Payload::Assignment {
        objective: "Look at this".into(),
        acceptance_criteria: vec!["Answers it".into()],
        basis_revision: basis.map(Into::into),
        inputs,
        brief: None,
    };
    let repo = Input::Repo {
        url: "https://example.test/repo".into(),
    };
    for payload in [
        with(vec![repo], None),
        with(
            vec![Input::Excerpt {
                path: "a.txt".into(),
                lines: None,
                text: "x".into(),
            }],
            None,
        ),
        with(vec![], Some("0123456789abcdef0123456789abcdef01234567")),
    ] {
        let asked = ask(&env, &engagement, payload).await;
        assert_eq!(asked["state"], "awaiting_approval", "{asked}");
        env.decide(
            asked["approval_request_id"].as_str().unwrap(),
            ApprovalDecision::Declined,
        )
        .await;
    }
    // A reply to the participant's question, on an allowed assignment.
    let sent = ask(&env, &engagement, text("Second question")).await;
    let id = row(&env, &sent).request_id.unwrap();
    let (view, _) = env
        .tool(&token, "ext_get_assignment", json!({"id": id}))
        .await;
    env.tool(&token, "ext_claim", json!({"id": id, "key": "c"}))
        .await;
    env.tool(
        &token,
        "ext_update",
        json!({"id": id, "attempt": view["attempt"]["id"], "generation": 0, "key": "q", "body": "which one?", "question": true}),
    )
    .await;
    let asked_seq = env
        .state
        .collaboration
        .peek_for(&relay_console(), &id)
        .await
        .unwrap()
        .updates
        .iter()
        .rev()
        .find(|u| u.question)
        .map(|u| u.sequence)
        .unwrap();
    let answer = ask(
        &env,
        &engagement,
        Payload::Answer {
            request_id: id,
            body: "the first".into(),
            answers_seq: asked_seq,
        },
    )
    .await;
    assert_eq!(answer["state"], "awaiting_approval", "{answer}");
    assert_eq!(uses(&env), 1);
}

#[tokio::test]
async fn it_does_not_carry_to_another_engagement() {
    let env = env().await;
    let (engagement, _) = allowed(&env, Some(10)).await;
    let other = env.engage(
        &engagement.participant_id,
        "local",
        "work-2",
        InputLevel::Excerpts,
    );
    let first = ask(&env, &other, text("First here")).await;
    assert_eq!(first["state"], "awaiting_approval", "{first}");
    approve(&env, &first, None).await;
    let next = ask(&env, &other, text("Second here")).await;
    assert_eq!(next["state"], "awaiting_approval", "{next}");
    assert_eq!(uses(&env), 0);
}

/// Naming a participant with no engagement: approving that card with the
/// choice opens the engagement and gives it the allowance.
#[tokio::test]
async fn the_open_engagement_card_takes_the_choice() {
    let env = env().await;
    let (pid, _) = env.participant("dots");
    let proposal = |objective: &str| ExternalProposal {
        from: agent(None),
        workspace_id: WS.into(),
        work_id: WORK.into(),
        kind: ExternalProposalKind::Assign {
            recipient: "dots".into(),
            request: Box::new(NewRequest {
                body: "Question".into(),
                task_contract: Some(
                    crate::collaboration::TaskContract::from_input(json!({
                        "version": 1, "task_id": "t1", "objective": objective,
                        "acceptance_criteria": ["Answers it"], "inputs": [],
                    }))
                    .unwrap(),
                ),
                ..NewRequest::default()
            }),
        },
    };
    let relay = env.relay();
    let first = relay.propose_from_agent(proposal("One")).await.unwrap();
    assert_eq!(first["engagement"], "", "{first}");
    let (status, reply) = approve(&env, &first, Some(1)).await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    let opened = env
        .external
        .engagements()
        .into_iter()
        .find(|e| e.participant_id == pid)
        .unwrap();
    assert_eq!(row(&env, &first).engagement_id, opened.id);
    let second = relay.propose_from_agent(proposal("Two")).await.unwrap();
    assert_eq!(second["state"], "sent", "{second}");
    let third = relay.propose_from_agent(proposal("Three")).await;
    // The budget may refuse it; it must never be sent.
    assert!(third.map_or(true, |r| r["state"] == "awaiting_approval"));
    assert_eq!(uses(&env), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_proposals_never_pass_the_limit() {
    let env = env().await;
    let (engagement, _) = allowed(&env, Some(1)).await;
    let (a, b) = tokio::join!(
        ask(&env, &engagement, text("Left")),
        ask(&env, &engagement, text("Right")),
    );
    let sent = [&a, &b].iter().filter(|r| r["state"] == "sent").count();
    let asked = [&a, &b]
        .iter()
        .filter(|r| r["state"] == "awaiting_approval")
        .count();
    assert_eq!((sent, asked), (1, 1), "{a} / {b}");
}

/// Twelve writers at once, five units. (One process at a time holds the
/// store: a second open is refused.)
#[test]
fn simultaneous_writers_never_pass_the_limit() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("outbound.sqlite3");
    let store = Store::open(&path).unwrap();
    store.choose_allowance("xo_first", 5, 1).unwrap();
    store.execute_for_test("UPDATE text_allowance SET engagement_id = 'e1'");
    let barrier = std::sync::Barrier::new(12);
    let charged = std::thread::scope(|scope| {
        let writers: Vec<_> = (0..12)
            .map(|n| {
                let (store, barrier) = (&store, &barrier);
                scope.spawn(move || {
                    barrier.wait();
                    let row = stored(&format!("xo_{n}"), None);
                    store.insert_charged(&row).unwrap().is_some()
                })
            })
            .collect();
        writers
            .into_iter()
            .map(|writer| writer.join().unwrap())
            .filter(|charged| *charged)
            .count()
    });
    assert_eq!(charged, 5);
    // The count outlives a restart.
    drop(store);
    let store = Store::open(&path).unwrap();
    assert!(store
        .insert_charged(&stored("xo_late", None))
        .unwrap()
        .is_none());
    assert_eq!(store.allowance_uses().unwrap().len(), 5);
    assert_eq!(store.count_for_test("SELECT COUNT(*) FROM outbound"), 5);
}

fn stored(id: &str, dispatch_id: Option<&str>) -> Row {
    Row {
        id: id.into(),
        engagement_id: "e1".into(),
        participant_id: "p1".into(),
        participant_name: "dots".into(),
        proposer: serde_json::to_string(&relay_console()).unwrap(),
        workspace_id: WS.into(),
        work_id: WORK.into(),
        payload: text("Stored"),
        state: State::AwaitingApproval,
        approval_request_id: None,
        request_id: None,
        note: None,
        created_at: 1,
        updated_at: 1,
        dispatch_id: dispatch_id.map(Into::into),
        approval_reason: None,
        card_body: None,
    }
}

#[tokio::test]
async fn a_retry_is_charged_once() {
    let env = env().await;
    let (engagement, _) = allowed(&env, Some(5)).await;
    let dispatch = uuid::Uuid::new_v4().to_string();
    let go = || ask_as(&env, &engagement, text("Again"), Some(dispatch.clone()));
    let (a, b) = tokio::join!(go(), go());
    let c = go().await;
    assert_eq!(a["outbound_id"], b["outbound_id"]);
    assert_eq!(a["outbound_id"], c["outbound_id"]);
    assert_eq!(c["state"], "sent", "{c}");
    assert_eq!(uses(&env), 1);
}

/// A stop right after the charge, or around the dispatch: the sweep finishes
/// that row, sends it once and charges nothing more.
#[tokio::test]
async fn recovery_sends_a_charged_row_once_and_charges_nothing_more() {
    for on_its_way in [false, true] {
        let env = env().await;
        let (engagement, _) = allowed(&env, Some(5)).await;
        let charged = Row {
            id: format!("xo_{}", uuid::Uuid::new_v4().simple()),
            engagement_id: engagement.id.clone(),
            participant_id: engagement.participant_id.clone(),
            created_at: time::OffsetDateTime::now_utc().unix_timestamp(),
            ..stored("", None)
        };
        let (_, fresh) = env
            .state
            .outbound
            .insert_charged(&charged)
            .unwrap()
            .unwrap();
        assert!(fresh);
        if on_its_way {
            mark_dispatching(&env, &charged.id);
        }
        let events = || async {
            env.state
                .collaboration
                .external_events(&super::super::endpoint(&engagement), 0, 50)
                .await
                .unwrap()
                .events
                .iter()
                .filter(|e| json!(e)["kind"] == "dispatched")
                .count()
        };
        let before = events().await;
        env.relay().process_approvals().await;
        env.relay().process_approvals().await;
        let after = env.state.outbound.get(&charged.id).unwrap().unwrap();
        assert_eq!(after.state, State::Sent, "on its way: {on_its_way}");
        assert_eq!(events().await, before + 1);
        assert_eq!(uses(&env), 1);
    }
}

/// The choice was recorded, then the process stopped with the first send on
/// its way: the recovery pass that confirms the send puts it in force.
#[tokio::test]
async fn the_choice_survives_a_stop_around_the_first_send() {
    let env = env().await;
    let (pid, _) = env.participant("dots");
    let engagement = env.engage(&pid, "local", WORK, InputLevel::Excerpts);
    let first = ask(&env, &engagement, text("First question")).await;
    let id = first["outbound_id"].as_str().unwrap();
    env.state.outbound.choose_allowance(id, 3, 1).unwrap();
    // Not in force before the send is confirmed.
    assert!(env.state.outbound.allowances().unwrap().is_empty());
    mark_dispatching(&env, id);
    env.relay().process_approvals().await;
    let allowance = env.state.outbound.allowances().unwrap()[&engagement.id];
    assert_eq!((allowance.granted, allowance.remaining), (3, 3));
}

#[tokio::test]
async fn revoke_and_expiry_end_it() {
    let env = env().await;
    let (engagement, _) = allowed(&env, Some(5)).await;
    let (status, _) = env
        .post(
            &format!("/api/external/engagements/{}/revoke", engagement.id),
            TOKEN,
            &json!({}),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    let after = env
        .relay()
        .propose(&agent(None), &engagement, "dots", text("After"), None)
        .await;
    assert!(after.is_err(), "{after:?}");
    let (_, listed) = env.get("/api/external/engagements", TOKEN).await;
    assert_eq!(
        listed["engagements"][0]["text_allowance"]["remaining"], 0,
        "{listed}"
    );
    // A new engagement on the same Work starts with none.
    let fresh = env.engage(
        &engagement.participant_id,
        "local",
        WORK,
        InputLevel::Excerpts,
    );
    let first = ask(&env, &fresh, text("After")).await;
    assert_eq!(first["state"], "awaiting_approval", "{first}");

    // A charged row whose engagement expired before it was sent.
    let soon = time::OffsetDateTime::now_utc().unix_timestamp() + 1;
    let short = env.engage_until(
        &engagement.participant_id,
        "local",
        "work-3",
        InputLevel::Excerpts,
        soon,
    );
    env.state
        .outbound
        .choose_allowance("xo_short", 5, 1)
        .unwrap();
    env.state.outbound.execute_for_test(&format!(
        "UPDATE text_allowance SET engagement_id = '{}' WHERE row_id = 'xo_short'",
        short.id
    ));
    let charged = Row {
        id: format!("xo_{}", uuid::Uuid::new_v4().simple()),
        engagement_id: short.id.clone(),
        participant_id: short.participant_id.clone(),
        work_id: "work-3".into(),
        created_at: soon,
        ..stored("", None)
    };
    env.state
        .outbound
        .insert_charged(&charged)
        .unwrap()
        .unwrap();
    tokio::time::sleep(Duration::from_millis(2100)).await;
    env.relay().process_approvals().await;
    let after = env.state.outbound.get(&charged.id).unwrap().unwrap();
    assert_eq!(after.state, State::Refused, "{after:?}");
}

#[tokio::test]
async fn the_owner_ends_it_and_the_engagement_stays_open() {
    let env = env().await;
    let (engagement, _) = allowed(&env, Some(5)).await;
    // One charged and not sent yet, one on its way: neither goes out.
    let mut held = Vec::new();
    for on_its_way in [false, true] {
        let charged = Row {
            id: format!("xo_{}", uuid::Uuid::new_v4().simple()),
            engagement_id: engagement.id.clone(),
            participant_id: engagement.participant_id.clone(),
            created_at: time::OffsetDateTime::now_utc().unix_timestamp(),
            ..stored("", None)
        };
        env.state
            .outbound
            .insert_charged(&charged)
            .unwrap()
            .unwrap();
        if on_its_way {
            mark_dispatching(&env, &charged.id);
        }
        held.push(charged.id);
    }
    let end = format!(
        "/api/external/engagements/{}/end-text-allowance",
        engagement.id
    );
    let device = device_token(&env).await;
    let (status, _) = env.post(&end, &device, &json!({})).await;
    assert!(!status.is_success(), "{status}");
    let (status, reply) = env.post(&end, TOKEN, &json!({})).await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    env.relay().process_approvals().await;
    for id in held {
        let row = env.state.outbound.get(&id).unwrap().unwrap();
        assert_eq!(row.state, State::Refused);
        assert_eq!(row.note.as_deref(), Some(ENDED_NOTE));
    }
    let next = ask(&env, &engagement, text("After")).await;
    assert_eq!(next["state"], "awaiting_approval", "{next}");
    // Nothing left to end.
    let (status, _) = env.post(&end, TOKEN, &json!({})).await;
    assert!(!status.is_success(), "{status}");
}

/// The allowance cannot be read, or its charge cannot be written: the owner
/// is asked, and nothing went out.
#[tokio::test]
async fn a_store_failure_asks_the_owner() {
    for damage in [
        "DROP TABLE text_allowance",
        "CREATE TRIGGER no_charge BEFORE UPDATE OF used ON text_allowance \
         BEGIN SELECT RAISE(ABORT, 'disk full'); END",
    ] {
        let env = env().await;
        let (engagement, _) = allowed(&env, Some(5)).await;
        env.state.outbound.execute_for_test(damage);
        let asked = ask(&env, &engagement, text("Second question")).await;
        assert_eq!(asked["state"], "awaiting_approval", "{damage}: {asked}");
        assert!(asked["approval_request_id"].is_string(), "{asked}");
        assert_eq!(row(&env, &asked).request_id, None);
    }
}

/// The choice itself cannot be recorded: the approved send waits, rather than
/// going out with the owner's choice lost.
#[tokio::test]
async fn an_unwritable_choice_holds_the_approved_send() {
    let env = env().await;
    let (pid, _) = env.participant("dots");
    let engagement = env.engage(&pid, "local", WORK, InputLevel::Excerpts);
    let first = ask(&env, &engagement, text("First question")).await;
    env.state.outbound.execute_for_test(
        "CREATE TRIGGER no_choice BEFORE INSERT ON text_allowance \
         BEGIN SELECT RAISE(ABORT, 'disk full'); END",
    );
    approve(&env, &first, Some(3)).await;
    assert_eq!(row(&env, &first).state, State::AwaitingApproval);
    env.state
        .outbound
        .execute_for_test("DROP TRIGGER no_choice");
    env.relay().process_approvals().await;
    assert_eq!(row(&env, &first).state, State::Sent);
    assert_eq!(
        env.state.outbound.allowances().unwrap()[&engagement.id].remaining,
        3
    );
}

#[tokio::test]
async fn a_paired_device_neither_sees_nor_sets_it() {
    let env = env().await;
    let (pid, _) = env.participant("dots");
    let engagement = env.engage(&pid, "local", WORK, InputLevel::Excerpts);
    let first = ask(&env, &engagement, text("First question")).await;
    let id = first["approval_request_id"].as_str().unwrap();
    let device = device_token(&env).await;
    let (_, queue) = env.get("/api/decisions", &device).await;
    assert!(!queue.to_string().contains("text_allowance"), "{queue}");
    // The refusal is the same for the card and for an id that is not one.
    let body = json!({"answer": "", "approval": "approved", "allow_text": 5});
    let mut replies = Vec::new();
    for id in [id, "req_unknown"] {
        replies.push(
            env.post(&format!("/api/decisions/requests/{id}"), &device, &body)
                .await,
        );
    }
    assert_eq!(replies[0].0, StatusCode::FORBIDDEN, "{replies:?}");
    assert_eq!(replies[0], replies[1]);
    env.relay().process_approvals().await;
    assert_eq!(row(&env, &first).state, State::AwaitingApproval);

    // A record claiming a device credential sends nothing and allows nothing,
    // whatever number it carries; nor does one attested for a device.
    let mut record = OperatorApproval {
        decision: ApprovalDecision::Approved,
        recorded_by: "phone".into(),
        credential: ApprovalCredential::PairedDevice,
        attested: None,
        allow_text: Some(5),
    };
    assert_eq!(super::super::chosen_allowance(&record), None);
    record.credential = ApprovalCredential::OperatorToken;
    assert_eq!(super::super::chosen_allowance(&record), Some(5));
    record.allow_text = Some(MAX_TEXT_ALLOWANCE + 1);
    assert_eq!(super::super::chosen_allowance(&record), None);
}

#[tokio::test]
async fn only_a_first_send_card_is_offered_and_takes_the_choice() {
    let env = env().await;
    let (pid, token) = env.participant("dots");
    let engagement = env.engage(&pid, "local", WORK, InputLevel::Excerpts);
    let offers = || async {
        let (status, queue) = env.get("/api/decisions", TOKEN).await;
        assert_eq!(status, StatusCode::OK);
        queue["hosts"][0]["queue"]["items"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|item| item.get("text_allowance").cloned())
            .collect::<Vec<_>>()
    };
    let first = ask(&env, &engagement, text("First question")).await;
    assert_eq!(
        offers().await,
        [json!({"preset": 10, "max": 25, "recipient": "dots"})]
    );
    let id = first["approval_request_id"].as_str().unwrap();
    let path = format!("/api/decisions/requests/{id}");
    for (body, expected) in [
        (
            json!({"answer": "", "approval": "approved", "allow_text": 0}),
            StatusCode::BAD_REQUEST,
        ),
        (
            json!({"answer": "", "approval": "approved", "allow_text": 26}),
            StatusCode::BAD_REQUEST,
        ),
        (
            json!({"answer": "no", "approval": "declined", "allow_text": 5}),
            StatusCode::BAD_REQUEST,
        ),
        (
            json!({"answer": "words", "allow_text": 5}),
            StatusCode::BAD_REQUEST,
        ),
    ] {
        let (status, reply) = env.post(&path, TOKEN, &body).await;
        assert_eq!(status, expected, "{body}: {reply}");
    }
    env.relay().process_approvals().await;
    assert_eq!(row(&env, &first).state, State::AwaitingApproval);
    approve(&env, &first, None).await;
    finish(&env, &token, &first).await;
    // A later card has no such choice.
    let later = ask(&env, &engagement, text("Second question")).await;
    assert_eq!(later["state"], "awaiting_approval");
    assert!(offers().await.is_empty());
    let (status, reply) = approve(&env, &later, Some(5)).await;
    assert_eq!(status, StatusCode::CONFLICT, "{reply}");
}

/// An installed host's store has no allowance tables: opening it adds them,
/// keeps every row and the schema version (a build before this one, which
/// drops the tables of any other version, still opens it).
#[test]
fn a_released_store_gains_the_tables_and_keeps_its_rows() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("outbound.sqlite3");
    {
        let store = Store::open(&path).unwrap();
        store.insert(&stored("xo_old", Some("d1"))).unwrap();
        store.approve_payload("e1", "hash", 1).unwrap();
        store.execute_for_test("DROP TABLE text_allowance");
    }
    for _ in 0..2 {
        let store = Store::open(&path).unwrap();
        assert!(store.get("xo_old").unwrap().is_some());
        assert!(store.payload_approved("e1", "hash").unwrap());
        assert!(store.allowances().unwrap().is_empty());
        assert_eq!(
            store.count_for_test("SELECT user_version FROM pragma_user_version"),
            4
        );
    }
}
