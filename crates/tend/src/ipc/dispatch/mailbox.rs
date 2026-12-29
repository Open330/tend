//! The collaboration mailbox: identity, send, inbox, list, reply, wait and
//! the request lifecycle.

#![allow(clippy::wildcard_imports)] // the arms name the IPC module's items as `dispatch.rs` does

use super::*;

/// Like `route`, this only selects the handler: each arm's future is boxed
/// and polled after this frame is gone, so a debug build's dispatch frame
/// does not hold every arm's future at once.
#[allow(clippy::too_many_lines)] // one dispatch table for the mailbox requests
pub(super) fn handle<'a>(
    ctx: &'a ServerCtx,
    conn: &'a mut Conn,
    turn: &'a mut Turn,
    body: RequestBody,
) -> Routed<'a> {
    match body {
        body @ RequestBody::CollaborationContext { .. } => {
            Box::pin(collaboration_context(ctx, conn, turn, body))
        }
        body @ RequestBody::CollaborationIssueHandle { .. } => {
            Box::pin(collaboration_issue_handle(ctx, conn, turn, body))
        }
        body @ RequestBody::CollaborationSetIdentity { .. } => {
            Box::pin(collaboration_set_identity(ctx, conn, turn, body))
        }
        body @ RequestBody::CollaborationSend { .. } => {
            Box::pin(collaboration_send(ctx, conn, turn, body))
        }
        RequestBody::CollaborationFollowupAttested {
            origin,
            input,
            attestation,
        } => Box::pin(collaboration_followup_attested(
            ctx,
            conn,
            turn,
            origin,
            input,
            attestation,
        )),
        RequestBody::CollaborationApprovalAttested {
            origin,
            input,
            attestation,
        } => Box::pin(collaboration_approval_attested(
            ctx,
            conn,
            turn,
            origin,
            input,
            attestation,
        )),
        body @ RequestBody::CollaborationTurnBoundaryOffer { .. } => {
            Box::pin(collaboration_turn_boundary_offer(ctx, conn, turn, body))
        }
        body @ RequestBody::CollaborationInbox { .. } => {
            Box::pin(collaboration_inbox(ctx, conn, turn, body))
        }
        body @ RequestBody::CollaborationPurpose { .. } => {
            Box::pin(collaboration_purpose(ctx, conn, turn, body))
        }
        body @ RequestBody::CollaborationPromotePurpose { .. } => {
            Box::pin(collaboration_promote_purpose(ctx, conn, turn, body))
        }
        body @ RequestBody::CollaborationOverview { .. } => {
            Box::pin(collaboration_overview(ctx, conn, turn, body))
        }
        body @ RequestBody::CollaborationOpenCounts { .. } => {
            Box::pin(collaboration_open_counts(ctx, conn, turn, body))
        }
        body @ RequestBody::CollaborationMailboxSnapshot { .. } => {
            Box::pin(collaboration_mailbox_snapshot(ctx, conn, turn, body))
        }
        body @ RequestBody::CollaborationList { .. } => {
            Box::pin(collaboration_list(ctx, conn, turn, body))
        }
        body @ RequestBody::CollaborationUpdate { .. } => {
            Box::pin(collaboration_update(ctx, conn, turn, body))
        }
        body @ RequestBody::CollaborationReply { .. } => Box::pin(async move {
            if let Some(refused) = refuse_start_answer(ctx, conn, turn, &body).await {
                return Ok(refused);
            }
            Box::pin(collaboration_reply(ctx, conn, turn, body)).await
        }),
        body @ RequestBody::CollaborationReplySubmitted { .. } => Box::pin(async move {
            if let Some(refused) = refuse_start_answer(ctx, conn, turn, &body).await {
                return Ok(refused);
            }
            Box::pin(collaboration_reply_submitted(ctx, conn, turn, body)).await
        }),
        body @ RequestBody::CollaborationGet { .. } => {
            Box::pin(collaboration_get(ctx, conn, turn, body))
        }
        body @ RequestBody::CollaborationPeek { .. } => {
            Box::pin(collaboration_peek(ctx, conn, turn, body))
        }
        body @ RequestBody::CollaborationWait { .. } => {
            Box::pin(collaboration_wait(ctx, conn, turn, body))
        }
        body @ RequestBody::CollaborationHealth => {
            Box::pin(collaboration_health(ctx, conn, turn, body))
        }
        body @ (RequestBody::CollaborationExpire { .. }
        | RequestBody::CollaborationExpireFiltered { .. }) => {
            Box::pin(collaboration_expire(ctx, conn, turn, body))
        }
        body @ RequestBody::CollaborationExpireSummary { .. } => {
            Box::pin(collaboration_expire_summary(ctx, conn, turn, body))
        }
        body @ RequestBody::CollaborationExpireQuietGroup { .. } => {
            Box::pin(collaboration_expire_quiet_group(ctx, conn, turn, body))
        }
        body @ RequestBody::CollaborationCloseOrphans { .. } => {
            Box::pin(collaboration_close_orphans(ctx, conn, turn, body))
        }
        body @ RequestBody::CollaborationRetire { .. } => {
            Box::pin(collaboration_retire(ctx, conn, turn, body))
        }
        body @ (RequestBody::CollaborationHoldReview { .. }
        | RequestBody::CollaborationHoldList { .. }
        | RequestBody::CollaborationHoldRelease { .. }) => {
            Box::pin(collaboration_hold(ctx, conn, turn, body))
        }
        body @ RequestBody::CollaborationCancel { .. } => {
            Box::pin(collaboration_cancel(ctx, conn, turn, body))
        }
        body @ RequestBody::CollaborationWithdrawReplyWakes { .. } => {
            Box::pin(collaboration_withdraw_reply_wakes(ctx, conn, turn, body))
        }
        body @ RequestBody::ExternalEvents { .. } => {
            Box::pin(external_events_op(ctx, conn, turn, body))
        }
        body @ RequestBody::ExternalPropose { .. } => {
            Box::pin(external_propose(ctx, conn, turn, body))
        }
        other => unreachable!("dispatch routed {other:?} to mailbox"),
    }
}

/// An answer to a "did not start" item is a control action (Retry starts
/// an agent, Edit draft and Discard change the task): from an agent's pane
/// it is refused, whatever origin it declares. The person's own terminal
/// and app answer it; the dashboard checks a device's operate scope, and
/// the Fleet relay refuses it (`start_failed.rs`).
async fn refuse_start_answer(
    ctx: &ServerCtx,
    conn: &mut Conn,
    turn: &mut Turn,
    body: &RequestBody,
) -> Option<Flow> {
    let (RequestBody::CollaborationReply { request_id, .. }
    | RequestBody::CollaborationReplySubmitted { request_id, .. }) = body
    else {
        return None;
    };
    if !ctx.collaboration.is_start_item(request_id).await {
        return None;
    }
    let refused = super::decisions::refuse_agent_caller(
        ctx,
        conn,
        super::decisions::OwnerAction::StartAnswer,
    )
    .await?;
    turn.kind = "collaboration_reply";
    Some(Flow::Respond(Response::err(refused)))
}

async fn collaboration_context(
    ctx: &ServerCtx,
    conn: &mut Conn,
    turn: &mut Turn,
    body: RequestBody,
) -> Result<Flow, RuntimeError> {
    let store = &ctx.store;
    let backends = &ctx.backends;
    let collaboration = &ctx.collaboration;
    let collaboration_actor = &mut conn.collaboration_actor;
    let kind = &mut turn.kind;
    let pending_audit = &mut turn.pending_audit;
    let RequestBody::CollaborationContext {
        origin,
        preview_target,
    } = body
    else {
        unreachable!("dispatch routed another request to collaboration_context")
    };
    let response = {
        *kind = "collaboration_context";
        collaboration_actor.observe_pane(backends).await;
        let mut audit_context =
            CollaborationAuditContext::new(CollaborationAuditOperation::Context, origin.clone());
        audit_context.target.clone_from(&preview_target);
        let response = if collaboration.enabled() {
            let topology = collaboration_participants(
                store,
                backends,
                collaboration,
                origin.agent_session_id.as_deref(),
                collaboration_actor.take_request_panes(),
            )
            .await;
            match topology.resolve_origin(&origin) {
                Ok(current) if preview_target.is_some() => {
                    match topology.resolve_target_with_slot(
                        &current,
                        preview_target.as_deref().unwrap_or_default(),
                        collaboration.scope(),
                    ) {
                        Ok((recipient, _)) => {
                            let mut response = Response::ok();
                            response.resolved_recipient = Some(recipient);
                            response
                        }
                        Err(error) => Response::err(error.to_string()),
                    }
                }
                Ok(current) => Response::with_room(
                    collaboration::room_context(
                        collaboration.as_ref(),
                        current,
                        &topology.participants,
                    )
                    .await,
                ),
                Err(error) => Response::err(error.to_string()),
            }
        } else {
            Response::err("agent collaboration is disabled; enable [collaboration].enabled")
        };
        *pending_audit = Some(collaboration_audit_entry(
            collaboration_actor,
            audit_context,
            &response,
        ));
        response
    };
    Ok(Flow::Respond(response))
}

