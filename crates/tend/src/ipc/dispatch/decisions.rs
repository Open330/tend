//! Review items and the decision queue.

#![allow(clippy::wildcard_imports)] // the arms name the IPC module's items as `dispatch.rs` does

use super::*;

/// What leaving a queue out costs on the wire: the token and the flag that
/// replace it.
fn unchanged_extras(token: &str) -> usize {
    const TOKEN_KEY: &str = r#","decision_queue_token":""#;
    const UNCHANGED: &str = r#"","decision_queue_unchanged":true"#;
    TOKEN_KEY.len() + token.len() + UNCHANGED.len()
}

/// A conditional `decision_queue` read (`if_unchanged`): stamp the validator
/// of the queue this read just served, and leave the queue out only when it
/// is exactly the one the caller holds. Nothing is cached: the queue was read
/// fresh, under the caller's own scope. A plain read is left as it was.
///
/// A queue no bigger than the token and flag that would replace it (an
/// empty one, say) is sent plain, with no extras: a conditional reply could
/// only grow the line. Callers already accept a full reply to a conditional
/// read (older daemons send one) and recompute the token from it.
///
/// The second value is the outcome for the audit ledger: whether the queue
/// still matched the caller's validator, even when it was sent plain. `None`
/// for an unconditional or failed read.
fn conditional_queue(
    mut response: Response,
    if_unchanged: Option<&str>,
) -> (Response, Option<bool>) {
    let Some(if_unchanged) = if_unchanged else {
        return (response, None);
    };
    let Some(queue) = response.decision_queue.as_deref() else {
        return (response, None);
    };
    let Some((queue_len, token)) = crate::decision_queue::sized_queue_token(queue) else {
        return (response, None);
    };
    let unchanged = token == if_unchanged;
    if r#","decision_queue":"#.len() + queue_len <= unchanged_extras(&token) {
        return (response, Some(unchanged));
    }
    if unchanged {
        response.decision_queue = None;
        response.decision_queue_unchanged = true;
    }
    response.decision_queue_token = Some(token);
    (response, Some(unchanged))
}

/// The ledger entry an operator's decision call leaves: a read of every
/// room's human requests is recorded as `decision_queue`/`decision_history`
/// with the widened-listing shape (and coalesced by the ledger while it
/// repeats); closing tend's own items in the operator's queue is its own
/// operation.
fn decision_audit(body: &RequestBody) -> Option<CollaborationAuditContext> {
    match body {
        RequestBody::DecisionQueue { origin, limit, .. }
        | RequestBody::DecisionHistory { origin, limit, .. } => origin
            .as_ref()
            .filter(|origin| origin.console)
            .map(|origin| {
                let operation = if matches!(body, RequestBody::DecisionQueue { .. }) {
                    CollaborationAuditOperation::DecisionQueue
                } else {
                    CollaborationAuditOperation::DecisionHistory
                };
                let mut context = CollaborationAuditContext::new(operation, origin.clone());
                context.scope = Some(MailboxScope::All);
                context.read_view = Some(collaboration::CollaborationReadView::Full);
                context.query_limit = Some(*limit);
                // Audit-only, caller-declared: never `via_fleet`.
                context.decision_relay =
                    matches!(body, RequestBody::DecisionQueue { relay: true, .. });
                // The console's filter is served as asked, so this is also
                // the view the reply (and its validator) describes.
                if let RequestBody::DecisionQueue { external, .. } = body {
                    context.decision_filter = Some(*external);
                }
                context
            }),
        RequestBody::DecisionKeep {
            origin,
            request_id,
            via_fleet,
            ..
        } => origin
            .as_ref()
            .filter(|origin| origin.console)
            .map(|origin| {
                let mut context = CollaborationAuditContext::new(
                    CollaborationAuditOperation::DecisionKeep,
                    origin.clone(),
                );
                context.request_id = Some(request_id.clone());
                context.via_fleet.clone_from(via_fleet);
                context
            }),
        RequestBody::DecisionSeen {
            origin,
            request_id,
            via_fleet,
            ..
        } => origin
            .as_ref()
            .filter(|origin| origin.console)
            .map(|origin| {
                let mut context = CollaborationAuditContext::new(
                    CollaborationAuditOperation::DecisionSeen,
                    origin.clone(),
                );
                context.request_id = Some(request_id.clone());
                context.via_fleet.clone_from(via_fleet);
                context
            }),
        RequestBody::DecisionCloseUnanswerable {
            origin, via_fleet, ..
        } => origin
            .as_ref()
            .filter(|origin| origin.console)
            .map(|origin| {
                let mut context = CollaborationAuditContext::new(
                    CollaborationAuditOperation::DecisionCloseUnanswerable,
                    origin.clone(),
                );
                context.scope = Some(MailboxScope::All);
                context.via_fleet.clone_from(via_fleet);
                context
            }),
        RequestBody::DecisionDecline {
            origin, request_id, ..
        } => origin
            .as_ref()
            .filter(|origin| origin.console)
            .map(|origin| {
                let mut context = CollaborationAuditContext::new(
                    CollaborationAuditOperation::DecisionDecline,
                    origin.clone(),
                );
                context.request_id = Some(request_id.clone());
                context
            }),
        RequestBody::SystemAskCleanup {
            apply: true,
            origin,
        } => origin
            .as_ref()
            .filter(|origin| origin.console)
            .map(|origin| {
                let mut context = CollaborationAuditContext::new(
                    CollaborationAuditOperation::SystemAskCleanup,
                    origin.clone(),
                );
                context.scope = Some(MailboxScope::All);
                context
            }),
        _ => None,
    }
}

/// `decision_queues`: each read answered and audited as the operator
/// console's own relay-tagged `decision_queue`, all over one snapshot of the
/// waiting agents. A refused batch reads nothing and leaves no entry.
pub(super) async fn queues(
    ctx: &ServerCtx,
    conn: &mut Conn,
    turn: &mut Turn,
    origin: Option<CollaborationOrigin>,
    reads: Vec<crate::fleet::DecisionQueueBatchRead>,
) -> Response {
    use crate::collaboration::ExternalCards;
    turn.kind = "decision_queues";
    let Some(origin) = origin.filter(|origin| origin.console) else {
        return Response::err(collaboration::CollaborationError::ScopeDenied.to_string());
    };
    let first = reads.first().map_or("", |read| read.request_id.as_str());
    if let Err(error) = crate::fleet::validate_decision_batch(first, &reads) {
        return Response::err(error);
    }
    let mut response = Response::ok();
    let mut results = Vec::with_capacity(reads.len());
    // Distinct filters: at least one of them reads the waiting agents.
    let agents = ctx.store.decision_agents().await;
    let has = |filter| reads.iter().any(|read| read.external == filter);
    let mut pair = if has(ExternalCards::Hide) && has(ExternalCards::Ordinary) {
        Box::pin(crate::decision_queue::relay_pages(
            &ctx.reviews,
            &ctx.collaboration,
            &agents,
            reads[0].limit,
        ))
        .await
    } else {
        crate::decision_queue::QueueViews::default()
    };
    let mut ordinary = pair.device.is_some().then_some(pair.owner);
    for read in reads {
        let shared = match read.external {
            ExternalCards::Hide => pair.device.take(),
            ExternalCards::Ordinary => ordinary.take(),
            _ => None,
        };
        #[cfg_attr(not(feature = "dashboard"), allow(unused_mut))]
        let mut queue = match shared {
            Some(page) => page,
            None => {
                Box::pin(crate::decision_queue::read_pending_for(
                    &ctx.reviews,
                    &ctx.collaboration,
                    &agents,
                    read.limit,
                    true,
                    read.external,
                ))
                .await
            }
        };
        #[cfg(feature = "dashboard")]
        if let Some(state) = &ctx.home_state {
            Box::pin(crate::dashboard::turn_people::enrich(
                state, &mut queue, None,
            ))
            .await;
        }
        let held = read.if_unchanged.as_deref();
        let result = Box::new(FleetCommandResult::decision_queue_since(queue, held));
        // As for a single read: no outcome without a validator on both sides.
        let unchanged = (held.is_some() && result.decision_queue_token.is_some())
            .then_some(result.decision_queue_unchanged);
        audit_batch_read(conn, turn, &origin, &read, unchanged, &response);
        results.push(crate::fleet::DecisionQueueBatchResult {
            request_id: read.request_id,
            external: read.external,
            result: Ok(result),
        });
    }
    response.decision_queues = Some(results);
    response
}

