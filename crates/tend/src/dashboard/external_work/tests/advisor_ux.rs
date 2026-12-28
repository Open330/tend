//! What using an outside advisor feels like: one poll over every engagement,
//! an answer shown once, and an id to wait on while the owner decides.
use super::*;
use crate::collaboration::OutboundWait;
use std::collections::BTreeSet;

fn seqs(out: &Value) -> Vec<(String, u64)> {
    out["events"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| {
            let engagement = e["engagement"].as_str().unwrap().to_owned();
            (engagement, e["seq"].as_u64().unwrap())
        })
        .collect()
}

#[tokio::test]
#[allow(clippy::too_many_lines)] // one story: read all, page, come and go
async fn events_cover_every_open_engagement_once_and_only_the_callers() {
    let env = env().await;
    let (pid, token) = env.participant("dots");
    let (other_pid, _) = env.participant("muse");
    let one = env.engage(&pid, "local", WORK, InputLevel::Excerpts);
    let two = env.engage(&pid, "local", "work-2", InputLevel::Excerpts);
    let revoked = env.engage(&pid, "local", "work-3", InputLevel::Excerpts);
    let expired = env.engage(&pid, "local", "work-4", InputLevel::Excerpts);
    let foreign = env.engage(&other_pid, "local", "work-5", InputLevel::Excerpts);
    let mut requests = Vec::new();
    for engagement in [&one, &two, &revoked, &expired, &foreign] {
        requests.push(env.sent_assignment(&engagement.id).await);
    }
    env.external.revoke_engagement(&revoked.id).unwrap();
    env.external.expire_engagement(&expired.id, 7200);
    for (request, key) in [(&requests[0], "c1"), (&requests[1], "c2")] {
        let (out, is_error) = env
            .tool(&token, "ext_claim", json!({"id": request, "key": key}))
            .await;
        assert!(!is_error, "{out}");
    }

    let (all, is_error) = env.tool(&token, "ext_events", json!({})).await;
    assert!(!is_error, "{all}");
    let whole = seqs(&all);
    let named: BTreeSet<_> = whole.iter().map(|(id, _)| id.as_str()).collect();
    assert_eq!(named, BTreeSet::from([one.id.as_str(), two.id.as_str()]));
    let text = all.to_string();
    for hidden in [&revoked, &expired, &foreign] {
        assert!(!text.contains(&hidden.id), "{text}");
    }

    // One at a time: the same events, none skipped and none twice.
    let mut paged = Vec::new();
    let mut after = json!(0);
    loop {
        let (page, is_error) = env
            .tool(&token, "ext_events", json!({"after": after, "limit": 1}))
            .await;
        assert!(!is_error, "{page}");
        assert!(page["events"].as_array().unwrap().len() <= 1);
        after = page["cursor"].clone();
        if page["events"] == json!([]) {
            break;
        }
        paged.extend(seqs(&page));
        assert!(paged.len() <= whole.len(), "{paged:?}");
    }
    assert_eq!(paged, whole);

    // Another's engagement in a cursor reads nothing and is not returned.
    let mut forged = after.clone();
    forged[&foreign.id] = json!(0);
    forged[&revoked.id] = json!(0);
    forged["PRIVATE-NOTE"] = json!(7);
    let (out, is_error) = env
        .tool(&token, "ext_events", json!({"after": forged}))
        .await;
    assert!(!is_error, "{out}");
    assert_eq!(out["events"], json!([]));
    assert_eq!(out["cursor"], after);
    assert!(!out.to_string().contains("PRIVATE-NOTE"));

    // An engagement opened later starts at its first event.
    let late = env.engage(&pid, "local", "work-6", InputLevel::Excerpts);
    env.sent_assignment(&late.id).await;
    let (out, _) = env
        .tool(&token, "ext_events", json!({"after": after}))
        .await;
    assert_eq!(seqs(&out).first(), Some(&(late.id.clone(), 1)), "{out}");
    assert!(seqs(&out).iter().all(|(id, _)| *id == late.id));

    // Naming one still takes and gives a number.
    let (out, is_error) = env
        .tool(
            &token,
            "ext_events",
            json!({"engagement": one.id, "after": 1}),
        )
        .await;
    assert!(!is_error, "{out}");
    assert_eq!(out["engagement"], one.id.as_str());
    assert!(out["next_after"].is_u64());
    assert!(seqs(&out).iter().all(|(id, seq)| *id == one.id && *seq > 1));
    // A bare number cannot say which engagement it is a place in.
    let (error, is_error) = env.tool(&token, "ext_events", json!({"after": 1})).await;
    assert!(is_error);
    assert!(error["error"].as_str().unwrap().contains("`cursor`"));

    // Back to one open engagement: the same cursor goes on, and the answer
    // has the form it always had.
    env.external.revoke_engagement(&two.id).unwrap();
    env.external.revoke_engagement(&late.id).unwrap();
    let (out, is_error) = env
        .tool(&token, "ext_events", json!({"after": after}))
        .await;
    assert!(!is_error, "{out}");
    assert_eq!(out["events"], json!([]));
    assert_eq!(out["engagement"], one.id.as_str());
    assert!(out["next_after"].is_u64());
}