async fn collaboration_issue_handle(
    ctx: &ServerCtx,
    conn: &mut Conn,
    turn: &mut Turn,
    body: RequestBody,
) -> Result<Flow, RuntimeError> {
    let store = &ctx.store;
    let backends = &ctx.backends;
    let collaboration = &ctx.collaboration;
    let collaboration_actor = &mut conn.collaboration_actor;
    let kind = &mut turn.kind;
    let RequestBody::CollaborationIssueHandle {
        pane,
        socket,
        request,
    } = body
    else {
        unreachable!("dispatch routed another request to collaboration_issue_handle")
    };
    let response = {
        *kind = "collaboration_issue_handle";
        let topology = collaboration_participants(
            store,
            backends,
            collaboration,
            None,
            collaboration_actor.take_request_panes(),
        )
        .await;
        match topology.room_of(&pane, socket.as_deref()) {
            Some(room) => match collaboration
                .issue_handle(&room, &pane, &topology.participants, request)
                .await
            {
                Ok(handle) => Response::with_handle(handle),
                Err(error) => Response::err(error.to_string()),
            },
            // A pane the scan cannot place has no room, so it has
            // no namespace to allocate from. The caller falls back
            // to leaving it unnamed rather than guessing.
            None => Response::with_handle(None),
        }
    };
    Ok(Flow::Respond(response))
}

async fn collaboration_set_identity(
    ctx: &ServerCtx,
    conn: &mut Conn,
    turn: &mut Turn,
    body: RequestBody,
) -> Result<Flow, RuntimeError> {
    let store = &ctx.store;
    let backends = &ctx.backends;
    let collaboration = &ctx.collaboration;
    let collaboration_actor = &mut conn.collaboration_actor;
    let kind = &mut turn.kind;
    let pending_audit = &mut turn.pending_audit;
    let RequestBody::CollaborationSetIdentity {
        origin,
        alias,
        roles,
    } = body
    else {
        unreachable!("dispatch routed another request to collaboration_set_identity")
    };
    let response = {
        *kind = "collaboration_set_identity";
        collaboration_actor.observe_pane(backends).await;
        let audit_context = CollaborationAuditContext::new(
            CollaborationAuditOperation::SetIdentity,
            origin.clone(),
        );
        let topology = collaboration_participants(
            store,
            backends,
            collaboration,
            origin.agent_session_id.as_deref(),
            collaboration_actor.take_request_panes(),
        )
        .await;
        let response = match topology.resolve_origin(&origin) {
            Ok(current) => match collaboration
                .set_identity(&current, &topology.participants, alias, roles)
                .await
            {
                Ok(current) => Response::with_room(
                    collaboration::room_context(
                        collaboration.as_ref(),
                        current,
                        &topology.participants,
                    )
                    .await,
                ),
                Err(error) => Response::err(error.to_string()),
            },
            Err(error) => Response::err(error.to_string()),
        };
        *pending_audit = Some(collaboration_audit_entry(
            collaboration_actor,
            audit_context,
            &response,
        ));
        response
    };
    Ok(Flow::Respond(response))
}

async fn collaboration_send(
    ctx: &ServerCtx,
    conn: &mut Conn,
    turn: &mut Turn,
    body: RequestBody,
) -> Result<Flow, RuntimeError> {
    let RequestBody::CollaborationSend {
        origin,
        target,
        request,
        view,
    } = body
    else {
        unreachable!("dispatch routed another request to collaboration_send")
    };
    turn.kind = "collaboration_send";
    send_request(ctx, conn, turn, origin, target, request, view, None).await
}

/// `owner_followup_attested_v1`: verify the hub's attestation, build the
/// follow-up from what it signed, and send it as the console through the
/// ordinary path with the verified owner on its provenance. Every refusal
/// comes before anything is stored.
async fn collaboration_followup_attested(
    ctx: &ServerCtx,
    conn: &mut Conn,
    turn: &mut Turn,
    origin: CollaborationOrigin,
    input: crate::owner_attestation::FollowupInput,
    attestation: crate::owner_attestation::Attestation,
) -> Result<Flow, RuntimeError> {
    turn.kind = "collaboration_followup_attested";
    let owner = match verify_attested(ctx, &origin, &attestation, |claims| {
        crate::owner_attestation::check_followup(claims, &input)
    }) {
        Ok(owner) => owner,
        Err(reason) => {
            tracing::warn!(dispatch = %input.dispatch_id, %reason, "owner attestation refused");
            return Ok(Flow::Respond(Response::err(reason)));
        }
    };
    let request = crate::owner_attestation::followup_request(
        &input.dispatch_id,
        crate::owner_attestation::verified_followup_body(&owner, &input.text),
    );
    let target = format!("session:{}", input.session);
    send_request(
        ctx,
        conn,
        turn,
        origin,
        target,
        Box::new(request),
        collaboration::CollaborationReadView::Full,
        Some(owner),
    )
    .await
}

/// `collaboration_approval_attested`: a paired device's explicit
/// approval decision, verified here and recorded as the device's own
/// decision (its submission key and `device:<id>` actor) with the verified
/// stamp on the operator approval. The store's checks are unchanged: an
/// approval card addressed to the console that still needs an answer, the
/// generation, external rows, and the submission's idempotency.
async fn collaboration_approval_attested(
    ctx: &ServerCtx,
    conn: &mut Conn,
    turn: &mut Turn,
    origin: CollaborationOrigin,
    input: crate::owner_attestation::ApprovalInput,
    attestation: crate::owner_attestation::Attestation,
) -> Result<Flow, RuntimeError> {
    turn.kind = "collaboration_approval_attested";
    let owner = match verify_attested(ctx, &origin, &attestation, |claims| {
        crate::owner_attestation::check_approval(claims, &input)
    }) {
        Ok(owner) => owner,
        Err(reason) => {
            tracing::warn!(request = %input.request_id, %reason, "owner attestation refused");
            return Ok(Flow::Respond(Response::err(reason)));
        }
    };
    let status = input.status();
    let (approval, submission) = crate::owner_attestation::approval_record(&input, owner);
    let backends = &ctx.backends;
    let collaboration = &ctx.collaboration;
    let collaboration_actor = &mut conn.collaboration_actor;
    collaboration_actor.observe_pane(backends).await;
    let mut audit_context =
        CollaborationAuditContext::new(CollaborationAuditOperation::Reply, origin.clone());
    audit_context.request_id = Some(input.request_id.clone());
    audit_context.status = Some(status);
    audit_context.message_bytes = Some(input.note.len());
    let topology = collaboration_participants(
        &ctx.store,
        backends,
        collaboration,
        origin.agent_session_id.as_deref(),
        collaboration_actor.take_request_panes(),
    )
    .await;
    let response = match topology.resolve_origin(&origin) {
        Ok(current) => device_response(
            collaboration
                .reply_for_device(
                    &current,
                    &input.request_id,
                    status,
                    input.note.clone(),
                    None,
                    Some(approval),
                    Some(input.generation),
                    Some(submission),
                )
                .await,
            &input.request_id,
        ),
        Err(error) => Response::err(error.to_string()),
    };
    turn.pending_audit = Some(collaboration_audit_entry(
        collaboration_actor,
        audit_context,
        &response,
    ));
    Ok(Flow::Respond(response))
}

/// Verify an attestation for this daemon (console caller, trusted hub,
/// signature, window), then the operation's own bindings (`check`).
fn verify_attested(
    ctx: &ServerCtx,
    origin: &CollaborationOrigin,
    attestation: &crate::owner_attestation::Attestation,
    check: impl FnOnce(&crate::owner_attestation::Claims) -> Result<(), String>,
) -> Result<crate::owner_attestation::VerifiedOwner, String> {
    use crate::owner_attestation::REFUSED;
    if !origin.console {
        return Err(format!(
            "{REFUSED}only the operator console sends an attested command"
        ));
    }
    let Some(paths) = ctx.owner_trust.as_deref() else {
        return Err(format!(
            "{REFUSED}this daemon does not verify owner attestations"
        ));
    };
    #[cfg(feature = "dashboard")]
    {
        let (claims, owner) =
            crate::owner_attestation::verify(attestation, paths, time::OffsetDateTime::now_utc())?;
        check(&claims)?;
        Ok(owner)
    }
    #[cfg(not(feature = "dashboard"))]
    {
        let _ = (paths, check, attestation);
        Err(format!(
            "{REFUSED}this daemon was built without verification"
        ))
    }
}