/// Add one batch read's entry, from the single read's own context so the
/// ledger reads (and coalesces) the two alike. Not async: its large
/// temporaries stay out of the frame that polls the reads.
fn audit_batch_read(
    conn: &Conn,
    turn: &mut Turn,
    origin: &CollaborationOrigin,
    read: &crate::fleet::DecisionQueueBatchRead,
    unchanged: Option<bool>,
    response: &Response,
) {
    let context = decision_audit(&RequestBody::DecisionQueue {
        limit: read.limit,
        origin: Some(origin.clone()),
        external: read.external,
        if_unchanged: None,
        relay: true,
    });
    turn.batch_audit.extend(context.map(|context| {
        let mut entry = collaboration_audit_entry(&conn.collaboration_actor, context, response);
        entry.conditional_unchanged = unchanged;
        entry
    }));
}

/// Turn a batch reply whose encoded line is over the IPC cap into the split
/// signal. Whether it did.
pub(super) fn split_oversized(response: &mut Response, line_bytes: usize) -> bool {
    if response.decision_queues.is_none() || line_bytes <= MAX_IPC_LINE_BYTES {
        return false;
    }
    response.decision_queues = None;
    response.decision_queues_split = true;
    true
}

/// What one batch cost on the wire, to be shared among its entries.
pub(super) struct BatchCost {
    pub(super) response: usize,
    pub(super) request: usize,
    pub(super) started: Instant,
    /// The reply went out in the current protocol, so its parts are measured.
    pub(super) current: bool,
}

/// Share a batch's cost among its entries so that each counter adds up to
/// what the one request cost. A read's response bytes are its own result's,
/// the first read's also the envelope around them; request bytes and elapsed
/// time, which no read owns, are shared evenly.
pub(super) fn share_batch_cost(
    entries: &mut [crate::collaboration_audit::CollaborationAuditEntry],
    response: &Response,
    cost: &BatchCost,
) {
    let results = response.decision_queues.as_deref().unwrap_or_default();
    let sizes: Vec<usize> = results.iter().map(json_len).collect();
    let shares = response_shares(cost.response, &sizes);
    let elapsed = usize::try_from(cost.started.elapsed().as_micros()).unwrap_or(usize::MAX);
    let count = entries.len();
    for (index, (entry, bytes)) in entries.iter_mut().zip(shares).enumerate() {
        let even = |total: usize| total / count + if index == 0 { total % count } else { 0 };
        entry.response_bytes = Some(bytes);
        entry.request_bytes = Some(even(cost.request));
        entry.elapsed_us = Some(u64::try_from(even(elapsed)).unwrap_or(u64::MAX));
        if cost.current {
            // As `response_cost::measure` has it for any queue read: a queue
            // carries no mailbox request bodies, so every byte is extra.
            entry.response_body_bytes = Some(0);
            entry.response_body_json_bytes = Some(0);
            entry.response_unique_body_bytes = Some(0);
            entry.response_duplicate_body_bytes = Some(0);
            entry.response_extra_unique_bytes = Some(bytes);
            entry.response_extra_bytes = Some(bytes);
            entry.response_structure_bytes = Some(bytes);
            entry.response_escape_bytes = Some(0);
        }
    }
}

/// `total` split by `sizes`, the first also taking what they leave. Always
/// adds up to `total`, even when an older protocol's line is shorter than
/// the sizes measured here.
fn response_shares(total: usize, sizes: &[usize]) -> Vec<usize> {
    let mut left = total;
    let mut shares = sizes.to_vec();
    for share in shares.iter_mut().skip(1) {
        *share = (*share).min(left);
        left -= *share;
    }
    if let Some(first) = shares.first_mut() {
        *first = left;
    }
    shares
}