#[tokio::test]
async fn a_repeated_answer_reaches_the_requester_once() {
    let env = env().await;
    let (token, id, attempt) = claimed(&env).await;
    let mut call = text_example(&id, &attempt);
    call["summary"] = json!("The full answer.");
    call["evidence"] = json!([
        {"label": "answer", "text": "The full answer."},
        {"label": "aside", "text": "Something else."},
        {"label": "aside again", "text": "Something else."},
        {"label": "code", "text": "indented"},
        {"label": "code in a block", "text": "    indented\n"},
    ]);
    let (out, is_error) = env.tool(&token, "ext_submit", call).await;
    assert!(!is_error, "{out}");
    let request = env
        .state
        .collaboration
        .peek_for(&relay_console(), &id)
        .await
        .unwrap();
    let body = request.reply.unwrap().body;
    assert_eq!(body.matches("The full answer.").count(), 1, "{body}");
    assert_eq!(body.matches("Something else.").count(), 1, "{body}");
    // Only the same text exactly is left out: indentation can matter.
    assert!(body.contains("code]\nindented\n"), "{body}");
    assert!(body.contains("code in a block]\n    indented"), "{body}");
    // The numbers and labels a locator points at are all still there.
    for entry in ["0: answer]", "1: aside]", "2: aside again]"] {
        assert!(
            body.contains(&format!("[inline evidence {entry}")),
            "{body}"
        );
    }
}

/// The summary is compared as it was sent, like the evidence.
#[tokio::test]
async fn a_summary_is_the_same_as_evidence_only_when_exactly_so() {
    for (summary, text, once) in [
        ("abc\n", "abc\n", true),
        ("abc\n", "abc", false),
        ("abc", "abc\n", false),
        ("    abc", "abc", false),
        // The mailbox drops the summary's own indentation: the evidence
        // is what still shows it.
        ("    abc", "    abc", false),
        // A blank one is none at all.
        (" \n", "abc", false),
    ] {
        let env = env().await;
        let (token, id, attempt) = claimed(&env).await;
        let mut call = text_example(&id, &attempt);
        call["summary"] = json!(summary);
        call["evidence"] = json!([{"label": "answer", "text": text}]);
        if summary.trim().is_empty() {
            call["report"]["criteria"][0]["evidence"][0]["locator"] = json!("evidence:0");
        }
        let (out, is_error) = env.tool(&token, "ext_submit", call).await;
        assert!(!is_error, "{summary:?}: {out}");
        let request = env
            .state
            .collaboration
            .peek_for(&relay_console(), &id)
            .await
            .unwrap();
        let body = request.reply.unwrap().body;
        let same = body.contains("(the same text as the summary)");
        assert_eq!(same, once, "{summary:?} {text:?}: {body}");
        if summary.trim().is_empty() {
            assert!(body.starts_with("Result submitted.\n"), "{body}");
        } else {
            let shown = format!("{summary}\n\n[inline evidence 0: answer]\n");
            assert!(body.starts_with(shown.trim_start()), "{body}");
            assert!(once || body.ends_with(text.trim_end()), "{body}");
        }
    }
}