/// One send: route, durable acceptance and audit. `owner` is a verified
/// owner attestation, set only by [`collaboration_followup_attested`].
#[allow(clippy::too_many_lines, clippy::too_many_arguments)]
async fn send_request(
    ctx: &ServerCtx,
    conn: &mut Conn,
    turn: &mut Turn,
    origin: CollaborationOrigin,
    target: String,
    mut request: Box<NewRequest>,
    view: collaboration::CollaborationReadView,
    owner: Option<crate::owner_attestation::VerifiedOwner>,
) -> Result<Flow, RuntimeError> {
    let store = &ctx.store;
    let backends = &ctx.backends;
    let collaboration = &ctx.collaboration;
    let collaboration_actor = &mut conn.collaboration_actor;
    let pending_audit = &mut turn.pending_audit;
    let response_view = &mut turn.response_view;
    let response = {
        *response_view = view;
        collaboration_actor.observe_pane(backends).await;
        let mut audit_context =
            CollaborationAuditContext::new(CollaborationAuditOperation::Send, origin.clone());
        audit_context.target = Some(target.clone());
        audit_context.message_bytes = Some(request.body.len());
        let topology = collaboration_participants(
            store,
            backends,
            collaboration,
            origin.agent_session_id.as_deref(),
            collaboration_actor.take_request_panes(),
        )
        .await;
        let result = match topology.resolve_origin(&origin) {
            Ok(sender) => {
                if let Some(launch_id) = target.strip_prefix("reservation:") {
                    collaboration
                        .reserved_worker_recipient(&sender, launch_id)
                        .await
                        .map(|recipient| (sender, recipient, None))
                } else {
                    topology
                        .resolve_target_with_slot(&sender, &target, collaboration.scope())
                        .map(|(recipient, slot)| (sender, recipient, slot))
                }
            }
            Err(error) => Err(error),
        };
        let response = match result {
            Ok((sender, recipient, slot)) => {
                request.recipient_slot = slot;
                let source_wait_since = if recipient.console
                    && !sender.console
                    && request.expects_reply
                    && !request.fyi
                {
                    store
                        .by_session(&sender.agent_session_id)
                        .await
                        .filter(|agent| {
                            agent.pane.as_deref() == Some(&sender.pane)
                                && sender.socket.is_some()
                                && agent.tmux_socket == sender.socket
                        })
                        .and_then(|agent| {
                            agent
                                .awaiting_reply()
                                .filter(|ask| {
                                    ask.question.trim() == request.body.trim()
                                        || request
                                            .decision
                                            .as_ref()
                                            .and_then(|d| d.needed.as_deref())
                                            .is_some_and(|text| text.trim() == ask.question.trim())
                                })
                                .map(|ask| ask.since)
                        })
                } else {
                    None
                };
                // A console represents the operator, so stamp the
                // pane it dispatches to. Agent-originated sends are
                // stamped from the sending execution surface.
                let anchor = if origin.console { &recipient } else { &sender };
                topology.stamp_request_metadata(anchor, &mut request);
                let mut provenance = collaboration_actor.provenance(&origin);
                provenance.owner = owner.map(Box::new);
                let sender_work = topology.durable_work(&sender);
                match collaboration
                    .create_watching(
                        Some(store),
                        sender,
                        recipient,
                        *request,
                        Some(provenance),
                        sender_work,
                        source_wait_since,
                    )
                    .await
                {
                    Ok(request) => Response::with_collaboration_request(request),
                    Err(error) => overlap_refusal(collaboration, store, error).await,
                }
            }
            Err(error) => Response::err(error.to_string()),
        };
        *pending_audit = Some(collaboration_audit_entry(
            collaboration_actor,
            audit_context,
            &response,
        ));
        response
    };
    Ok(Flow::Respond(response))
}

/// A refusal as this host's caller reads it: an overlap refusal names its
/// holder's recipient, status, age and liveness, so the operator can review
/// it (`tend msg hold`). Paired devices never get this text: the follow-up
/// relay reports a generic conflict.
async fn overlap_refusal(
    collaboration: &collaboration::CollaborationStore,
    store: &crate::state::Store,
    error: collaboration::CollaborationError,
) -> Response {
    let mut response = Response::collaboration_err(&error);
    if let collaboration::CollaborationError::PathOverlap { request_id, .. } = &error {
        if let Some(summary) = collaboration.hold_summary(request_id, store).await {
            response.error = Some(format!("{error}; {summary}"));
        }
    }
    response
}

async fn collaboration_turn_boundary_offer(
    ctx: &ServerCtx,
    conn: &mut Conn,
    turn: &mut Turn,
    body: RequestBody,
) -> Result<Flow, RuntimeError> {
    let store = &ctx.store;
    let backends = &ctx.backends;
    let collaboration = &ctx.collaboration;
    let collaboration_actor = &mut conn.collaboration_actor;
    let kind = &mut turn.kind;
    let RequestBody::CollaborationTurnBoundaryOffer {
        origin,
        event,
        max_requests,
        max_bytes,
        supports,
    } = body
    else {
        unreachable!("dispatch routed another request to collaboration_turn_boundary_offer")
    };
    let response = {
        *kind = "collaboration_turn_boundary_offer";
        collaboration_actor.observe_pane(backends).await;
        let topology = collaboration_participants(
            store,
            backends,
            collaboration,
            origin.agent_session_id.as_deref(),
            collaboration_actor.take_request_panes(),
        )
        .await;
        // Exact-session origins (a paneless Codex app-server hook)
        // resolve only to a live binding; no pane fallback.
        match topology.resolve_origin(&origin) {
            Ok(current) => match collaboration
                .offer_turn_boundary_with(&current, event, max_requests, max_bytes, &supports)
                .await
            {
                Ok(mut offers) => {
                    use crate::collaboration::turn_offer::{TurnBoundaryEvent, PARALLEL_PROMPT};
                    // Never displace a mailbox offer or start a new turn.
                    if event == TurnBoundaryEvent::PromptSubmit
                        && offers.is_empty()
                        && supports.iter().any(|s| s == PARALLEL_PROMPT)
                        && origin.agent_session_id.as_deref() == Some(&current.agent_session_id)
                        && store.parallel_prompt(&current.agent_session_id).await
                    {
                        offers.push(serde_json::json!({"offer": PARALLEL_PROMPT}));
                    }
                    Response::with_turn_boundary_offers(offers)
                }
                Err(error) => Response::err(error.to_string()),
            },
            Err(error) => Response::err(error.to_string()),
        }
    };
    Ok(Flow::Respond(response))
}

async fn collaboration_inbox(
    ctx: &ServerCtx,
    conn: &mut Conn,
    turn: &mut Turn,
    body: RequestBody,
) -> Result<Flow, RuntimeError> {
    let store = &ctx.store;
    let backends = &ctx.backends;
    let collaboration = &ctx.collaboration;
    let collaboration_actor = &mut conn.collaboration_actor;
    let kind = &mut turn.kind;
    let pending_audit = &mut turn.pending_audit;
    let RequestBody::CollaborationInbox {
        origin,
        request_id,
        limit,
    } = body
    else {
        unreachable!("dispatch routed another request to collaboration_inbox")
    };
    let response = {
        *kind = "collaboration_inbox";
        collaboration_actor.observe_pane(backends).await;
        let audit_context =
            CollaborationAuditContext::new(CollaborationAuditOperation::Inbox, origin.clone());
        let topology = collaboration_participants(
            store,
            backends,
            collaboration,
            origin.agent_session_id.as_deref(),
            collaboration_actor.take_request_panes(),
        )
        .await;
        let response = match topology.resolve_origin(&origin) {
            Ok(current) => match if let Some(id) = request_id.as_deref() {
                collaboration
                    .claim_by_id(&current, id)
                    .await
                    .map(|request| vec![request])
            } else if let Some(limit) = limit {
                collaboration.claim_for_limit(&current, limit).await
            } else {
                collaboration.claim_for(&current).await
            } {
                Ok(requests) => Response::with_collaboration_requests(requests),
                Err(error) => Response::err(error.to_string()),
            },
            Err(error) => Response::err(error.to_string()),
        };
        *pending_audit = Some(collaboration_audit_entry(
            collaboration_actor,
            audit_context,
            &response,
        ));
        response
    };
    Ok(Flow::Respond(response))
}

async fn collaboration_purpose(
    ctx: &ServerCtx,
    conn: &mut Conn,
    turn: &mut Turn,
    body: RequestBody,
) -> Result<Flow, RuntimeError> {
    let store = &ctx.store;
    let backends = &ctx.backends;
    let collaboration = &ctx.collaboration;
    let collaboration_actor = &mut conn.collaboration_actor;
    let kind = &mut turn.kind;
    let RequestBody::CollaborationPurpose { origin, purpose } = body else {
        unreachable!("dispatch routed another request to collaboration_purpose")
    };
    let response = {
        *kind = "collaboration_purpose";
        let topology = collaboration_participants(
            store,
            backends,
            collaboration,
            origin.agent_session_id.as_deref(),
            collaboration_actor.take_request_panes(),
        )
        .await;
        match topology.resolve_origin(&origin) {
            Ok(current) => match collaboration.set_purpose(&current, purpose).await {
                Ok(()) => Response::ok(),
                Err(error) => Response::err(error.to_string()),
            },
            Err(error) => Response::err(error.to_string()),
        }
    };
    Ok(Flow::Respond(response))
}

async fn collaboration_promote_purpose(
    ctx: &ServerCtx,
    conn: &mut Conn,
    turn: &mut Turn,
    body: RequestBody,
) -> Result<Flow, RuntimeError> {
    let store = &ctx.store;
    let backends = &ctx.backends;
    let collaboration = &ctx.collaboration;
    let collaboration_actor = &mut conn.collaboration_actor;
    let kind = &mut turn.kind;
    let pending_audit = &mut turn.pending_audit;
    let RequestBody::CollaborationPromotePurpose {
        session_ids,
        purpose,
    } = body
    else {
        unreachable!("dispatch routed another request to collaboration_promote_purpose")
    };
    let response = {
        *kind = "collaboration_promote_purpose";
        collaboration_actor.observe_pane(backends).await;
        let topology = collaboration_participants(
            store,
            backends,
            collaboration,
            None,
            collaboration_actor.take_request_panes(),
        )
        .await;
        let origin = CollaborationOrigin {
            exact_session: false,
            pane: collaboration_actor
                .observed_pane
                .clone()
                .unwrap_or_default(),
            socket: None,
            console: true,
            agent_session_id: None,
        };
        let mut audit_context =
            CollaborationAuditContext::new(CollaborationAuditOperation::PromotePurpose, origin);
        audit_context.target_sessions.clone_from(&session_ids);
        audit_context.purpose = Some(purpose);
        let response = match promote_purpose_targets(&topology, &session_ids) {
            Ok(targets) => match collaboration.set_purposes(&targets, purpose).await {
                Ok(()) => Response::ok(),
                Err(error) => Response::err(error.to_string()),
            },
            Err(error) => Response::err(error),
        };
        *pending_audit = Some(collaboration_audit_entry(
            collaboration_actor,
            audit_context,
            &response,
        ));
        response
    };
    Ok(Flow::Respond(response))
}