/// A value's JSON size, without keeping the JSON.
fn json_len<T: Serialize>(value: &T) -> usize {
    struct Count(usize);
    impl std::io::Write for Count {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0 += bytes.len();
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let mut count = Count(0);
    serde_json::to_writer(&mut count, value).map_or(0, |()| count.0)
}

// Keep Older out of the shared decisions dispatch frame. Its two reply
// payloads stay boxed in Response so their size does not tax other requests.
pub(super) async fn older(
    ctx: &ServerCtx,
    conn: &mut Conn,
    turn: &mut Turn,
    body: RequestBody,
) -> Result<Flow, RuntimeError> {
    let response = match body {
        #[cfg(feature = "dashboard")]
        RequestBody::HomeOlder { request, surface } => {
            turn.kind = "home_older";
            if let Some(error) = refuse_agent_caller(ctx, conn, OwnerAction::HomeOlder).await {
                return Ok(Flow::Respond(Response::err(error)));
            }
            if !matches!(surface.as_str(), "mac" | "cli") {
                return Ok(Flow::Respond(Response::err("invalid Bulk Older surface")));
            }
            match &ctx.home_state {
                Some(state) => match Box::pin(crate::dashboard::older::run(
                    state,
                    &crate::dashboard::older::Operator {
                        profile: "owner",
                        decide_only: false,
                        actor: "owner",
                        credential: "local_socket",
                        surface: &surface,
                    },
                    request,
                ))
                .await
                {
                    Ok(outcome) => Response {
                        home_older: Some(Box::new(outcome)),
                        ..Response::ok()
                    },
                    Err(error) => Response::err(error),
                },
                None => Response::err("Home is not available"),
            }
        }
        #[cfg(feature = "dashboard")]
        RequestBody::HomeOutside { request } => {
            turn.kind = "home_outside";
            if let Some(error) = refuse_agent_caller(ctx, conn, OwnerAction::HomeOutside).await {
                return Ok(Flow::Respond(Response::err(error)));
            }
            match &ctx.home_state {
                Some(state) => match Box::pin(crate::dashboard::outside::set(
                    state, "owner", false, false, request, None,
                ))
                .await
                {
                    Ok(()) => Response::ok(),
                    Err(error) => Response::err(error),
                },
                None => Response::err("Home is not available"),
            }
        }
        RequestBody::DecisionOutside { action } => {
            turn.kind = "decision_outside";
            if let Some(error) = refuse_agent_caller(ctx, conn, OwnerAction::DecisionOutside).await
            {
                return Ok(Flow::Respond(Response::err(error)));
            }
            if let Err(error) = action.verify_node(crate::worktree_change::local_node().as_deref())
            {
                return Ok(Flow::Respond(Response::err(error)));
            }
            match ctx
                .collaboration
                .set_waiting_outside(&action.id, action.generation, action.waiting)
                .await
            {
                Ok(()) => Response::ok(),
                Err(error) => Response::err(error.to_string()),
            }
        }
        RequestBody::DecisionOlder { action } => {
            turn.kind = "decision_older";
            if let Some(error) = refuse_agent_caller(ctx, conn, OwnerAction::DecisionOlder).await {
                return Ok(Flow::Respond(Response::err(error)));
            }
            if let Err(error) =
                action.verify_fleet_node(crate::worktree_change::local_node().as_deref())
            {
                return Ok(Flow::Respond(Response::err(error)));
            }
            match Box::pin(collaboration::older::on_host(
                &ctx.collaboration,
                &ctx.store,
                &ctx.reviews,
                action,
            ))
            .await
            {
                Ok(receipts) => Response {
                    decision_older: Some(receipts.into_boxed_slice()),
                    ..Response::ok()
                },
                Err(error) => Response::err(error),
            }
        }
        other => unreachable!("dispatch routed {other:?} to Older"),
    };
    Ok(Flow::Respond(response))
}

#[allow(clippy::too_many_lines)] // one arm per decision request; each delegates
pub(super) async fn handle(
    ctx: &ServerCtx,
    conn: &mut Conn,
    turn: &mut Turn,
    body: RequestBody,
) -> Result<Flow, RuntimeError> {
    // Seen: only the person, like Keep or Close on another host. Every
    // caller is checked, a Fleet relay's too (its `via_fleet` is only an
    // audit claim): a relay or this tendd's own Fleet runtime is not an
    // agent, an agent's pane or a process under one is.
    if matches!(body, RequestBody::DecisionSeen { .. }) {
        if let Some(refused) =
            Box::pin(refuse_agent_caller(ctx, conn, OwnerAction::DecisionSeen)).await
        {
            turn.kind = "decision_seen";
            return Ok(Flow::Respond(Response::err(refused)));
        }
    }
    // Decline: only the person, as on the dashboard. An agent that could
    // decline would answer every other agent's question for them.
    if matches!(body, RequestBody::DecisionDecline { .. }) {
        if let Some(refused) =
            Box::pin(refuse_agent_caller(ctx, conn, OwnerAction::DecisionDecline)).await
        {
            turn.kind = "decision_decline";
            return Ok(Flow::Respond(Response::err(refused)));
        }
    }
    let store = &ctx.store;
    let collaboration = &ctx.collaboration;
    let reviews = &ctx.reviews;
    let collaboration_actor = &mut conn.collaboration_actor;
    let kind = &mut turn.kind;
    let pending_audit = &mut turn.pending_audit;
    let response = match body {
        #[cfg(feature = "dashboard")]
        RequestBody::HomeTriage { request } => {
            *kind = "home_triage";
            if let Some(error) = refuse_agent_caller(ctx, conn, OwnerAction::HomeTriage).await {
                return Ok(Flow::Respond(Response::err(error)));
            }
            match &ctx.home_state {
                Some(state) => match Box::pin(crate::dashboard::outside::batch(
                    state, "owner", false, false, request,
                ))
                .await
                {
                    Ok(receipts) => Response {
                        home_triage: Some(receipts.into_boxed_slice()),
                        ..Response::ok()
                    },
                    Err(error) => Response::err(error),
                },
                None => Response::err("Home is not available"),
            }
        }
        #[cfg(feature = "dashboard")]
        RequestBody::HomeDismissSeen { request } => {
            *kind = "home_dismiss_seen";
            if let Some(error) = refuse_agent_caller(ctx, conn, OwnerAction::HomeDismissSeen).await
            {
                return Ok(Flow::Respond(Response::err(error)));
            }
            match &ctx.home_state {
                Some(state) => match Box::pin(crate::dashboard::dismiss_seen::run(
                    state, "owner", false, false, request,
                ))
                .await
                {
                    Ok(outcome) => Response {
                        home_dismiss_seen: Some(Box::new(outcome)),
                        ..Response::ok()
                    },
                    Err(error) => Response::err(error),
                },
                None => Response::err("Home is not available"),
            }
        }
        #[cfg(feature = "dashboard")]
        RequestBody::HomeWhy { hosts } => {
            *kind = "home_why";
            match &ctx.home_state {
                Some(state) => {
                    match Box::pin(crate::dashboard::older::why(state, hosts.as_deref())).await {
                        Ok(report) => Response {
                            home_turn: Some(report),
                            ..Response::ok()
                        },
                        Err(error) => Response::err(error),
                    }
                }
                None => Response::err("Home is not available"),
            }
        }
        #[cfg(feature = "dashboard")]
        RequestBody::HomeTurn { details } => {
            *kind = "home_turn";
            if details {
                if let Some(error) =
                    refuse_agent_caller(ctx, conn, OwnerAction::HomeTurnDetails).await
                {
                    return Ok(Flow::Respond(Response::err(error)));
                }
            }
            match &ctx.home_state {
                Some(state) => {
                    let board =
                        crate::dashboard::home::scoped_board(state, 100, "owner", false, None)
                            .await;
                    let mut response = Response::ok();
                    response.home_turn = Some(crate::home_board::turn_summary(&board, details));
                    response
                }
                None => Response::err("Home is not available"),
            }
        }
        #[cfg(feature = "dashboard")]
        RequestBody::HomeLater { request } => {
            *kind = "home_later";
            if let Some(error) = refuse_agent_caller(ctx, conn, OwnerAction::HomeLater).await {
                return Ok(Flow::Respond(Response::err(error)));
            }
            match &ctx.home_state {
                Some(state) => {
                    match crate::dashboard::home::set_later(state, "owner", request, false, false)
                        .await
                    {
                        Ok(()) => Response::ok(),
                        Err(error) => Response::err(error),
                    }
                }
                None => Response::err("Home is not available"),
            }
        }

        RequestBody::ReviewSubmissionCheck { check, device } => {
            *kind = "review_submission_check";
            match Box::pin(check.read_for(reviews, device)).await {
                Ok(mut receipt) => {
                    if device {
                        crate::collaboration::redact::redact_value(&mut receipt);
                    }
                    let mut response = Response::ok();
                    response.review_submission_check = Some(Box::new(receipt));
                    response
                }
                Err(error) => Response::err(error),
            }
        }
        RequestBody::StartRecovery { recovery, target } => {
            *kind = "start_recovery";
            if let Some(error) =
                Box::pin(refuse_agent_caller(ctx, conn, OwnerAction::StartRecovery)).await
            {
                return Ok(Flow::Respond(Response::err(error)));
            }
            if crate::worktree_change::local_node().as_deref() != Some(target.as_str()) {
                return Ok(Flow::Respond(Response::err(
                    "start recovery target is not this daemon",
                )));
            }
            match Box::pin(ctx.collaboration.recover_start(recovery)).await {
                Ok(request) => Response::with_collaboration_request(request),
                Err(error) => Response::err(error.to_string()),
            }
        }
        RequestBody::StartFailed { report } => {
            *kind = "start_failed";
            // The item's Retry replays the start it carries: only the
            // person's own tools (the CLI, the app, the dashboard) file it.
            if let Some(error) = refuse_agent_caller(ctx, conn, OwnerAction::StartFailed).await {
                return Ok(Flow::Respond(Response::err(error)));
            }
            match ctx.collaboration.report_start_failure(*report).await {
                Ok(_) => Response::ok(),
                Err(error) => Response::err(error.to_string()),
            }
        }
        RequestBody::StartSettled { identity, attempt } => {
            *kind = "start_settled";
            match ctx.collaboration.settle_start(&identity, attempt).await {
                Ok(_) => Response::ok(),
                Err(error) => Response::err(error.to_string()),
            }
        }
        // Every way a result enters the store: an agent's result on a Work
        // with declared checks is verified by tend first, and a failure
        // keeps it from the person.
        RequestBody::ReviewCreate { mut review } => {
            let caller_is_agent = caller_is_agent(ctx, conn).await;
            *kind = "review_create";
            let binding = Box::pin(bind_to_launch_work(ctx, &mut review)).await;
            match Box::pin(verify_result(ctx, &mut review, caller_is_agent)).await {
                Ok(verification) => {
                    match reviews
                        .create_superseding(
                            *review,
                            verification,
                            binding,
                            crate::turn_result::KEY_PREFIX,
                            crate::turn_result::OWN_RESULT_NOTE.into(),
                        )
                        .await
                    {
                        Ok(item) => Response::with_review_item(item),
                        Err(error) => Response::err(error.to_string()),
                    }
                }
                Err(refusal) => Response::err(refusal),
            }
        }
        RequestBody::ReviewRecord {
            mut review,
            disposition,
            note,
        } => {
            // Normally the person recording what they decided; from an
            // agent's pane it is a result like any other.
            let caller_is_agent = caller_is_agent(ctx, conn).await;
            // A decided record keeps no verification: the person decided.
            match Box::pin(verify_result(ctx, &mut review, caller_is_agent)).await {
                Ok(_) => {
                    let (name, response) = Box::pin(review_response(
                        reviews,
                        RequestBody::ReviewRecord {
                            review,
                            disposition,
                            note,
                        },
                    ))
                    .await;
                    *kind = name;
                    response
                }
                Err(refusal) => {
                    *kind = "review_record";
                    Response::err(refusal)
                }
            }
        }
        RequestBody::ReviewEvidenceDiff { review_id, host } => {
            *kind = "review_evidence_diff";
            Box::pin(review_evidence_diff(ctx, conn, review_id, host.as_deref())).await
        }
        RequestBody::ReviewDispose {
            id,
            disposition,
            by,
            note,
        } => {
            *kind = "review_dispose";
            Box::pin(review_dispose(ctx, conn, id, disposition, by, note, None)).await
        }
        RequestBody::ReviewDisposeSubmitted {
            id,
            disposition,
            by,
            note,
            generation,
            submission,
        } => {
            *kind = "review_dispose_submitted";
            Box::pin(review_dispose(
                ctx,
                conn,
                id,
                disposition,
                by,
                note,
                Some((generation, submission)),
            ))
            .await
        }
        body @ (RequestBody::ReviewGet { .. }
        | RequestBody::ReviewList { .. }
        | RequestBody::ReviewSummary) => {
            // One boxed arm keeps this dispatch frame from growing.
            let (name, response) = Box::pin(review_response(reviews, body)).await;
            *kind = name;
            response
        }
        body @ (RequestBody::DecisionQueue { .. }
        | RequestBody::DecisionHistory { .. }
        | RequestBody::SystemAskCleanup { .. }
        | RequestBody::DecisionKeep { .. }
        | RequestBody::DecisionSeen { .. }
        | RequestBody::DecisionCloseUnanswerable { .. }
        | RequestBody::DecisionDecline { .. }) => {
            let audit = decision_audit(&body);
            let if_unchanged = match &body {
                RequestBody::DecisionQueue { if_unchanged, .. } => if_unchanged.clone(),
                _ => None,
            };
            let (name, response) = Box::pin(super::review::decision_response(
                reviews,
                collaboration,
                store,
                body,
            ))
            .await;
            *kind = name;
            #[cfg(feature = "dashboard")]
            let response = {
                let mut response = response;
                if let (Some(state), Some(queue), Some(_)) =
                    (&ctx.home_state, response.decision_queue.as_mut(), &audit)
                {
                    crate::dashboard::turn_people::enrich(state, queue, None).await;
                }
                response
            };
            if let Some(context) = audit {
                *pending_audit = Some(collaboration_audit_entry(
                    collaboration_actor,
                    context,
                    &response,
                ));
            }
            // After the audit entry, which describes the full read; only the
            // conditional outcome is added to it.
            let (response, unchanged) = conditional_queue(response, if_unchanged.as_deref());
            if let Some(entry) = pending_audit.as_mut() {
                entry.conditional_unchanged = unchanged;
            }
            response
        }
        body @ (RequestBody::DecisionKeepOnHost { .. }
        | RequestBody::DecisionSeenOnHost { .. }
        | RequestBody::DecisionCloseOnHost { .. }) => {
            return Ok(Flow::Respond(
                Box::pin(on_host(ctx, conn, turn, body)).await,
            ));
        }
        other => unreachable!("dispatch routed {other:?} to decisions"),
    };
    Ok(Flow::Respond(response))
}

/// `review_dispose`. A person accepting a Work's newest result closes the
/// Work with it (`work_accept_done_v1`). A request from an agent's pane that
/// declares the person is refused.
async fn review_dispose(
    ctx: &ServerCtx,
    conn: &mut Conn,
    id: String,
    disposition: crate::review::ReviewAction,
    by: crate::review::ReviewActor,
    note: Option<String>,
    submitted: Option<(Option<u64>, crate::decision::Submission)>,
) -> Response {
    // An agent's pane cannot decide as the person: refused before anything
    // is stored, so its claim can neither close the task nor stand in for
    // the person's own Accept later.
    if by.kind == crate::review::ActorKind::User && caller_is_agent(ctx, conn).await {
        return Response::err(
            "invalid review request: an agent cannot record the person's decision",
        );
    }
    let may_close = disposition.kind() == crate::review::DispositionKind::Accepted
        && by.kind == crate::review::ActorKind::User;
    // A person's Accept of a turn result its agent moved past is refused, in
    // step with the agent's prompts (`turn_result::accept_fenced`).
    let open_item = if may_close {
        ctx.reviews
            .get(id.clone())
            .await
            .ok()
            .filter(crate::review::ReviewItem::is_open)
    } else {
        None
    };
    let record = async {
        match submitted {
            // The keyed path (`decision_submission_v1`), under the same rules.
            Some((generation, submission)) => {
                ctx.reviews
                    .dispose_submitted(id, disposition, by, note, generation, submission, may_close)
                    .await
            }
            None => {
                ctx.reviews
                    .dispose_closing(id, disposition, by, note, false, may_close)
                    .await
            }
        }
    };
    let decided = match open_item {
        Some(item) => match crate::turn_result::accept_fenced(&ctx.store, &item, record).await {
            Ok(decided) => decided,
            Err(stale) => return Response::err(stale),
        },
        None => record.await,
    };
    match decided {
        Ok((item, _)) => Response::with_review_item(
            crate::work_accept::settled(
                &ctx.reviews,
                &ctx.work_store,
                Some(ctx.pipeline_runs.clone()),
                item,
            )
            .await,
        ),
        Err(error) => Response::err(error.to_string()),
    }
}

/// A paired device's capture of one exact pane, taken here and returned as
/// sanitized text with this host's external row ids redacted from this
/// daemon's own store. The caller supplies only which pane, never text, so
/// the answer tells it nothing about which words are external ids beyond
/// what that pane shows. Not to a caller that is a known agent row (an
/// agent never reads for a device).
pub(super) async fn device_capture(
    ctx: &ServerCtx,
    conn: &mut Conn,
    pane: crate::topology::PaneKey,
) -> Response {
    use crate::backend::lookup::PaneLookup;
    if caller_is_agent(ctx, conn).await {
        return Response::err("an agent does not read for a device");
    }
    let host = pane.window.session.endpoint.host;
    let Some(backend) = ctx
        .backends
        .iter()
        .find(|backend| backend.kind() == host)
        .cloned()
    else {
        return Response::err(format!("{host} backend is unavailable"));
    };
    let key = pane.clone();
    let captured = tokio::task::spawn_blocking(move || {
        let socket = &key.window.session.endpoint.socket;
        // One look only: this caller waits three seconds for its answer.
        match crate::backend::lookup::look(&backend, &key.pane_id, socket, |info| {
            crate::topology::PaneKey::from_pane(backend.kind(), info) == key
        }) {
            PaneLookup::Present => Ok(backend.capture_pane_on(Some(socket), &key.pane_id)),
            missing => Err(missing),
        }
    })
    .await;
    let text = match captured {
        Ok(Ok(text)) => text,
        Ok(Err(PaneLookup::Unread)) => {
            return Response::err(crate::backend::lookup::unread_message("the pane"))
        }
        Ok(Err(_)) => return Response::err("exact pane target is stale or no longer exists"),
        Err(_) => return Response::err("capture task panicked"),
    };
    Response::with_capture(text.map(device_capture_text))
}

/// A device's capture text: sanitized, every external id redacted on the
/// whole text, and only then bounded to its newest bytes. Bounded first,
/// the cut could leave part of a generated id glued to the letters before
/// it, which no rule reads as one.
fn device_capture_text(raw: String) -> String {
    let clean = crate::fleet::sanitize_terminal_text(&raw);
    let redacted = crate::collaboration::redact::redact_text(&clean).unwrap_or(clean);
    crate::fleet::sanitize_capture_text(redacted)
}

pub(super) async fn resolve_permission(
    ctx: &ServerCtx,
    conn: &mut Conn,
    id: uuid::Uuid,
    session_id: &str,
    choice: crate::provider_approval::Choice,
) -> Response {
    use crate::provider_approval as approval;
    if let Some(error) = Box::pin(refuse_agent_caller(
        ctx,
        conn,
        OwnerAction::ProviderPermission,
    ))
    .await
    {
        Response::err(error)
    } else if approval::decide(id, session_id, choice) {
        Response::ok()
    } else {
        Response::err(approval::OPEN_AGENT)
    }
}

async fn review_evidence_diff(
    ctx: &ServerCtx,
    conn: &mut Conn,
    review_id: String,
    host: Option<&str>,
) -> Response {
    // The Mac app is eligible through socket peer credentials and process
    // ancestry. A caller-supplied console declaration could not establish
    // that the caller is an operator.
    if host.is_some() {
        if let Some(refusal) = Box::pin(refuse_agent_caller(
            ctx,
            conn,
            OwnerAction::ReviewDiffOnHost,
        ))
        .await
        {
            return Response::err(refusal);
        }
    }
    match crate::review_evidence::fetch(
        &ctx.reviews,
        &ctx.work_store,
        ctx.fleet.as_ref(),
        review_id,
        host,
    )
    .await
    {
        Ok(evidence) => Response {
            review_evidence_diff: Some(Box::new(evidence)),
            ..Response::ok()
        },
        Err(refusal) => Response::err(refusal.to_string()),
    }
}

/// `decision_keep_on_host` and `decision_close_on_host`: a person's Keep
/// or Close of another Fleet host's questions, sent from here
/// (`crate::fleet_decisions`). Only the person: the console origin, and a
/// caller that is not an agent, neither by the pane it runs in nor by any
/// agent process above it. The holding host applies it under its own rules
/// and records it with `via_fleet`; this host records the send.
async fn on_host(ctx: &ServerCtx, conn: &mut Conn, turn: &mut Turn, body: RequestBody) -> Response {
    let (operation, name, host, origin, request_id) = match &body {
        RequestBody::DecisionKeepOnHost {
            host,
            request_id,
            origin,
            ..
        } => (
            CollaborationAuditOperation::DecisionKeep,
            "decision_keep_on_host",
            host.clone(),
            origin.clone(),
            Some(request_id.clone()),
        ),
        RequestBody::DecisionSeenOnHost {
            host,
            request_id,
            origin,
            ..
        } => (
            CollaborationAuditOperation::DecisionSeen,
            "decision_seen_on_host",
            host.clone(),
            origin.clone(),
            Some(request_id.clone()),
        ),
        RequestBody::DecisionCloseOnHost {
            host,
            request_id,
            origin,
            ..
        } => (
            CollaborationAuditOperation::DecisionCloseUnanswerable,
            "decision_close_on_host",
            host.clone(),
            origin.clone(),
            Some(request_id.clone()),
        ),
        _ => unreachable!("on_host takes only the on-host decisions"),
    };
    turn.kind = name;
    let Some(origin) = origin.filter(|origin| origin.console) else {
        return Response::err(collaboration::CollaborationError::ScopeDenied.to_string());
    };
    if let Some(refused) =
        Box::pin(refuse_agent_caller(ctx, conn, OwnerAction::DecisionOnHost)).await
    {
        return Response::err(refused);
    }
    let response = Box::pin(send_on_host(ctx, &host, body)).await;
    let mut context = CollaborationAuditContext::new(operation, origin);
    context.target = Some(format!("fleet:{host}"));
    context.request_id = request_id;
    turn.pending_audit = Some(collaboration_audit_entry(
        &conn.collaboration_actor,
        context,
        &response,
    ));
    response
}

/// Every action only the person may take, as [`refuse_agent_caller`] checks
/// it. A new one needs a tier in [`OwnerAction::over_ssh`] and a row in
/// `caller_tests`; one whose check is dropped is a variant nothing builds,
/// which clippy refuses. An IPC request that never asks is not caught.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum OwnerAction {
    #[cfg(feature = "dashboard")]
    HomeOlder,
    DecisionOlder,
    #[cfg(feature = "dashboard")]
    HomeOutside,
    DecisionOutside,
    DecisionSeen,
    DecisionDecline,
    ExternalOwner,
    /// Keep, Seen and Close on another Fleet host.
    DecisionOnHost,
    #[cfg(feature = "dashboard")]
    HomeTriage,
    #[cfg(feature = "dashboard")]
    HomeDismissSeen,
    #[cfg(feature = "dashboard")]
    HomeTurnDetails,
    #[cfg(feature = "dashboard")]
    HomeLater,
    ReviewDiffOnHost,
    StartRecovery,
    StartFailed,
    /// Any answer to a "did not start" item.
    StartAnswer,
    ProviderPermission,
    #[cfg(feature = "dashboard")]
    TrustedHubs,
}