/// Whitespace around the summary does not make a retry another request, as
/// the contract says; anything else does, and the first submission stands.
#[tokio::test]
async fn a_retry_may_differ_in_whitespace_around_the_summary_only() {
    let env = env().await;
    let (token, id, attempt) = claimed(&env).await;
    let mut call = text_example(&id, &attempt);
    call["summary"] = json!("abc");
    call["evidence"] = json!([{"label": "answer", "text": "abc"}]);
    let shown = async || {
        let mailbox = &env.state.collaboration;
        let request = mailbox.peek_for(&relay_console(), &id).await.unwrap();
        request.reply.unwrap().body
    };
    let (first, is_error) = env.tool(&token, "ext_submit", call.clone()).await;
    assert!(!is_error, "{first}");
    let body = shown().await;
    assert!(body.ends_with("(the same text as the summary)"), "{body}");

    let mut padded = call.clone();
    padded["summary"] = json!("abc\n");
    let (again, is_error) = env.tool(&token, "ext_submit", padded).await;
    assert!(!is_error, "{again}");
    assert_eq!(again["replayed"], true);
    assert_eq!(shown().await, body);

    for (field, value) in [
        ("/summary", "a bc"),
        ("/evidence/0/text", "abc\n"),
        ("/evidence/0/label", "other"),
    ] {
        let mut other = call.clone();
        *other.pointer_mut(field).unwrap() = json!(value);
        let (refused, is_error) = env.tool(&token, "ext_submit", other).await;
        assert!(is_error, "{field}: {refused}");
        assert_eq!(refused["status"], 409, "{field}: {refused}");
        assert_eq!(shown().await, body, "{field}");
    }
}

/// The summary's limit does not count whitespace around it.
#[tokio::test]
async fn the_summary_limit_is_for_its_text() {
    let env = env().await;
    let (token, id, attempt) = claimed(&env).await;
    let full = "a".repeat(4096);
    let mut call = text_example(&id, &attempt);
    call["summary"] = json!(format!("{full}a"));
    let (refused, is_error) = env.tool(&token, "ext_submit", call.clone()).await;
    assert!(is_error, "{refused}");
    assert_eq!(refused["status"], 413, "{refused}");
    // The mailbox still limits all that would be stored, and takes nothing.
    call["summary"] = json!(format!("{full}{}", " ".repeat(20_000)));
    call["evidence"] = json!([{"label": "aside", "text": "b"}]);
    call["key"] = json!("submit-padded");
    let (refused, is_error) = env.tool(&token, "ext_submit", call.clone()).await;
    assert!(is_error, "{refused}");
    let mailbox = &env.state.collaboration;
    let request = mailbox.peek_for(&relay_console(), &id).await.unwrap();
    assert!(request.reply.is_none());

    call["summary"] = json!(format!("{full}\n"));
    call["evidence"] = json!([]);
    call["key"] = json!("submit-full");
    for replayed in [false, true] {
        let (out, is_error) = env.tool(&token, "ext_submit", call.clone()).await;
        assert!(!is_error, "{out}");
        assert_eq!(out["replayed"] == true, replayed, "{out}");
    }
    let request = mailbox.peek_for(&relay_console(), &id).await.unwrap();
    assert_eq!(request.reply.unwrap().body, full);
}

fn ask(objective: &str) -> ExternalProposal {
    ExternalProposal {
        from: agent(None),
        workspace_id: WS.into(),
        work_id: WORK.into(),
        kind: ExternalProposalKind::Assign {
            recipient: "dots".into(),
            request: Box::new(NewRequest {
                body: objective.into(),
                ..NewRequest::default()
            }),
        },
    }
}