async fn collaboration_overview(
    ctx: &ServerCtx,
    conn: &mut Conn,
    turn: &mut Turn,
    body: RequestBody,
) -> Result<Flow, RuntimeError> {
    let store = &ctx.store;
    let backends = &ctx.backends;
    let collaboration = &ctx.collaboration;
    let collaboration_actor = &mut conn.collaboration_actor;
    let kind = &mut turn.kind;
    let RequestBody::CollaborationOverview { origin } = body else {
        unreachable!("dispatch routed another request to collaboration_overview")
    };
    let response = {
        *kind = "collaboration_overview";
        let topology = collaboration_participants(
            store,
            backends,
            collaboration,
            None,
            collaboration_actor.take_request_panes(),
        )
        .await;
        match topology.resolve_origin(&origin) {
            Ok(current) => match collaboration
                .overview_for(&current, &topology.participants)
                .await
            {
                Ok(overview) => {
                    let mut response = Response::ok();
                    response.collaboration_overview = Some(overview);
                    response
                }
                Err(error) => Response::err(error.to_string()),
            },
            Err(error) => Response::err(error.to_string()),
        }
    };
    Ok(Flow::Respond(response))
}

async fn collaboration_open_counts(
    ctx: &ServerCtx,
    conn: &mut Conn,
    turn: &mut Turn,
    body: RequestBody,
) -> Result<Flow, RuntimeError> {
    let store = &ctx.store;
    let backends = &ctx.backends;
    let collaboration = &ctx.collaboration;
    let collaboration_actor = &mut conn.collaboration_actor;
    let kind = &mut turn.kind;
    let pending_audit = &mut turn.pending_audit;
    let RequestBody::CollaborationOpenCounts { origin, scope } = body else {
        unreachable!("dispatch routed another request to collaboration_open_counts")
    };
    let response = {
        *kind = "collaboration_open_counts";
        collaboration_actor.observe_pane(backends).await;
        let mut audit_context =
            CollaborationAuditContext::new(CollaborationAuditOperation::Counts, origin.clone());
        audit_context.scope = Some(scope);
        audit_context.read_view = Some(collaboration::CollaborationReadView::Metadata);
        let topology = collaboration_participants(
            store,
            backends,
            collaboration,
            origin.agent_session_id.as_deref(),
            collaboration_actor.take_request_panes(),
        )
        .await;
        let response = match topology.resolve_origin(&origin) {
            Ok(current) => match collaboration.open_counts_for(&current, scope).await {
                Ok(counts) => {
                    let mut response = Response::ok();
                    response.collaboration_open_counts = Some(counts);
                    response.collaboration_scope = Some(scope);
                    response
                }
                Err(error) => Response::err(error.to_string()),
            },
            Err(error) => Response::err(error.to_string()),
        };
        *pending_audit = Some(collaboration_audit_entry(
            collaboration_actor,
            audit_context,
            &response,
        ));
        response
    };
    Ok(Flow::Respond(response))
}

async fn collaboration_mailbox_snapshot(
    ctx: &ServerCtx,
    conn: &mut Conn,
    turn: &mut Turn,
    body: RequestBody,
) -> Result<Flow, RuntimeError> {
    let store = &ctx.store;
    let backends = &ctx.backends;
    let collaboration = &ctx.collaboration;
    let collaboration_actor = &mut conn.collaboration_actor;
    let kind = &mut turn.kind;
    let pending_audit = &mut turn.pending_audit;
    let RequestBody::CollaborationMailboxSnapshot {
        origin,
        operator_only,
        if_unchanged,
    } = body
    else {
        unreachable!("dispatch routed another request to collaboration_mailbox_snapshot")
    };
    let response = {
        *kind = "collaboration_mailbox_snapshot";
        collaboration_actor.observe_pane(backends).await;
        let mut audit_context =
            CollaborationAuditContext::new(CollaborationAuditOperation::List, origin.clone());
        audit_context.mailbox = Some(RequestMailbox::All);
        audit_context.read_view = Some(collaboration::CollaborationReadView::Full);
        audit_context.query_limit = Some(crate::fleet::FLEET_MAILBOX_REQUEST_LIMIT);
        let topology = collaboration_participants(
            store,
            backends,
            collaboration,
            origin.agent_session_id.as_deref(),
            collaboration_actor.take_request_panes(),
        )
        .await;
        let response = async {
            if !origin.console {
                return Err(collaboration::CollaborationError::ScopeDenied);
            }
            let console = topology.resolve_origin(&origin)?;
            let agent = if operator_only {
                None
            } else {
                Some(topology.resolve_origin(&CollaborationOrigin {
                    console: false,
                    ..origin.clone()
                })?)
            };
            let snapshot = collaboration
                .mailbox_snapshot(&console, agent.as_ref(), if_unchanged.as_deref())
                .await?;
            let mut response = Response::ok();
            response.collaboration_mailbox_snapshot = Some(snapshot);
            Ok::<_, collaboration::CollaborationError>(response)
        }
        .await;
        let response = match response {
            Ok(response) => response,
            Err(error) => Response::err(error.to_string()),
        };
        *pending_audit = Some(collaboration_audit_entry(
            collaboration_actor,
            audit_context,
            &response,
        ));
        response
    };
    Ok(Flow::Respond(response))
}

#[allow(clippy::too_many_lines)] // one request, moved whole from the family match
async fn collaboration_list(
    ctx: &ServerCtx,
    conn: &mut Conn,
    turn: &mut Turn,
    body: RequestBody,
) -> Result<Flow, RuntimeError> {
    let store = &ctx.store;
    let backends = &ctx.backends;
    let collaboration = &ctx.collaboration;
    let collaboration_actor = &mut conn.collaboration_actor;
    let kind = &mut turn.kind;
    let pending_audit = &mut turn.pending_audit;
    let RequestBody::CollaborationList {
        mut origin,
        mailbox,
        mut scope,
        query,
        offset,
        metadata_only,
        view,
        auto_scope,
    } = body
    else {
        unreachable!("dispatch routed another request to collaboration_list")
    };
    let response = {
        *kind = "collaboration_list";
        collaboration_actor.observe_pane(backends).await;
        let mut audit_context =
            CollaborationAuditContext::new(CollaborationAuditOperation::List, origin.clone());
        audit_context.mailbox = Some(mailbox);
        audit_context.read_view = Some(if query.is_none() {
            collaboration::CollaborationReadView::Full
        } else if metadata_only {
            collaboration::CollaborationReadView::Metadata
        } else {
            view
        });
        audit_context.query_limit = query.as_ref().and_then(|q| q.limit);
        // Only the widened listings are worth a ledger line of
        // their own — a caller-scoped list is the norm and says
        // nothing about reach.
        audit_context.scope = (!matches!(scope, MailboxScope::Caller)).then_some(scope);
        let topology = collaboration_participants(
            store,
            backends,
            collaboration,
            origin.agent_session_id.as_deref(),
            collaboration_actor.take_request_panes(),
        )
        .await;
        let mut current = topology.resolve_origin(&origin);
        if auto_scope
            && matches!(scope, MailboxScope::Caller)
            && origin.agent_session_id.is_none()
            && matches!(
                current,
                Err(collaboration::CollaborationError::UnknownOrigin(_))
            )
        {
            origin.console = true;
            scope = MailboxScope::Room;
            current = topology.resolve_origin(&origin);
        }
        audit_context.represented_origin = origin.clone();
        audit_context.scope = (!matches!(scope, MailboxScope::Caller)).then_some(scope);
        let response = match current {
            Ok(current) if query.is_some() => {
                let query_ref = query.as_ref().expect("query present");
                let view = if metadata_only {
                    collaboration::CollaborationReadView::Metadata
                } else {
                    view
                };
                // Recovery states ride along only on the operator console's
                // whole-fleet, body-free page; every other read is unchanged.
                let recovery_eligible = current.console
                    && matches!(mailbox, RequestMailbox::All)
                    && matches!(scope, MailboxScope::All)
                    && view == collaboration::CollaborationReadView::Metadata
                    && !query_ref.hide_external;
                let result = if recovery_eligible {
                    collaboration
                        .operator_recovery_page(&current, query_ref, offset)
                        .await
                        .map(|(page, states)| (page, (!states.is_empty()).then_some(states)))
                } else {
                    collaboration
                        .query_for_offset(&current, mailbox, scope, query_ref, offset)
                        .await
                        .map(|page| (page, None))
                };
                match result {
                    Ok((mut page, recovery_states)) => {
                        for request in &mut page.requests {
                            collaboration.observe_undelivered(request);
                            view.apply(request);
                        }
                        let mut response = Response::ok();
                        response.collaboration_scope = Some(scope);
                        response.collaboration_byte_budget = query
                            .as_ref()
                            .and_then(collaboration::CollaborationQuery::byte_budget);
                        response.collaboration_page = Some(page);
                        response.collaboration_recovery_states = recovery_states;
                        response
                    }
                    Err(error) => Response::err(error.to_string()),
                }
            }
            Ok(current) => match collaboration.list_for(&current, mailbox, scope).await {
                Ok(mut requests) => {
                    for request in &mut requests {
                        collaboration.observe_undelivered(request);
                    }
                    Response::with_scoped_collaboration_requests(requests, scope)
                }
                Err(error) => Response::err(error.to_string()),
            },
            Err(error) => Response::err(error.to_string()),
        };
        *pending_audit = Some(collaboration_audit_entry(
            collaboration_actor,
            audit_context,
            &response,
        ));
        response
    };
    Ok(Flow::Respond(response))
}