impl OwnerAction {
    /// Whether it may come from an SSH terminal on macOS. Only an action on
    /// one item that starts nothing, allows no tool call and changes no
    /// trust: an agent can open such a terminal too.
    #[allow(clippy::match_same_arms)] // the dashboard's own actions stand apart
    fn over_ssh(self) -> OverSsh {
        match self {
            #[cfg(feature = "dashboard")]
            Self::HomeOutside | Self::HomeTurnDetails | Self::HomeLater => OverSsh::Terminal,
            Self::DecisionOutside
            | Self::DecisionSeen
            | Self::DecisionDecline
            | Self::DecisionOnHost
            | Self::ReviewDiffOnHost => OverSsh::Terminal,
            #[cfg(feature = "dashboard")]
            Self::HomeOlder | Self::HomeTriage | Self::HomeDismissSeen | Self::TrustedHubs => {
                OverSsh::Refused
            }
            Self::ExternalOwner
            | Self::DecisionOlder
            | Self::StartRecovery
            | Self::StartFailed
            | Self::StartAnswer
            | Self::ProviderPermission => OverSsh::Refused,
        }
    }

    /// How a refusal names it.
    #[allow(clippy::match_same_arms)] // one line per action
    fn label(self) -> &'static str {
        match self {
            #[cfg(feature = "dashboard")]
            Self::HomeOlder => "Bulk Older",
            Self::DecisionOlder => "Bulk Older",
            #[cfg(feature = "dashboard")]
            Self::HomeOutside => "Waiting outside Tend",
            Self::DecisionOutside => "Waiting outside Tend",
            Self::DecisionSeen => "only the person marks an FYI seen",
            Self::ExternalOwner => {
                "only the person approves or renews an external send or opens its reply"
            }
            Self::DecisionDecline => "only the person declines a question",
            Self::DecisionOnHost => "only the person keeps or closes questions on another host",
            #[cfg(feature = "dashboard")]
            Self::HomeTriage => "Batch triage",
            #[cfg(feature = "dashboard")]
            Self::HomeDismissSeen => "Dismiss seen",
            #[cfg(feature = "dashboard")]
            Self::HomeTurnDetails => "Home card details",
            #[cfg(feature = "dashboard")]
            Self::HomeLater => "Later",
            Self::ReviewDiffOnHost => "only the person opens a review diff on another host",
            Self::StartRecovery => "Start recovery",
            Self::StartFailed => "Start failed",
            Self::StartAnswer => "Retry, Edit draft and Discard",
            Self::ProviderPermission => "only the person can resolve provider permissions",
            #[cfg(feature = "dashboard")]
            Self::TrustedHubs => "only the person trusts or removes a Fleet hub",
        }
    }
}