#[tokio::test]
#[allow(clippy::too_many_lines)] // one id followed to each way it can end
async fn a_send_that_waits_for_the_owner_can_be_waited_on_to_its_answer() {
    const SOON: Duration = Duration::from_millis(20);
    let env = env().await;
    let (pid, token) = env.participant("dots");
    let engagement = env.engage(&pid, "local", WORK, InputLevel::Excerpts);
    // The hook alone: this test moves the relay itself.
    drop(super::super::start(&env.state));
    let mailbox = env.state.collaboration.clone();
    let relay = env.relay();
    let receipt_of = |wait: OutboundWait| match wait {
        OutboundWait::Receipt(receipt) => receipt,
        OutboundWait::Request(request) => panic!("not sent, but got {}", request.id),
    };

    let asked = relay.propose_from_agent(ask("First")).await.unwrap();
    let id = asked["outbound_id"].as_str().unwrap().to_owned();
    let card = asked["approval_request_id"].as_str().unwrap().to_owned();
    let still = mailbox.wait_for_outbound(&agent(None), &id, SOON).await;
    assert_eq!(receipt_of(still.unwrap())["state"], "awaiting_approval");
    // Nobody else's, and no hint that it exists.
    let mut stranger = agent(None);
    stranger.agent_session_id = "sess-other".into();
    let hidden = mailbox.wait_for_outbound(&stranger, &id, SOON).await;
    let unknown = mailbox
        .wait_for_outbound(&agent(None), "xo_PRIVATE-NOTE", SOON)
        .await
        .unwrap_err();
    assert_eq!(hidden.unwrap_err(), unknown);
    assert!(!unknown.contains("PRIVATE-NOTE"));
    // Waiting approves nothing.
    assert_eq!(
        env.state.outbound.get(&id).unwrap().unwrap().state,
        State::AwaitingApproval
    );

    env.decide(&card, ApprovalDecision::Declined).await;
    let declined = mailbox
        .wait_for_outbound(&agent(None), &id, Duration::from_secs(30))
        .await;
    assert_eq!(receipt_of(declined.unwrap())["state"], "declined");

    let asked = relay.propose_from_agent(ask("Second")).await.unwrap();
    let id = asked["outbound_id"].as_str().unwrap().to_owned();
    let card = asked["approval_request_id"].as_str().unwrap().to_owned();
    let waiter = tokio::spawn({
        let (mailbox, id) = (mailbox.clone(), id.clone());
        async move {
            mailbox
                .wait_for_outbound(&agent(None), &id, Duration::from_secs(60))
                .await
        }
    });
    tokio::time::sleep(SOON).await;
    env.decide(&card, ApprovalDecision::Approved).await;
    let row = env.state.outbound.get(&id).unwrap().unwrap();
    let request = row.request_id.unwrap();
    let (view, _) = env
        .tool(&token, "ext_get_assignment", json!({"id": request}))
        .await;
    let attempt = view["attempt"]["id"].as_str().unwrap().to_owned();
    env.tool(&token, "ext_claim", json!({"id": request, "key": "c"}))
        .await;
    assert!(!waiter.is_finished(), "sent is not answered");
    let (out, is_error) = env
        .tool(&token, "ext_submit", text_example(&request, &attempt))
        .await;
    assert!(!is_error, "{out}");
    let OutboundWait::Request(answered) = waiter.await.unwrap().unwrap() else {
        panic!("it was sent");
    };
    assert_eq!(answered.id, request);
    assert_eq!(answered.status, RequestStatus::Completed);
    assert_eq!(answered.reply.unwrap().body, "Your answer");

    // The engagement closed while the owner had not decided.
    let other = env.engage(&pid, "local", "work-2", InputLevel::Excerpts);
    let mut third = ask("Third");
    third.work_id = "work-2".into();
    let asked = relay.propose_from_agent(third).await.unwrap();
    assert_eq!(asked["state"], "awaiting_approval");
    env.external.revoke_engagement(&other.id).unwrap();
    env.decide(
        asked["approval_request_id"].as_str().unwrap(),
        ApprovalDecision::Approved,
    )
    .await;
    let ended = mailbox
        .wait_for_outbound(
            &agent(None),
            asked["outbound_id"].as_str().unwrap(),
            Duration::from_secs(30),
        )
        .await;
    let ended = receipt_of(ended.unwrap());
    assert_eq!(ended["state"], "refused");
    assert!(ended["message"]
        .as_str()
        .unwrap()
        .contains("nothing was sent"));
    drop(engagement);
}