async fn collaboration_update(
    ctx: &ServerCtx,
    conn: &mut Conn,
    turn: &mut Turn,
    body: RequestBody,
) -> Result<Flow, RuntimeError> {
    let store = &ctx.store;
    let backends = &ctx.backends;
    let collaboration = &ctx.collaboration;
    let collaboration_actor = &mut conn.collaboration_actor;
    let kind = &mut turn.kind;
    let pending_audit = &mut turn.pending_audit;
    let response_view = &mut turn.response_view;
    let RequestBody::CollaborationUpdate {
        origin,
        request_id,
        body,
        view,
    } = body
    else {
        unreachable!("dispatch routed another request to collaboration_update")
    };
    let response = {
        *response_view = view;
        *kind = "collaboration_update";
        collaboration_actor.observe_pane(backends).await;
        let mut audit_context =
            CollaborationAuditContext::new(CollaborationAuditOperation::Update, origin.clone());
        audit_context.request_id = Some(request_id.clone());
        audit_context.message_bytes = Some(body.len());
        let topology = collaboration_participants(
            store,
            backends,
            collaboration,
            origin.agent_session_id.as_deref(),
            collaboration_actor.take_request_panes(),
        )
        .await;
        let response = match topology.resolve_origin(&origin) {
            Ok(current) => {
                // An answer on a request that is with an external participant
                // leaves the Fleet: it is an outbound proposal for the
                // dashboard's relay (owner approval unless the engagement's
                // rules let it go), never a direct update.
                let external_target = collaboration
                    .peek_for(&current, &request_id)
                    .await
                    .ok()
                    .filter(|request| request.to.is_external());
                if let (Some(request), false) = (&external_target, current.console) {
                    // B's owner-answer identity is (request, question seq): the
                    // answer names the latest still-pending question update. If
                    // the external participant has posted no question, there is
                    // nothing to answer — say so rather than route an answer with
                    // no target.
                    let answers_seq = request
                        .updates
                        .iter()
                        .rev()
                        .find(|u| u.question)
                        .map(|u| u.sequence);
                    match answers_seq {
                        Some(answers_seq) => {
                            Box::pin(propose_external_answer(
                                collaboration,
                                &topology,
                                current,
                                request_id,
                                body,
                                answers_seq,
                            ))
                            .await
                        }
                        None => Response::err(
                            "this external request has no open question to answer; send progress with tend_update_request only when the participant asked",
                        ),
                    }
                } else {
                    match collaboration
                        .update_request(&current, &request_id, body)
                        .await
                    {
                        Ok(request) => Response::with_collaboration_request(request),
                        Err(error) => Response::err(error.to_string()),
                    }
                }
            }
            Err(error) => Response::err(error.to_string()),
        };
        *pending_audit = Some(collaboration_audit_entry(
            collaboration_actor,
            audit_context,
            &response,
        ));
        response
    };
    Ok(Flow::Respond(response))
}

async fn collaboration_reply(
    ctx: &ServerCtx,
    conn: &mut Conn,
    turn: &mut Turn,
    body: RequestBody,
) -> Result<Flow, RuntimeError> {
    let store = &ctx.store;
    let backends = &ctx.backends;
    let collaboration = &ctx.collaboration;
    let collaboration_actor = &mut conn.collaboration_actor;
    let kind = &mut turn.kind;
    let pending_audit = &mut turn.pending_audit;
    let response_view = &mut turn.response_view;
    let RequestBody::CollaborationReply {
        origin,
        request_id,
        status,
        body,
        artifacts,
        view,
        report,
        device,
    } = body
    else {
        unreachable!("dispatch routed another request to collaboration_reply")
    };
    let response = {
        *response_view = view;
        *kind = "collaboration_reply";
        collaboration_actor.observe_pane(backends).await;
        let mut audit_context =
            CollaborationAuditContext::new(CollaborationAuditOperation::Reply, origin.clone());
        audit_context.request_id = Some(request_id.clone());
        audit_context.status = Some(status);
        audit_context.message_bytes = Some(body.len());
        let topology = collaboration_participants(
            store,
            backends,
            collaboration,
            origin.agent_session_id.as_deref(),
            collaboration_actor.take_request_panes(),
        )
        .await;
        let response = match topology.resolve_origin(&origin) {
            Ok(current) => {
                if device {
                    // A paired device's answer, relayed: an external row is no
                    // such request, decided under the lock.
                    device_response(
                        collaboration
                            .reply_for_device(
                                &current,
                                &request_id,
                                status,
                                body,
                                report,
                                None,
                                None,
                                None,
                            )
                            .await,
                        &request_id,
                    )
                } else {
                    collaboration
                        .reply_with_report(&current, &request_id, status, body, artifacts, report)
                        .await
                        .map_or_else(
                            |error| Response::err(error.to_string()),
                            Response::with_collaboration_request,
                        )
                }
            }
            Err(error) => Response::err(error.to_string()),
        };
        *pending_audit = Some(collaboration_audit_entry(
            collaboration_actor,
            audit_context,
            &response,
        ));
        response
    };
    Ok(Flow::Respond(response))
}

/// `collaboration_reply_submitted` (`decision_submission_v1`): a person's
/// answer through the operator console, refused for anyone else.
async fn collaboration_reply_submitted(
    ctx: &ServerCtx,
    conn: &mut Conn,
    turn: &mut Turn,
    body: RequestBody,
) -> Result<Flow, RuntimeError> {
    let store = &ctx.store;
    let backends = &ctx.backends;
    let collaboration = &ctx.collaboration;
    let collaboration_actor = &mut conn.collaboration_actor;
    let RequestBody::CollaborationReplySubmitted {
        origin,
        request_id,
        status,
        body,
        generation,
        submission,
        device,
    } = body
    else {
        unreachable!("dispatch routed another request to collaboration_reply_submitted")
    };
    turn.kind = "collaboration_reply_submitted";
    collaboration_actor.observe_pane(backends).await;
    let mut audit_context =
        CollaborationAuditContext::new(CollaborationAuditOperation::Reply, origin.clone());
    audit_context.request_id = Some(request_id.clone());
    audit_context.status = Some(status);
    audit_context.message_bytes = Some(body.len());
    let topology = collaboration_participants(
        store,
        backends,
        collaboration,
        origin.agent_session_id.as_deref(),
        collaboration_actor.take_request_panes(),
    )
    .await;
    let response = match topology.resolve_origin(&origin) {
        Ok(current) => {
            if device {
                device_response(
                    collaboration
                        .reply_for_device(
                            &current,
                            &request_id,
                            status,
                            body,
                            None,
                            None,
                            generation,
                            Some(submission),
                        )
                        .await,
                    &request_id,
                )
            } else {
                collaboration
                    .reply_as_operator(
                        &current,
                        &request_id,
                        status,
                        body,
                        None,
                        generation,
                        Some(submission),
                    )
                    .await
                    .map_or_else(
                        |error| Response::err(error.to_string()),
                        Response::with_collaboration_request,
                    )
            }
        }
        Err(error) => Response::err(error.to_string()),
    };
    turn.pending_audit = Some(collaboration_audit_entry(
        collaboration_actor,
        audit_context,
        &response,
    ));
    Ok(Flow::Respond(response))
}

/// A paired device's collaboration response: every free-text field that is
/// one of tend's external wake prompts reads the placeholder
/// ([`crate::collaboration::hide_external_wake_value`]), then every text
/// loses this daemon's external row ids
/// ([`crate::collaboration::redact::redact_value`]). A
/// request that does not read back after that (only strings change, so it
/// never should) is answered as not found, never returned unclassified.
fn device_response(
    result: Result<CollaborationRequest, crate::collaboration::CollaborationError>,
    request_id: &str,
) -> Response {
    match result {
        Ok(request) => serde_json::to_value(&request)
            .ok()
            .and_then(|mut value| {
                crate::collaboration::hide_external_wake_value(&mut value);
                crate::collaboration::redact::redact_value(&mut value);
                serde_json::from_value(value).ok()
            })
            .map_or_else(
                || {
                    Response::err(
                        crate::collaboration::CollaborationError::NotFound(request_id.to_owned())
                            .to_string(),
                    )
                },
                Response::with_collaboration_request,
            ),
        // An error names only the id the caller asked for, as it would an
        // unknown one: redacting it would tell an external row apart.
        Err(error) => Response::err(error.to_string()),
    }
}

async fn observe_recipient(
    store: &crate::state::Store,
    collaboration: &collaboration::CollaborationStore,
    mut request: CollaborationRequest,
) -> CollaborationRequest {
    collaboration.observe_undelivered(&mut request);
    if !request.observes_execution() || request.to.socket.is_none() {
        return request;
    }
    let Some(agent) = store.by_session(&request.to.agent_session_id).await else {
        return request;
    };
    if agent.pane.as_deref() == Some(&request.to.pane)
        && agent.tmux_socket == request.to.socket
        && (agent.state != crate::event::AgentState::Working
            || (agent.working_unverified().is_none()
                && request.claimed_at.is_some_and(|claimed| {
                    agent.state_entered_at >= claimed
                        || agent.last_event_at.is_some_and(|event| event >= claimed)
                })))
    {
        request
            .execution_observation
            .get_or_insert_with(Default::default)
            .recipient_state = Some(agent.state);
    }
    request
}