/// Whether an action may come from an SSH terminal on macOS.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum OverSsh {
    Refused,
    Terminal,
}

/// Why this caller may not act for the person, if it may not. It stops an
/// agent that acts for the person in passing, not one set on it: see
/// [`crate::adapters::proc_ancestry::Caller`] for what it cannot tell.
pub(super) async fn refuse_agent_caller(
    ctx: &ServerCtx,
    conn: &mut Conn,
    action: OwnerAction,
) -> Option<String> {
    Box::pin(refuse_caller(ctx, conn, action)).await
}

async fn refuse_caller(ctx: &ServerCtx, conn: &mut Conn, action: OwnerAction) -> Option<String> {
    use crate::adapters::proc_ancestry::Caller;
    if caller_is_agent(ctx, conn).await {
        return refusal(action, Some(Caller::Agent));
    }
    if conn.collaboration_actor.caller_pid.is_none() {
        return Some("could not tell who is asking; use the dashboard".into());
    }
    refusal(action, conn.collaboration_actor.ancestry_caller().await)
}

fn refusal(
    action: OwnerAction,
    caller: Option<crate::adapters::proc_ancestry::Caller>,
) -> Option<String> {
    use crate::adapters::proc_ancestry::Caller;
    // No SSH terminal can be told apart on Windows, so none is suggested.
    if cfg!(windows) && caller == Some(Caller::SshNoTerminal) {
        return Some(format!(
            "{}: not over SSH, where an agent looks the same as you; \
             run it in an rmux pane or a terminal on this PC, or use the dashboard",
            action.label()
        ));
    }
    let why = match (caller, action.over_ssh()) {
        (Some(Caller::Person), _) | (Some(Caller::PersonOverSsh), OverSsh::Terminal) => {
            return None
        }
        (Some(Caller::PersonOverSsh | Caller::SshNoTerminal), OverSsh::Refused) => {
            "not over SSH, where an agent looks the same as you; \
             use the dashboard, or a terminal on this Mac itself"
        }
        (Some(Caller::SshNoTerminal), OverSsh::Terminal) => {
            "this came over SSH without a terminal, where an agent looks the same as you; \
             run it on this host in your own `ssh -t` session, or use the dashboard"
        }
        (Some(Caller::Agent), _) => {
            "run this from your own terminal, not from an agent, or use the dashboard"
        }
        (None, _) => "could not tell whether an agent runs this; use the dashboard",
    };
    Some(format!("{}: {why}", action.label()))
}