/// A Korean answer within the `maxLength` a client checks is over the bytes
/// Tend stores. The tool says so before it is sent, the refusal says by how
/// much and what to do, and the shorter call goes with the same key.
#[tokio::test]
#[allow(clippy::too_many_lines)] // every text field of the three writes
async fn a_long_korean_text_is_refused_with_its_size_and_a_way_out() {
    let env = env().await;
    let (token, id, attempt) = claimed(&env).await;
    let (_, reply) = env.rpc(&token, "tools/list", json!({})).await;
    let tools = reply["result"]["tools"].as_array().unwrap();
    for (name, path, bytes) in [
        ("ext_submit", "summary", 4096),
        ("ext_submit", "evidence/items/properties/text", 4096),
        ("ext_update", "body", 8192),
        ("ext_message", "body", 8192),
    ] {
        let tool = tools.iter().find(|t| t["name"] == name).unwrap();
        let schema = tool.pointer(&format!("/inputSchema/properties/{path}"));
        assert_eq!(schema.unwrap()["maxLength"], bytes, "{name} {path}");
        let says = tool["description"].as_str().unwrap();
        assert!(says.contains(super::super::tools::IN_BYTES), "{says}");
    }

    let korean = |bytes: usize| "가".repeat(bytes / 3);
    let refused = |out: &Value, is_error: bool, characters: usize, way_out: &str| {
        assert!(is_error, "{out}");
        assert_eq!(out["status"], 413, "{out}");
        let says = out["error"].as_str().unwrap();
        for part in [
            format!("{} bytes ({characters} characters)", characters * 3),
            way_out.to_owned(),
        ] {
            assert!(says.contains(&part), "{says}");
        }
        assert!(!says.contains('가'), "{says}");
    };

    let engagement = env.external.engagements()[0].id.clone();
    let mut message = json!({"engagement": engagement, "key": "m1", "body": korean(8193)});
    let (out, is_error) = env.tool(&token, "ext_message", message.clone()).await;
    refused(&out, is_error, 2731, "several messages");
    message["body"] = json!(korean(8192));
    let (out, is_error) = env.tool(&token, "ext_message", message).await;
    assert!(!is_error, "{out}");

    let (read, _) = env
        .tool(&token, "ext_get_assignment", json!({"id": id}))
        .await;
    let mut update = json!({"id": id, "attempt": attempt, "key": "u1",
        "generation": read["generation"], "body": korean(8193)});
    let (out, is_error) = env.tool(&token, "ext_update", update.clone()).await;
    refused(&out, is_error, 2731, "several updates");
    update["body"] = json!(korean(8192));
    let (out, is_error) = env.tool(&token, "ext_update", update).await;
    assert!(!is_error, "{out}");

    let (read, _) = env
        .tool(&token, "ext_get_assignment", json!({"id": id}))
        .await;
    let mut call = text_example(&id, &attempt);
    call["generation"] = read["generation"].clone();
    call["summary"] = json!(korean(4098));
    let (out, is_error) = env.tool(&token, "ext_submit", call.clone()).await;
    refused(&out, is_error, 1366, "put the rest in `evidence`");
    call["summary"] = json!(korean(4096));
    call["evidence"] = json!([{"label": "rest", "text": korean(4098)}]);
    let (out, is_error) = env.tool(&token, "ext_submit", call.clone()).await;
    refused(&out, is_error, 1366, "more entries");
    // All of it at once: the full summary and the full evidence are stored.
    call["evidence"] = json!([
        {"label": "rest 1", "text": korean(4096)},
        {"label": "rest 2", "text": format!("나{}", korean(4093))},
    ]);
    let (out, is_error) = env.tool(&token, "ext_submit", call).await;
    assert!(!is_error, "{out}");
}