async fn collaboration_get(
    ctx: &ServerCtx,
    conn: &mut Conn,
    turn: &mut Turn,
    body: RequestBody,
) -> Result<Flow, RuntimeError> {
    let store = &ctx.store;
    let backends = &ctx.backends;
    let collaboration = &ctx.collaboration;
    let collaboration_actor = &mut conn.collaboration_actor;
    let kind = &mut turn.kind;
    let pending_audit = &mut turn.pending_audit;
    let response_view = &mut turn.response_view;
    let RequestBody::CollaborationGet {
        origin,
        request_id,
        view,
    } = body
    else {
        unreachable!("dispatch routed another request to collaboration_get")
    };
    let response = {
        *response_view = view;
        *kind = "collaboration_get";
        collaboration_actor.observe_pane(backends).await;
        let mut audit_context =
            CollaborationAuditContext::new(CollaborationAuditOperation::Get, origin.clone());
        audit_context.request_id = Some(request_id.clone());
        let topology = collaboration_participants(
            store,
            backends,
            collaboration,
            origin.agent_session_id.as_deref(),
            collaboration_actor.take_request_panes(),
        )
        .await;
        let response = match topology.resolve_origin(&origin) {
            Ok(current) => match collaboration.get_for(&current, &request_id).await {
                Ok(request) => Response::with_collaboration_request(
                    observe_recipient(store, collaboration, request).await,
                ),
                Err(error) => Response::err(error.to_string()),
            },
            Err(error) => Response::err(error.to_string()),
        };
        *pending_audit = Some(collaboration_audit_entry(
            collaboration_actor,
            audit_context,
            &response,
        ));
        response
    };
    Ok(Flow::Respond(response))
}

async fn collaboration_peek(
    ctx: &ServerCtx,
    conn: &mut Conn,
    turn: &mut Turn,
    body: RequestBody,
) -> Result<Flow, RuntimeError> {
    let store = &ctx.store;
    let backends = &ctx.backends;
    let collaboration = &ctx.collaboration;
    let collaboration_actor = &mut conn.collaboration_actor;
    let kind = &mut turn.kind;
    let pending_audit = &mut turn.pending_audit;
    let response_view = &mut turn.response_view;
    let RequestBody::CollaborationPeek {
        origin,
        request_id,
        view,
        device,
    } = body
    else {
        unreachable!("dispatch routed another request to collaboration_peek")
    };
    let response = {
        *response_view = view;
        *kind = "collaboration_peek";
        collaboration_actor.observe_pane(backends).await;
        let mut audit_context =
            CollaborationAuditContext::new(CollaborationAuditOperation::Peek, origin.clone());
        audit_context.request_id = Some(request_id.clone());
        let topology = collaboration_participants(
            store,
            backends,
            collaboration,
            origin.agent_session_id.as_deref(),
            collaboration_actor.take_request_panes(),
        )
        .await;
        // A device's read: an external row reads exactly as an unknown id
        // (the store checks under its lock); what is returned is classified
        // here ([`device_response`]).
        let response = match topology.resolve_origin(&origin) {
            Ok(current) if device => {
                let read = match collaboration.peek_for_device(&current, &request_id).await {
                    Ok(request) => Ok(observe_recipient(store, collaboration, request).await),
                    Err(error) => Err(error),
                };
                device_response(read, &request_id)
            }
            Ok(current) => match collaboration.peek_for(&current, &request_id).await {
                Ok(request) => Response::with_collaboration_request(
                    observe_recipient(store, collaboration, request).await,
                ),
                Err(error) => Response::err(error.to_string()),
            },
            Err(error) => Response::err(error.to_string()),
        };
        *pending_audit = Some(collaboration_audit_entry(
            collaboration_actor,
            audit_context,
            &response,
        ));
        response
    };
    Ok(Flow::Respond(response))
}

async fn collaboration_wait(
    ctx: &ServerCtx,
    conn: &mut Conn,
    turn: &mut Turn,
    body: RequestBody,
) -> Result<Flow, RuntimeError> {
    let store = &ctx.store;
    let backends = &ctx.backends;
    let collaboration = &ctx.collaboration;
    let stopping = &mut conn.stopping;
    let collaboration_actor = &mut conn.collaboration_actor;
    let kind = &mut turn.kind;
    let pending_audit = &mut turn.pending_audit;
    let response_view = &mut turn.response_view;
    let RequestBody::CollaborationWait {
        origin,
        request_id,
        timeout_secs,
        view,
    } = body
    else {
        unreachable!("dispatch routed another request to collaboration_wait")
    };
    let response = {
        *response_view = view;
        *kind = "collaboration_wait";
        collaboration_actor.observe_pane(backends).await;
        let mut audit_context =
            CollaborationAuditContext::new(CollaborationAuditOperation::Wait, origin.clone());
        audit_context.request_id = Some(request_id.clone());
        let topology = collaboration_participants(
            store,
            backends,
            collaboration,
            origin.agent_session_id.as_deref(),
            collaboration_actor.take_request_panes(),
        )
        .await;
        let timeout = Duration::from_secs(timeout_secs.clamp(1, MAX_COLLABORATION_WAIT_SECS));
        let response = match topology.resolve_origin(&origin) {
            // A send to an external participant that may still wait for the
            // owner: it has an outbound id before it has a request id.
            Ok(current) if request_id.starts_with(crate::collaboration::OUTBOUND_ID_PREFIX) => {
                match Box::pin(until_server_shutdown(
                    stopping,
                    collaboration.wait_for_outbound(&current, &request_id, timeout),
                ))
                .await
                {
                    Some(Ok(crate::collaboration::OutboundWait::Request(request))) => {
                        Response::with_collaboration_request(
                            observe_recipient(store, collaboration, *request).await,
                        )
                    }
                    Some(Ok(crate::collaboration::OutboundWait::Receipt(receipt))) => {
                        Response::with_external_outbound(receipt)
                    }
                    Some(Err(error)) => Response::err(error),
                    None => Response::restarting(),
                }
            }
            // A read-only long poll may be cut short by shutdown,
            // but it is still answered before the drain deadline:
            // aborting it closed the socket with no reply, which
            // clients read as a broken response.
            Ok(current) => match Box::pin(until_server_shutdown(
                stopping,
                collaboration.wait_for_terminal(&current, &request_id, timeout),
            ))
            .await
            {
                Some(Ok(request)) => Response::with_collaboration_request(
                    observe_recipient(store, collaboration, request).await,
                ),
                Some(Err(error)) => Response::err(error.to_string()),
                None => Response::restarting(),
            },
            Err(error) => Response::err(error.to_string()),
        };
        *pending_audit = Some(collaboration_audit_entry(
            collaboration_actor,
            audit_context,
            &response,
        ));
        response
    };
    Ok(Flow::Respond(response))
}

async fn collaboration_health(
    ctx: &ServerCtx,
    _conn: &mut Conn,
    turn: &mut Turn,
    body: RequestBody,
) -> Result<Flow, RuntimeError> {
    let store = &ctx.store;
    let backends = &ctx.backends;
    let collaboration = &ctx.collaboration;
    let agent_directory = &ctx.agent_directory;
    let kind = &mut turn.kind;
    let RequestBody::CollaborationHealth = body else {
        unreachable!("dispatch routed another request to collaboration_health")
    };
    let response = {
        *kind = "collaboration_health";
        match collaboration.health().await {
            Ok(mut health) => {
                let configured = backends.iter().map(|b| b.kind()).collect::<Vec<_>>();
                health.synthetic_agents =
                    store.synthetic_health(agent_directory, &configured).await;
                let mut response = Response::ok();
                response.collaboration_health = Some(health);
                response
            }
            Err(error) => Response::err(error.to_string()),
        }
    };
    Ok(Flow::Respond(response))
}

async fn collaboration_expire(
    ctx: &ServerCtx,
    _conn: &mut Conn,
    turn: &mut Turn,
    body: RequestBody,
) -> Result<Flow, RuntimeError> {
    let collaboration = &ctx.collaboration;
    let kind = &mut turn.kind;
    let (RequestBody::CollaborationExpire {
        older_than_secs,
        dry_run,
        quiet_only,
        request_id,
    }
    | RequestBody::CollaborationExpireFiltered {
        older_than_secs,
        dry_run,
        quiet_only,
        request_id,
    }) = body
    else {
        unreachable!("dispatch routed another request to collaboration_expire")
    };
    let response = {
        *kind = "collaboration_expire";
        let age = time::Duration::seconds(i64::try_from(older_than_secs).unwrap_or(i64::MAX));
        let cutoff = time::OffsetDateTime::now_utc()
            .checked_sub(age)
            .unwrap_or(time::OffsetDateTime::UNIX_EPOCH);
        match collaboration
            .expire_queued_filtered(cutoff, dry_run, quiet_only, request_id.as_deref())
            .await
        {
            Ok(requests) => Response::with_collaboration_requests(requests),
            Err(error) => Response::err(error.to_string()),
        }
    };
    Ok(Flow::Respond(response))
}