async fn send_on_host(ctx: &ServerCtx, host: &str, body: RequestBody) -> Response {
    let Some(fleet) = &ctx.fleet else {
        return Response::err("fleet is not enabled in tendd");
    };
    let hosts = fleet.store.snapshot_selected(None).await.hosts;
    let Some(alias) = crate::fleet_decisions::remote_alias(Some(host), &hosts) else {
        return Response::err(format!(
            "{host} is this host: run the command without --host"
        ));
    };
    let user = std::env::var("USER").unwrap_or_default();
    let actor = if user.is_empty() {
        "cli".to_owned()
    } else {
        format!("cli:{user}")
    };
    if let RequestBody::DecisionSeenOnHost {
        request_id,
        by_label,
        ..
    } = &body
    {
        let surface = match by_label.as_deref() {
            Some("mac") => "mac",
            _ => "cli",
        };
        let by = crate::fleet_decisions::Decider {
            actor: &actor,
            surface,
            device: false,
        };
        return match crate::fleet_decisions::seen_remote(fleet, &hosts, alias, request_id, &by)
            .await
        {
            Ok(seen) => Response {
                decision_seen: Some(Box::new(seen)),
                ..Response::ok()
            },
            Err(refusal) => Response::err(refusal.to_string()),
        };
    }
    let by = crate::fleet_decisions::Decider {
        actor: &actor,
        surface: "cli",
        device: false,
    };
    let (close, request_id, episode) = match body {
        RequestBody::DecisionKeepOnHost {
            request_id,
            episode,
            ..
        } => (false, request_id, episode),
        RequestBody::DecisionCloseOnHost {
            request_id,
            episode,
            ..
        } => (true, request_id, episode),
        _ => unreachable!("send_on_host takes only the on-host decisions"),
    };
    // The host's own refusal first, before its queue is read.
    if let Err(refusal) = crate::fleet_decisions::unanswerable_host(&hosts, alias, close) {
        return Response::err(refusal.to_string());
    }
    let episode = match episode {
        Some(episode) => episode,
        None => match crate::fleet_decisions::remote_episode(fleet, alias, &request_id).await {
            Ok(episode) => episode,
            Err(refusal) => return Response::err(refusal.to_string()),
        },
    };
    if close {
        let items = [collaboration::subject_check::CloseItem {
            request_id,
            episode,
        }];
        match crate::fleet_decisions::close_remote(fleet, &hosts, alias, &items, &by).await {
            Ok(outcome) => Response {
                decision_close_unanswerable: Some(Box::new(outcome)),
                ..Response::ok()
            },
            Err(refusal) => Response::err(refusal.to_string()),
        }
    } else {
        match crate::fleet_decisions::keep_remote(fleet, &hosts, alias, &request_id, &episode, &by)
            .await
        {
            Ok(kept) => Response {
                decision_keep: Some(Box::new(kept)),
                ..Response::ok()
            },
            Err(refusal) => Response::err(refusal.to_string()),
        }
    }
}

/// Run the declared checks of the Work an agent's result belongs to, and
/// put their outcome on the record. Any client claim that tend ran its
/// evidence is cleared, verified or not.
/// A result filed on a session that tendd launched for a Work, before the
/// agent could read its pane's marks, belongs to that Work: accepting it
/// must close the task. Moved only on the launch record's proof
/// ([`crate::launch_identity::LaunchIdentities::bound_work`]), and recorded
/// on the item.
async fn bind_to_launch_work(
    ctx: &ServerCtx,
    review: &mut crate::review::NewReview,
) -> Option<crate::launch_identity::LaunchBinding> {
    let crate::review::ReviewTarget::Session { session_id, .. } = &review.target else {
        return None;
    };
    let binding = ctx.store.launch_bound_work(session_id).await?;
    tracing::info!(
        session = binding.session_id,
        launch_id = binding.launch_id,
        work = binding.work.key(),
        "result filed on a session moved to the Work its launch was started for",
    );
    // The launch's own alias and run: a pipeline result is of the run it
    // was started for, which the accept's run fence then checks.
    review.target = crate::review::ReviewTarget::Work {
        workspace: binding.work.workspace_id.clone(),
        work: binding.work.work_id.clone(),
        alias: binding.pipeline_generation.and(binding.alias.clone()),
        pipeline_generation: binding.alias.as_ref().and(binding.pipeline_generation),
    };
    Some(binding)
}

async fn verify_result(
    ctx: &ServerCtx,
    review: &mut crate::review::NewReview,
    caller_is_agent: bool,
) -> Result<Option<crate::work_verify::Verification>, String> {
    crate::work_verify::strip_claims(&mut review.decision);
    if !crate::work_verify::result_needs_checks(caller_is_agent, review.requested_by.kind) {
        return Ok(None);
    }
    let identity = match &review.target {
        crate::review::ReviewTarget::Work {
            workspace, work, ..
        } => Some(crate::work::WorkIdentity::new(
            workspace.clone(),
            work.clone(),
        )),
        crate::review::ReviewTarget::Request { request_id, .. } => ctx
            .collaboration
            .request_work(request_id)
            .await
            .map(|(workspace, work)| crate::work::WorkIdentity::new(workspace, work)),
        crate::review::ReviewTarget::Session { .. } => None,
    };
    let Some(identity) = identity else {
        return Ok(None);
    };
    match crate::work_verify::verify(&ctx.work_store, &identity).await {
        crate::work_verify::Gate::NoChecks => Ok(None),
        crate::work_verify::Gate::Passed(outcomes) => {
            // Also as evidence, for clients that render only the decision.
            crate::work_verify::attach(&mut review.decision, &outcomes);
            Ok(Some(crate::work_verify::Verification::new(outcomes)))
        }
        crate::work_verify::Gate::Failed(outcomes) => Err(crate::work_verify::refusal(&outcomes)),
    }
}

/// Whether tendd observes the caller running in a tracked agent's pane.
async fn caller_is_agent(ctx: &ServerCtx, conn: &mut Conn) -> bool {
    matches!(
        Box::pin(super::work_ops::declarer(ctx, conn)).await,
        crate::work_verify::Declarer::Agent { .. }
    )
}

#[cfg(test)]
mod caller_tests {
    use super::{refusal, OverSsh, OwnerAction};
    use crate::adapters::proc_ancestry::Caller;