/// A mailbox configured with a lower cap is the one that counts: a write over
/// it is refused with that cap, and what fits is stored. An accepted call is
/// still answered as before, however the cap or the text's blanks changed.
#[tokio::test]
#[allow(clippy::too_many_lines)] // the three writes, then their replays
async fn a_lower_mailbox_cap_refuses_new_texts_and_never_a_replay() {
    const CAP: usize = 2048;
    let env = env_tuned(true, Some(CAP)).await;
    let (token, id, attempt) = claimed(&env).await;
    let engagement = env.external.engagements()[0].clone();
    let endpoint = Participant::external(&engagement.participant_id, &engagement.id);
    let label = crate::collaboration::external_message_label(endpoint.external.as_ref().unwrap());
    let update = json!({"id": id, "attempt": attempt, "generation": 0});
    let message = json!({"engagement": engagement.id});
    for (tool, mut call, room) in [
        ("ext_update", update, CAP),
        ("ext_message", message, CAP - label.len()),
    ] {
        call["key"] = json!("over");
        call["body"] = json!("a".repeat(room + 1));
        let (out, is_error) = env.tool(&token, tool, call.clone()).await;
        assert!(is_error, "{out}");
        assert_eq!(out["status"], 413, "{out}");
        let says = out["error"].as_str().unwrap();
        assert!(says.contains(&format!("at most {room} bytes")), "{says}");
        assert!(says.contains("with a new key"), "{says}");
        call["key"] = json!("fits");
        call["body"] = json!("a".repeat(room));
        let (out, is_error) = env.tool(&token, tool, call.clone()).await;
        assert!(!is_error, "{out}");
    }

    let (read, _) = env
        .tool(&token, "ext_get_assignment", json!({"id": id}))
        .await;
    let mut call = text_example(&id, &attempt);
    call["generation"] = read["generation"].clone();
    call["summary"] = json!("a".repeat(CAP));
    let (out, is_error) = env.tool(&token, "ext_submit", call.clone()).await;
    assert!(is_error, "{out}");
    assert_eq!(out["status"], 413, "{out}");
    let says = out["error"].as_str().unwrap();
    assert!(says.contains(&format!("at most {CAP} bytes")), "{says}");
    // The same text twice is stored once, and fits. With a blank after the
    // summary it would be stored twice, and would not: still a replay.
    let answer = "a".repeat(1200);
    call["key"] = json!("submit-fits");
    call["summary"] = json!(answer);
    call["evidence"] = json!([{"label": "again", "text": answer}]);
    let (out, is_error) = env.tool(&token, "ext_submit", call.clone()).await;
    assert!(!is_error, "{out}");
    call["summary"] = json!(format!("{answer} "));
    let (out, is_error) = env.tool(&token, "ext_submit", call).await;
    assert!(!is_error, "{out}");
    assert_eq!(out["replayed"], true, "{out}");
}

#[tokio::test]
async fn external_final_reply_returns_only_to_the_requesting_session_once() {
    use crate::collaboration::turn_offer::{TurnBoundaryEvent, REPLY_READY_OFFER};
    let env = env().await;
    let (pid, token) = env.participant("dots");
    let _engagement = env.engage(&pid, "local", WORK, InputLevel::Excerpts);
    let mailbox = &env.state.collaboration;
    mailbox.set_hook_transport(true);
    mailbox.set_turn_continuation(true);
    let proposal = env.relay().propose_from_agent(ask("Review")).await.unwrap();
    env.decide(
        proposal["approval_request_id"].as_str().unwrap(),
        ApprovalDecision::Approved,
    )
    .await;
    let row = env
        .state
        .outbound
        .get(proposal["outbound_id"].as_str().unwrap())
        .unwrap()
        .unwrap();
    let id = row.request_id.unwrap();
    let (view, _) = env
        .tool(&token, "ext_get_assignment", json!({"id": id}))
        .await;
    let attempt = view["attempt"]["id"].as_str().unwrap();
    let (out, error) = env
        .tool(&token, "ext_claim", json!({"id": id, "key":"claim"}))
        .await;
    assert!(!error, "{out}");
    for _ in 0..2 {
        let (out, error) = env
            .tool(&token, "ext_submit", text_example(&id, attempt))
            .await;
        assert!(!error, "{out}");
    }

    // A replacement session in the same pane must not receive this handoff.
    let sender = agent(None);
    let mut replacement = sender.clone();
    replacement.agent_session_id = "other-session".into();
    let caps = [REPLY_READY_OFFER.to_owned()];
    let offers = |caller| {
        mailbox.offer_turn_boundary_with(caller, TurnBoundaryEvent::Stop, None, None, &caps)
    };
    assert!(offers(&replacement).await.unwrap().is_empty());
    let delivered = offers(&sender).await.unwrap();
    assert_eq!(delivered.len(), 1);
    assert_eq!(delivered[0]["request_id"], id);
    assert_eq!(delivered[0]["offer"], REPLY_READY_OFFER);
    assert_eq!(delivered[0]["external"], true);
    assert!(!delivered[0].to_string().contains("Your answer"));
    assert!(offers(&sender).await.unwrap().is_empty());
    assert!(mailbox
        .reserve_reply_wakes(&sender)
        .await
        .unwrap()
        .is_none());
    let read = mailbox
        .wait_for_terminal(&sender, &id, Duration::ZERO)
        .await
        .unwrap();
    assert_eq!(read.reply.unwrap().body, "Your answer");
    assert!(!mailbox
        .peek_for(&sender, &id)
        .await
        .unwrap()
        .reply_wake_owed());
}