async fn collaboration_expire_summary(
    ctx: &ServerCtx,
    _conn: &mut Conn,
    turn: &mut Turn,
    body: RequestBody,
) -> Result<Flow, RuntimeError> {
    let collaboration = &ctx.collaboration;
    let kind = &mut turn.kind;
    let RequestBody::CollaborationExpireSummary {
        older_than_secs,
        dry_run,
        quiet_only,
        request_id,
    } = body
    else {
        unreachable!("dispatch routed another request to collaboration_expire_summary")
    };
    let response = {
        *kind = "collaboration_expire_summary";
        let age = time::Duration::seconds(i64::try_from(older_than_secs).unwrap_or(i64::MAX));
        let cutoff = time::OffsetDateTime::now_utc()
            .checked_sub(age)
            .unwrap_or(time::OffsetDateTime::UNIX_EPOCH);
        match collaboration
            .expire_queued_filtered(cutoff, dry_run, quiet_only, request_id.as_deref())
            .await
        {
            Ok(requests) => {
                let mut response = Response::ok();
                response.collaboration_expire_summary =
                    Some(collaboration::ExpireSummary::from_requests_keyed(&requests));
                response
            }
            Err(error) => Response::err(error.to_string()),
        }
    };
    Ok(Flow::Respond(response))
}

async fn collaboration_expire_quiet_group(
    ctx: &ServerCtx,
    _conn: &mut Conn,
    turn: &mut Turn,
    body: RequestBody,
) -> Result<Flow, RuntimeError> {
    let RequestBody::CollaborationExpireQuietGroup {
        older_than_secs,
        recipient_key,
        request_ids,
    } = body
    else {
        unreachable!("dispatch routed another request to collaboration_expire_quiet_group")
    };
    turn.kind = "collaboration_expire_quiet_group";
    let response = match ctx
        .collaboration
        .expire_quiet_group(older_than_secs, &recipient_key, &request_ids)
        .await
    {
        Ok(requests) => {
            let mut response = Response::ok();
            response.collaboration_expire_summary =
                Some(collaboration::ExpireSummary::from_requests(&requests));
            response
        }
        Err(error) => Response::err(error.to_string()),
    };
    Ok(Flow::Respond(response))
}

async fn collaboration_retire(
    ctx: &ServerCtx,
    conn: &mut Conn,
    turn: &mut Turn,
    body: RequestBody,
) -> Result<Flow, RuntimeError> {
    let collaboration = &ctx.collaboration;
    let collaboration_actor = &mut conn.collaboration_actor;
    let kind = &mut turn.kind;
    let pending_audit = &mut turn.pending_audit;
    let RequestBody::CollaborationRetire {
        origin,
        request_id,
        reason,
        evidence,
        dry_run,
    } = body
    else {
        unreachable!("dispatch routed another request to collaboration_retire")
    };
    let response = {
        *kind = "collaboration_retire";
        let mut audit_context =
            CollaborationAuditContext::new(CollaborationAuditOperation::Retire, origin.clone());
        audit_context.request_id = Some(request_id.clone());
        let response =
            if !origin.console || origin.agent_session_id.is_some() || origin.exact_session {
                Response::err("retirement requires an explicit operator console origin")
            } else {
                match collaboration
                    .retire_request_by_operator(&request_id, &reason, &evidence, dry_run)
                    .await
                {
                    Ok(request) => Response::with_collaboration_request(request),
                    Err(error) => Response::err(error.to_string()),
                }
            };
        *pending_audit = Some(collaboration_audit_entry(
            collaboration_actor,
            audit_context,
            &response,
        ));
        response
    };
    Ok(Flow::Respond(response))
}

/// `tend msg hold` and `tend msg release-hold`: this host's operator only.
async fn collaboration_hold(
    ctx: &ServerCtx,
    conn: &mut Conn,
    turn: &mut Turn,
    body: RequestBody,
) -> Result<Flow, RuntimeError> {
    let operator = |origin: &CollaborationOrigin| {
        origin.console && origin.agent_session_id.is_none() && !origin.exact_session
    };
    let response = match body {
        RequestBody::CollaborationHoldReview { origin, request_id } => {
            turn.kind = "collaboration_hold_review";
            if operator(&origin) {
                match ctx.collaboration.review_hold(&request_id, &ctx.store).await {
                    Ok(review) => {
                        let mut response = Response::ok();
                        response.collaboration_hold = Some(review);
                        response
                    }
                    Err(error) => Response::err(error.to_string()),
                }
            } else {
                Response::err("reviewing a hold requires an explicit operator console origin")
            }
        }
        RequestBody::CollaborationHoldList {
            origin,
            older_than_secs,
        } => {
            turn.kind = "collaboration_hold_list";
            if operator(&origin) {
                match ctx
                    .collaboration
                    .stale_holds(older_than_secs, &ctx.store)
                    .await
                {
                    Ok(holds) => {
                        let mut response = Response::ok();
                        response.collaboration_holds = Some(holds);
                        response
                    }
                    Err(error) => Response::err(error.to_string()),
                }
            } else {
                Response::err("listing holds requires an explicit operator console origin")
            }
        }
        RequestBody::CollaborationHoldRelease {
            origin,
            request_id,
            reason,
            evidence,
            revision,
            dry_run,
        } => {
            turn.kind = "collaboration_hold_release";
            let mut audit_context = CollaborationAuditContext::new(
                CollaborationAuditOperation::ReleaseHold,
                origin.clone(),
            );
            audit_context.request_id = Some(request_id.clone());
            let response = if operator(&origin) {
                match ctx
                    .collaboration
                    .release_hold(
                        &request_id,
                        &reason,
                        &evidence,
                        revision.as_deref(),
                        &ctx.store,
                        dry_run,
                    )
                    .await
                {
                    Ok((request, review)) => {
                        let mut response = Response::with_collaboration_request(request);
                        response.collaboration_hold = Some(review);
                        response
                    }
                    Err(error) => Response::err(error.to_string()),
                }
            } else {
                Response::err("releasing a hold requires an explicit operator console origin")
            };
            turn.pending_audit = Some(collaboration_audit_entry(
                &conn.collaboration_actor,
                audit_context,
                &response,
            ));
            response
        }
        _ => unreachable!("dispatch routed another request to collaboration_hold"),
    };
    Ok(Flow::Respond(response))
}

/// `tend msg close-orphans`: this host's operator only.
async fn collaboration_close_orphans(
    ctx: &ServerCtx,
    conn: &mut Conn,
    turn: &mut Turn,
    body: RequestBody,
) -> Result<Flow, RuntimeError> {
    use collaboration::orphan_reports::{HostView, SessionHistory};
    let RequestBody::CollaborationCloseOrphans {
        origin,
        older_than_secs,
        reason,
        revision,
        dry_run,
    } = body
    else {
        unreachable!("dispatch routed another request to collaboration_close_orphans")
    };
    turn.kind = "collaboration_close_orphans";
    let audit_context =
        CollaborationAuditContext::new(CollaborationAuditOperation::CloseOrphans, origin.clone());
    let commit = match (dry_run, reason.as_deref(), revision.as_deref()) {
        (true, _, _) => Ok(None),
        (false, Some(reason), Some(revision)) => Ok(Some((reason, revision))),
        (false, _, _) => Err("closing needs a reason and the revision a preview returned"),
    };
    let response = if !origin.console || origin.agent_session_id.is_some() || origin.exact_session {
        Response::err("closing orphaned reports requires an explicit operator console origin")
    } else {
        match commit {
            Err(error) => Response::err(error),
            Ok(commit) => {
                let topology = collaboration_participants(
                    &ctx.store,
                    &ctx.backends,
                    &ctx.collaboration,
                    None,
                    None,
                )
                .await;
                let history = match &ctx.activity_path {
                    Some(path) => SessionHistory::read(path).await,
                    None => None,
                };
                match ctx
                    .collaboration
                    .close_orphans(
                        older_than_secs,
                        commit,
                        &ctx.store,
                        HostView {
                            participants: &topology.participants,
                            panes: &topology.panes,
                            history: history.as_ref(),
                        },
                    )
                    .await
                {
                    Ok(orphans) => {
                        let mut response = Response::ok();
                        response.collaboration_orphans = Some(orphans);
                        response
                    }
                    Err(error) => Response::err(error.to_string()),
                }
            }
        }
    };
    turn.pending_audit = Some(collaboration_audit_entry(
        &conn.collaboration_actor,
        audit_context,
        &response,
    ));
    Ok(Flow::Respond(response))
}

async fn collaboration_cancel(
    ctx: &ServerCtx,
    conn: &mut Conn,
    turn: &mut Turn,
    body: RequestBody,
) -> Result<Flow, RuntimeError> {
    let store = &ctx.store;
    let backends = &ctx.backends;
    let collaboration = &ctx.collaboration;
    let collaboration_actor = &mut conn.collaboration_actor;
    let kind = &mut turn.kind;
    let pending_audit = &mut turn.pending_audit;
    let response_view = &mut turn.response_view;
    let RequestBody::CollaborationCancel {
        origin,
        request_id,
        view,
        sender,
    } = body
    else {
        unreachable!("dispatch routed another request to collaboration_cancel")
    };
    let response = {
        *response_view = view;
        *kind = "collaboration_cancel";
        collaboration_actor.observe_pane(backends).await;
        let mut audit_context =
            CollaborationAuditContext::new(CollaborationAuditOperation::Cancel, origin.clone());
        audit_context.request_id = Some(request_id.clone());
        let topology = collaboration_participants(
            store,
            backends,
            collaboration,
            origin.agent_session_id.as_deref(),
            collaboration_actor.take_request_panes(),
        )
        .await;
        let response = match topology.resolve_origin(&origin) {
            Ok(current) => {
                match cancel_request(ctx, &current, &request_id, sender.as_ref()).await {
                    Ok(request) => Response::with_collaboration_request(request),
                    Err(error) => Response::err(error.to_string()),
                }
            }
            Err(error) => Response::err(error.to_string()),
        };
        *pending_audit = Some(collaboration_audit_entry(
            collaboration_actor,
            audit_context,
            &response,
        ));
        response
    };
    Ok(Flow::Respond(response))
}