    /// The approved tier of each action, written out again on purpose: a
    /// change in `over_ssh` alone fails, and a new action does not compile
    /// until it is decided here too.
    #[allow(clippy::match_same_arms)] // one line per action
    fn approved(action: OwnerAction) -> OverSsh {
        match action {
            #[cfg(feature = "dashboard")]
            OwnerAction::HomeOlder => OverSsh::Refused,
            OwnerAction::DecisionOlder => OverSsh::Refused,
            #[cfg(feature = "dashboard")]
            OwnerAction::HomeOutside => OverSsh::Terminal,
            OwnerAction::DecisionOutside => OverSsh::Terminal,
            OwnerAction::DecisionSeen => OverSsh::Terminal,
            OwnerAction::DecisionDecline => OverSsh::Terminal,
            OwnerAction::ExternalOwner => OverSsh::Refused,
            OwnerAction::DecisionOnHost => OverSsh::Terminal,
            #[cfg(feature = "dashboard")]
            OwnerAction::HomeTriage => OverSsh::Refused,
            #[cfg(feature = "dashboard")]
            OwnerAction::HomeDismissSeen => OverSsh::Refused,
            #[cfg(feature = "dashboard")]
            OwnerAction::HomeTurnDetails => OverSsh::Terminal,
            #[cfg(feature = "dashboard")]
            OwnerAction::HomeLater => OverSsh::Terminal,
            OwnerAction::ReviewDiffOnHost => OverSsh::Terminal,
            OwnerAction::StartRecovery => OverSsh::Refused,
            OwnerAction::StartFailed => OverSsh::Refused,
            OwnerAction::StartAnswer => OverSsh::Refused,
            OwnerAction::ProviderPermission => OverSsh::Refused,
            #[cfg(feature = "dashboard")]
            OwnerAction::TrustedHubs => OverSsh::Refused,
        }
    }

    const ALL: &[OwnerAction] = &[
        #[cfg(feature = "dashboard")]
        OwnerAction::HomeOlder,
        OwnerAction::DecisionOlder,
        #[cfg(feature = "dashboard")]
        OwnerAction::HomeOutside,
        OwnerAction::DecisionOutside,
        OwnerAction::DecisionSeen,
        OwnerAction::DecisionDecline,
        OwnerAction::ExternalOwner,
        OwnerAction::DecisionOnHost,
        #[cfg(feature = "dashboard")]
        OwnerAction::HomeTriage,
        #[cfg(feature = "dashboard")]
        OwnerAction::HomeDismissSeen,
        #[cfg(feature = "dashboard")]
        OwnerAction::HomeTurnDetails,
        #[cfg(feature = "dashboard")]
        OwnerAction::HomeLater,
        OwnerAction::ReviewDiffOnHost,
        OwnerAction::StartRecovery,
        OwnerAction::StartFailed,
        OwnerAction::StartAnswer,
        OwnerAction::ProviderPermission,
        #[cfg(feature = "dashboard")]
        OwnerAction::TrustedHubs,
    ];

    #[test]
    fn each_owner_action_keeps_its_approved_tier() {
        for (index, action) in ALL.iter().copied().enumerate() {
            assert_eq!(action as usize, index, "{action:?}: ALL skips an action");
            assert_eq!(action.over_ssh(), approved(action), "{action:?}");
            assert_eq!(refusal(action, Some(Caller::Person)), None);
            assert_eq!(
                refusal(action, Some(Caller::PersonOverSsh)).is_none(),
                approved(action) == OverSsh::Terminal,
                "{action:?}"
            );
            for caller in [Some(Caller::Agent), Some(Caller::SshNoTerminal), None] {
                let refused = refusal(action, caller).unwrap();
                assert!(refused.starts_with(action.label()), "{refused}");
            }
        }
    }

    #[test]
    fn a_refusal_gives_the_reason_tendd_knows() {
        let why = |action, caller| refusal(action, caller).unwrap();
        let seen = OwnerAction::DecisionSeen;
        let permission = OwnerAction::ProviderPermission;
        assert!(why(seen, Some(Caller::Agent)).contains("not from an agent"));
        assert!(why(seen, None).contains("could not tell"));
        assert_eq!(
            why(seen, Some(Caller::SshNoTerminal)).contains("`ssh -t`"),
            !cfg!(windows)
        );
        // Where a terminal would not help either, it is not suggested.
        for ssh in [Caller::SshNoTerminal, Caller::PersonOverSsh] {
            let refused = why(permission, Some(ssh));
            assert!(refused.contains("not over SSH"), "{refused}");
            assert!(!refused.contains("ssh -t"), "{refused}");
        }
    }
}

#[cfg(test)]
mod capture_tests {
    /// A device's capture is redacted on the whole text before it is
    /// bounded: the front cut would otherwise keep only an id's last hex
    /// digits, which no rule reads as one.
    #[test]
    fn a_devices_capture_is_redacted_before_it_is_bounded() {
        let identity = crate::collaboration::redact::SAMPLE_IDENTITY;
        let id = &identity["external:".len()..identity.rfind(':').unwrap()];
        let raw = format!(
            "my{id} {}",
            "w".repeat(crate::fleet::FLEET_MAX_CAPTURE_BYTES - 21)
        );
        let text = super::device_capture_text(raw);
        assert!(text.len() <= crate::fleet::FLEET_MAX_CAPTURE_BYTES);
        assert!(!text.contains(&id[id.len() - 12..]), "{}", &text[..40]);
        assert!(text.ends_with("www"));
    }
}

#[cfg(test)]
mod relay_audit_tests {
    use super::{decision_audit, RequestBody};

    fn audit(mut body: serde_json::Value) -> crate::collaboration_audit::CollaborationAuditContext {
        body["origin"] = serde_json::json!(crate::decision_queue::operator_origin());
        let body: RequestBody = serde_json::from_value(body).unwrap();
        decision_audit(&body).expect("a console read is audited")
    }

    #[test]
    fn only_a_relay_tagged_queue_read_is_marked() {
        let tagged = audit(serde_json::json!({
            "kind": "decision_queue", "limit": 10, "relay": true,
        }));
        assert!(tagged.decision_relay);
        assert!(tagged.via_fleet.is_none(), "never Fleet attribution");
        for body in [
            serde_json::json!({ "kind": "decision_queue", "limit": 10 }),
            serde_json::json!({ "kind": "decision_queue", "limit": 10, "relay": false }),
            serde_json::json!({ "kind": "decision_history", "limit": 10 }),
        ] {
            assert!(!audit(body.clone()).decision_relay, "{body}");
        }
    }

    #[test]
    fn only_a_console_queue_read_names_its_filter() {
        use crate::collaboration::ExternalCards;
        for (external, expected) in [
            (None, ExternalCards::Include),
            (Some("include"), ExternalCards::Include),
            (Some("hide"), ExternalCards::Hide),
            (Some("only"), ExternalCards::Only),
            (Some("ordinary"), ExternalCards::Ordinary),
        ] {
            let mut body = serde_json::json!({ "kind": "decision_queue", "limit": 10 });
            if let Some(external) = external {
                body["external"] = external.into();
            }
            assert_eq!(audit(body.clone()).decision_filter, Some(expected));
            // Without the console origin the read is not audited at all.
            for origin in [
                serde_json::Value::Null,
                serde_json::json!({ "pane": "%1", "console": false }),
            ] {
                body["origin"] = origin;
                let body: RequestBody = serde_json::from_value(body.clone()).unwrap();
                assert!(decision_audit(&body).is_none(), "{body:?}");
            }
        }
        let history = audit(serde_json::json!({
            "kind": "decision_history", "limit": 10, "hide_external": true,
        }));
        assert_eq!(history.decision_filter, None);
    }
}

#[cfg(test)]
mod batch_cost_tests {
    use super::{json_len, response_shares, split_oversized, Response, MAX_IPC_LINE_BYTES};

    #[test]
    fn shares_always_add_up_to_the_line() {
        for (total, sizes, expected) in [
            (100, vec![20, 30, 10], vec![60, 30, 10]),
            // An older protocol's line can be shorter than its measured parts.
            (35, vec![20, 30, 10], vec![0, 30, 5]),
            (7, vec![3, 3], vec![4, 3]),
        ] {
            let shares = response_shares(total, &sizes);
            assert_eq!(shares, expected);
            assert_eq!(shares.iter().sum::<usize>(), total);
        }
        let value = serde_json::json!({"text": "한글\n\"", "n": [1, 2]});
        assert_eq!(json_len(&value), serde_json::to_vec(&value).unwrap().len());
    }

    #[test]
    fn only_a_batch_over_the_cap_is_split() {
        let mut other = Response::ok();
        assert!(!split_oversized(&mut other, MAX_IPC_LINE_BYTES + 1));
        assert!(!other.decision_queues_split);
        let mut batch = Response {
            decision_queues: Some(Vec::new()),
            ..Response::ok()
        };
        // The cap itself, newline included, is a line a client still reads.
        assert!(!split_oversized(&mut batch, MAX_IPC_LINE_BYTES));
        assert!(batch.decision_queues.is_some() && !batch.decision_queues_split);
        assert!(split_oversized(&mut batch, MAX_IPC_LINE_BYTES + 1));
        assert!(batch.ok && batch.decision_queues.is_none() && batch.decision_queues_split);
        // A plain reply carries neither field.
        let plain = serde_json::to_value(Response::ok()).unwrap();
        assert!(plain.get("decision_queues").is_none());
        assert!(plain.get("decision_queues_split").is_none());
    }
}

#[cfg(test)]
mod conditional_queue_tests {
    use super::{conditional_queue, RequestBody, Response};
    use crate::decision_queue::{assemble_queue, queue_token};

    fn served(queue: &crate::decision_queue::PendingQueue) -> Response {
        Response {
            decision_queue: Some(Box::new(queue.clone())),
            ..Response::ok()
        }
    }

    fn wire(response: &Response) -> usize {
        serde_json::to_vec(response).unwrap().len()
    }

    /// A queue with real items, as a person with open reviews would have.
    fn populated(reviews: usize) -> crate::decision_queue::PendingQueue {
        use crate::review::{ActorKind, ReviewActor, ReviewItem, ReviewTarget};
        let at = time::OffsetDateTime::UNIX_EPOCH + time::Duration::days(20_000);
        let items = (0..reviews)
            .map(|n| ReviewItem {
                id: format!("rv_{n:032}"),
                target: ReviewTarget::Session {
                    provider: None,
                    session_id: format!("session-{n}"),
                },
                generation: 1,
                verification: None,
                patch_incomplete: None,
                summary: format!("Review the change to the decision queue wire, part {n}"),
                anchor: None,
                idempotency_key: None,
                requested_at: at,
                requested_by: ReviewActor {
                    kind: ActorKind::Agent,
                    label: None,
                },
                decision: None,
                disposition: None,
                work_close: None,
                bound_by_launch: None,
                summary_external: None,
                card_keys: None,
            })
            .collect();
        let queue = assemble_queue(&[], &[], items, 100);
        assert_eq!(queue.items.len(), reviews, "the reviews are queued");
        queue
    }

    #[test]
    fn the_token_is_the_one_queue_token_mints() {
        for queue in [assemble_queue(&[], &[], Vec::new(), 100), populated(3)] {
            let (len, token) =
                crate::decision_queue::sized_queue_token(&queue).expect("serializable");
            assert_eq!(Some(token), queue_token(&queue));
            assert_eq!(len, serde_json::to_vec(&queue).unwrap().len());
        }
    }

    #[test]
    fn only_the_exact_fresh_queue_is_left_out() {
        let queue = populated(5);
        let token = queue_token(&queue).expect("a token");
        let full_bytes = wire(&served(&queue));

        // Unchanged: only the token, a fraction of the full reply.
        let (same, outcome) = conditional_queue(served(&queue), Some(&token));
        assert_eq!(outcome, Some(true));
        assert!(same.decision_queue.is_none() && same.decision_queue_unchanged);
        assert_eq!(same.decision_queue_token.as_deref(), Some(token.as_str()));
        let compact = wire(&same);
        assert!(
            compact < 200 && compact * 4 < full_bytes,
            "{compact} vs {full_bytes}"
        );

        // Changed: the whole fresh queue with its new token.
        let mut changed = queue.clone();
        changed.unavailable.push("reviews".into());
        let (fresh, outcome) = conditional_queue(served(&changed), Some(&token));
        assert_eq!(outcome, Some(false));
        assert!(!fresh.decision_queue_unchanged);
        assert_eq!(fresh.decision_queue.as_deref(), Some(&changed));
        assert_eq!(fresh.decision_queue_token, queue_token(&changed));

        // A stale or foreign validator never earns "unchanged".
        for stale in ["dq1:00000000000000000000000000000000", "", "garbage"] {
            let (reply, outcome) = conditional_queue(served(&queue), Some(stale));
            assert_eq!(outcome, Some(false));
            assert!(!reply.decision_queue_unchanged);
            assert_eq!(reply.decision_queue.as_deref(), Some(&queue));
            assert_eq!(reply.decision_queue_token.as_deref(), Some(token.as_str()));
        }
    }

    #[test]
    fn a_queue_smaller_than_its_validator_is_sent_plain() {
        let empty = assemble_queue(&[], &[], Vec::new(), 100);
        let token = queue_token(&empty).expect("a token");
        let plain = serde_json::to_value(served(&empty)).unwrap();
        // Matching, stale or none: the reply is the plain one, never larger.
        // The ledger still learns whether it matched.
        for (held, unchanged) in [
            (Some(token.as_str()), Some(true)),
            (Some("dq1:other"), Some(false)),
            (None, None),
        ] {
            let (reply, outcome) = conditional_queue(served(&empty), held);
            assert_eq!(outcome, unchanged, "{held:?}");
            assert_eq!(serde_json::to_value(&reply).unwrap(), plain, "{held:?}");
            assert!(wire(&reply) <= wire(&served(&empty)));
        }
        // The caller's fallback still sees it as unchanged: the token of
        // the queue it received is the one it held.
        let (reply, _) = conditional_queue(served(&empty), Some(&token));
        let got = reply.decision_queue.as_deref().expect("sent in full");
        let relayed =
            crate::fleet::FleetCommandResult::decision_queue_since(got.clone(), Some(&token));
        assert!(relayed.decision_queue_unchanged && relayed.decision_queue.is_none());
    }

    #[test]
    fn plain_reads_and_failures_are_untouched() {
        let queue = assemble_queue(&[], &[], Vec::new(), 100);
        let token = queue_token(&queue).expect("a token");
        // No validator: byte-identical to what older clients decode.
        let (plain, outcome) = conditional_queue(served(&queue), None);
        assert_eq!(outcome, None);
        assert_eq!(
            serde_json::to_value(&plain).unwrap(),
            serde_json::to_value(served(&queue)).unwrap()
        );
        // A failed read never claims "unchanged".
        let (failed, outcome) = conditional_queue(Response::err("denied"), Some(&token));
        assert_eq!(outcome, None);
        assert!(!failed.decision_queue_unchanged && failed.decision_queue_token.is_none());
    }

    #[test]
    fn the_validator_is_optional_on_the_wire() {
        let old: RequestBody = serde_json::from_value(serde_json::json!({
            "kind": "decision_queue", "limit": 10,
        }))
        .unwrap();
        assert!(matches!(
            old,
            RequestBody::DecisionQueue {
                if_unchanged: None,
                ..
            }
        ));
        let new: RequestBody = serde_json::from_value(serde_json::json!({
            "kind": "decision_queue", "limit": 10, "if_unchanged": "dq1:ab",
        }))
        .unwrap();
        assert!(matches!(
            new,
            RequestBody::DecisionQueue { if_unchanged: Some(ref t), .. } if t == "dq1:ab"
        ));
        // A plain reply adds nothing an older client has not seen.
        let reply = serde_json::to_value(Response::ok()).unwrap();
        assert!(reply.get("decision_queue_token").is_none());
        assert!(reply.get("decision_queue_unchanged").is_none());
    }
}