/// The plain cancel, or the sender's own ([`collaboration::sender_cancel`]).
/// The recipient's session is read first, outside the mailbox's lock, and
/// only for a request whose text was typed there.
async fn cancel_request(
    ctx: &ServerCtx,
    caller: &collaboration::Participant,
    request_id: &str,
    sender: Option<&collaboration::sender_cancel::SenderCancel>,
) -> Result<CollaborationRequest, collaboration::CollaborationError> {
    use collaboration::sender_cancel::RecipientEvidence;
    let mailbox = &ctx.collaboration;
    let Some(sender) = sender else {
        return mailbox.cancel_for(caller, request_id).await;
    };
    let seen = match mailbox.typed_recipient(request_id).await {
        Some(recipient) if sender.duplicate_of.is_some() => {
            Box::pin(RecipientEvidence::read(
                &recipient,
                &ctx.backends,
                ctx.started_at,
                ctx.hook_spool.clone(),
            ))
            .await
        }
        _ => RecipientEvidence::default(),
    };
    mailbox
        .cancel_by_sender(caller, request_id, sender, seen, &ctx.store)
        .await
}

async fn collaboration_withdraw_reply_wakes(
    ctx: &ServerCtx,
    conn: &mut Conn,
    turn: &mut Turn,
    body: RequestBody,
) -> Result<Flow, RuntimeError> {
    let store = &ctx.store;
    let backends = &ctx.backends;
    let collaboration = &ctx.collaboration;
    let collaboration_actor = &mut conn.collaboration_actor;
    let kind = &mut turn.kind;
    let pending_audit = &mut turn.pending_audit;
    let RequestBody::CollaborationWithdrawReplyWakes {
        origin,
        request_ids,
    } = body
    else {
        unreachable!("dispatch routed another request to collaboration_withdraw_reply_wakes")
    };
    let response = {
        *kind = "collaboration_withdraw_reply_wakes";
        collaboration_actor.observe_pane(backends).await;
        let mut audit_context = CollaborationAuditContext::new(
            CollaborationAuditOperation::WithdrawReplyWakes,
            origin.clone(),
        );
        audit_context.request_id = request_ids.first().cloned();
        let topology = collaboration_participants(
            store,
            backends,
            collaboration,
            origin.agent_session_id.as_deref(),
            collaboration_actor.take_request_panes(),
        )
        .await;
        let response = match topology.resolve_origin(&origin) {
            Ok(current) => match collaboration
                .withdraw_reply_wakes(&current, &request_ids)
                .await
            {
                Ok(requests) => Response::with_collaboration_requests(requests),
                Err(error) => Response::err(error.to_string()),
            },
            Err(error) => Response::err(error.to_string()),
        };
        *pending_audit = Some(collaboration_audit_entry(
            collaboration_actor,
            audit_context,
            &response,
        ));
        response
    };
    Ok(Flow::Respond(response))
}

/// Read-only inspection of an external participant's event feed over the socket
/// (`external_participant_v1`). This is the *only* external operation on the
/// socket: it never mutates. The mutating external operations live solely as
/// the in-process [`crate::collaboration::CollaborationStore`] API the dashboard
/// calls after the owner-approval gate — exposing them on the socket would let
/// any local process that merely declares a console origin bypass that gate.
/// Like other operator-console-level reads, it requires an explicit, un-pinned
/// console origin and a valid external endpoint.
async fn external_events_op(
    ctx: &ServerCtx,
    conn: &mut Conn,
    turn: &mut Turn,
    body: RequestBody,
) -> Result<Flow, RuntimeError> {
    use crate::collaboration::Participant;
    let collaboration = &ctx.collaboration;
    let collaboration_actor = &mut conn.collaboration_actor;
    let kind = &mut turn.kind;
    let pending_audit = &mut turn.pending_audit;
    let RequestBody::ExternalEvents {
        origin,
        endpoint,
        after,
        limit,
    } = body
    else {
        unreachable!("dispatch routed another request to external_events_op")
    };
    *kind = "external_events";
    let audit_context =
        CollaborationAuditContext::new(CollaborationAuditOperation::ExternalEvents, origin.clone());
    let response = if !origin.console || origin.agent_session_id.is_some() || origin.exact_session {
        Response::err("external endpoint inspection requires an explicit operator console origin")
    } else {
        let to = Participant::external(endpoint.participant_id, endpoint.engagement_id);
        match collaboration
            .external_events(&to, after, limit.unwrap_or(256))
            .await
        {
            Ok(events) => Response::with_external_events(events),
            Err(error) => Response::err(error.to_string()),
        }
    };
    *pending_audit = Some(collaboration_audit_entry(
        collaboration_actor,
        audit_context,
        &response,
    ));
    Ok(Flow::Respond(response))
}

/// A pane agent's answer on an external request: hand it to the outbound
/// relay. Refused (nothing appended) when no relay is serving.
async fn propose_external_answer(
    collaboration: &crate::collaboration::CollaborationStore,
    topology: &crate::ipc::topology::CollaborationTopology,
    sender: crate::collaboration::Participant,
    request_id: String,
    body: String,
    answers_seq: u64,
) -> Response {
    let Some(relay) = collaboration.external_outbound() else {
        return Response::err(
            "this request is with an external participant; answers go out through the dashboard's outbound relay, which is not running",
        );
    };
    let Some((workspace_id, work_id)) = topology.durable_work(&sender) else {
        return Response::err("answering an external participant needs a pane in a Work");
    };
    let proposal = crate::collaboration::ExternalProposal {
        from: sender,
        workspace_id,
        work_id,
        kind: crate::collaboration::ExternalProposalKind::Answer {
            request_id,
            body,
            answers_seq,
        },
    };
    match relay.propose(proposal).await {
        // Not an update: say plainly what happened instead, so the agent does
        // not believe its text reached the participant when it waits for the
        // owner.
        Ok(receipt) => Response::err(format!(
            "not appended directly: the request is with an external participant, so your answer is outbound. {}",
            receipt
                .get("message")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("It was routed through the outbound relay.")
        )),
        Err(error) => Response::err(error),
    }
}

/// `external_propose`: a pane agent's assignment for an external participant
/// by name, routed through the dashboard's outbound relay.
async fn external_propose(
    ctx: &ServerCtx,
    conn: &mut Conn,
    turn: &mut Turn,
    body: RequestBody,
) -> Result<Flow, RuntimeError> {
    let RequestBody::ExternalPropose {
        origin,
        recipient,
        request,
    } = body
    else {
        unreachable!("dispatch routed another request to external_propose")
    };
    let collaboration = &ctx.collaboration;
    let collaboration_actor = &mut conn.collaboration_actor;
    turn.kind = "external_propose";
    collaboration_actor.observe_pane(&ctx.backends).await;
    let mut audit_context = CollaborationAuditContext::new(
        CollaborationAuditOperation::ExternalPropose,
        origin.clone(),
    );
    audit_context.target = Some(recipient.clone());
    audit_context.message_bytes = Some(request.body.len());
    let topology = collaboration_participants(
        &ctx.store,
        &ctx.backends,
        collaboration,
        origin.agent_session_id.as_deref(),
        collaboration_actor.take_request_panes(),
    )
    .await;
    let response = match topology.resolve_origin(&origin) {
        Ok(sender) if sender.console || sender.is_external() => {
            Response::err("external_propose is for a local agent in a Work; the owner uses `tend external assign`")
        }
        Ok(sender) => match (
            collaboration.external_outbound(),
            topology.durable_work(&sender),
        ) {
            // Neither says whether such a participant exists.
            (None, _) => Response::err(format!(
                "{}no dashboard on this host serves external participants.",
                crate::collaboration::NOT_CALLABLE_HERE
            )),
            (Some(_), None) => Response::err(format!(
                "{}this pane is in no Work that Tend manages. Call from an agent started in a Work (tend_start_work, or `tend work up`).",
                crate::collaboration::NOT_CALLABLE_HERE
            )),
            (Some(relay), Some((workspace_id, work_id))) => {
                let proposal = crate::collaboration::ExternalProposal {
                    from: sender,
                    workspace_id,
                    work_id,
                    kind: crate::collaboration::ExternalProposalKind::Assign {
                        recipient: recipient.trim_start_matches('@').to_owned(),
                        request,
                    },
                };
                match relay.propose(proposal).await {
                    Ok(receipt) => Response::with_external_outbound(receipt),
                    Err(error) => Response::err(error),
                }
            }
        },
        Err(error) => Response::err(error.to_string()),
    };
    turn.pending_audit = Some(collaboration_audit_entry(
        collaboration_actor,
        audit_context,
        &response,
    ));
    Ok(Flow::Respond(response))
}
