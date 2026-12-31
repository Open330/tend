//! Requests that take over the connection as a stream.

#![allow(clippy::wildcard_imports)] // the arms name the IPC module's items as `dispatch.rs` does

use super::*;

/// Whether `body` hands the connection to a streaming pump.
pub(super) fn takes_over(body: &RequestBody) -> bool {
    matches!(
        body,
        RequestBody::ProviderPermissionWait { .. }
            | RequestBody::PipelineSubscribe
            | RequestBody::FleetSubscribe { .. }
            | RequestBody::AskSubscribe
            | RequestBody::CollaborationSubscribe { .. }
            | RequestBody::DecisionSubscribe
            | RequestBody::SubscribeAgentChanges
            | RequestBody::Subscribe { .. }
    )
}

#[allow(clippy::too_many_lines)] // one match arm per streaming request
pub(super) async fn takeover(
    ctx: &ServerCtx,
    conn: Conn,
    mut writer: WriteHalf,
    started: Instant,
    body: RequestBody,
) -> Result<(), RuntimeError> {
    if let RequestBody::ProviderPermissionWait {
        agent,
        tool,
        detail,
    } = body
    {
        return Box::pin(provider_permission(ctx, conn, writer, agent, tool, detail)).await;
    }
    let store = &ctx.store;
    let collaboration = &ctx.collaboration;
    let ask = &ctx.ask;
    let fleet = &ctx.fleet;
    let pipeline_runs = &ctx.pipeline_runs;
    let Conn {
        mut stopping,
        negotiated,
        ..
    } = conn;
    let kind: &'static str;
    match body {
        RequestBody::PipelineSubscribe => {
            let changes = pipeline_runs.subscribe();
            let stream_proto = negotiated.unwrap_or(PROTOCOL_VERSION);
            let ack_bytes = encode_line(&Response::ok(), stream_proto)?;
            if !write_subscription_ack(&mut writer, &ack_bytes, &mut stopping).await? {
                return Ok(());
            }
            return until_server_shutdown(
                &mut stopping,
                stream_revision_updates(writer, changes, stream_proto),
            )
            .await
            .unwrap_or(Ok(()));
        }
        RequestBody::FleetSubscribe { selector } => {
            kind = "fleet_subscribe";
            let Some(fleet) = &fleet else {
                let response = Response::err("fleet is not enabled in tendd");
                let bytes = encode_line(&response, negotiated.unwrap_or(PROTOCOL_VERSION))?;
                let _ = write_line_or_closed(&mut writer, &bytes).await?;
                return Ok(());
            };
            let selector = match selector
                .as_deref()
                .map(str::parse::<LabelSelector>)
                .transpose()
            {
                Ok(selector) => selector,
                Err(error) => {
                    let response = Response::err(format!("invalid label selector: {error}"));
                    let bytes = encode_line(&response, negotiated.unwrap_or(PROTOCOL_VERSION))?;
                    let _ = write_line_or_closed(&mut writer, &bytes).await?;
                    return Ok(());
                }
            };
            // Subscribe before observing the initial membership and
            // before ACK. The client fetches a fresh snapshot after
            // ACK, so every mutation is represented either there or
            // in this already-live receiver (duplicates are harmless).
            let updates = fleet.store.subscribe();
            let visible_hosts = fleet
                .store
                .snapshot_selected(selector.as_ref())
                .await
                .hosts
                .into_iter()
                .map(|host| host.alias)
                .collect::<HashSet<_>>();
            let stream_proto = negotiated.unwrap_or(PROTOCOL_VERSION);
            let ack_bytes = encode_line(&Response::ok(), stream_proto)?;
            if !write_subscription_ack(&mut writer, &ack_bytes, &mut stopping).await? {
                return Ok(());
            }
            tracing::debug!(
                elapsed_us = u64::try_from(started.elapsed().as_micros()).unwrap_or(u64::MAX),
                kind,
                "ipc.handle (fleet stream takeover)",
            );
            return until_server_shutdown(
                &mut stopping,
                stream_fleet_updates(
                    writer,
                    fleet.store.clone(),
                    updates,
                    stream_proto,
                    selector,
                    visible_hosts,
                ),
            )
            .await
            .unwrap_or(Ok(()));
        }
        RequestBody::AskSubscribe => {
            let changes = ask.subscribe();
            let stream_proto = negotiated.unwrap_or(PROTOCOL_VERSION);
            let ack_bytes = encode_line(&Response::ok(), stream_proto)?;
            if !write_subscription_ack(&mut writer, &ack_bytes, &mut stopping).await? {
                return Ok(());
            }
            return until_server_shutdown(
                &mut stopping,
                stream_revision_updates(writer, changes, stream_proto),
            )
            .await
            .unwrap_or(Ok(()));
        }
        RequestBody::CollaborationSubscribe { requests_only } => {
            kind = "collaboration_subscribe";
            let changes = collaboration.subscribe();
            // Capture before ACK: a mutation after this baseline stays dirty,
            // even when it races the caller's first history snapshot.
            let mut request_revision = collaboration.request_revision();
            let request_store = collaboration.clone();
            let stream_proto = negotiated.unwrap_or(PROTOCOL_VERSION);
            let ack_bytes = encode_line(&Response::ok(), stream_proto)?;
            if !write_subscription_ack(&mut writer, &ack_bytes, &mut stopping).await? {
                return Ok(());
            }
            tracing::debug!(
                elapsed_us = u64::try_from(started.elapsed().as_micros()).unwrap_or(u64::MAX),
                kind,
                "ipc.handle (collaboration stream takeover)",
            );
            return until_server_shutdown(
                &mut stopping,
                stream_revision_updates_filtered(writer, changes, stream_proto, move || {
                    let current = request_store.request_revision();
                    let dirty = current != request_revision;
                    request_revision = current;
                    !requests_only || dirty
                }),
            )
            .await
            .unwrap_or(Ok(()));
        }
        RequestBody::DecisionSubscribe => {
            kind = "decision_subscribe";
            // Arm both receivers before ACK: a change after it is either in
            // the caller's first queue read or delivered as an update.
            let mailbox = collaboration.subscribe();
            let reviews = ctx.reviews.subscribe();
            let stream_proto = negotiated.unwrap_or(PROTOCOL_VERSION);
            let ack_bytes = encode_line(&Response::ok(), stream_proto)?;
            if !write_subscription_ack(&mut writer, &ack_bytes, &mut stopping).await? {
                return Ok(());
            }
            tracing::debug!(
                elapsed_us = u64::try_from(started.elapsed().as_micros()).unwrap_or(u64::MAX),
                kind,
                "ipc.handle (decision stream takeover)",
            );
            return until_server_shutdown(
                &mut stopping,
                stream_decision_updates(writer, mailbox, reviews, stream_proto),
            )
            .await
            .unwrap_or(Ok(()));
        }
        RequestBody::SubscribeAgentChanges => {
            let protocol = negotiated.unwrap_or(PROTOCOL_VERSION);
            let changes = store.subscribe_changes();
            let ack_line = encode_line(&Response::ok(), protocol)?;
            if !write_subscription_ack(&mut writer, &ack_line, &mut stopping).await? {
                return Ok(());
            }
            return until_server_shutdown(
                &mut stopping,
                stream_agent_changes(writer, changes, protocol),
            )
            .await
            .unwrap_or(Ok(()));
        }
        RequestBody::Subscribe {
            lagged_markers,
            public_omissions,
        } => {
            kind = "subscribe";
            let stream_proto = negotiated.unwrap_or(PROTOCOL_VERSION);
            // Arm the receiver before acknowledging the subscription.
            // Once the client sees the ack, every later transition is
            // therefore either queued here or already being written.
            let transitions = store.subscribe();
            // Stream takeover. Send ack, then write transitions
            // until the client disconnects or tendd shuts down.
            // We deliberately do NOT return to the request loop
            // — this connection is now owned by the streaming
            // pump.
            let ack_bytes = encode_line(&Response::ok(), stream_proto)?;
            if !write_subscription_ack(&mut writer, &ack_bytes, &mut stopping).await? {
                return Ok(());
            }
            tracing::debug!(
                elapsed_us = u64::try_from(started.elapsed().as_micros()).unwrap_or(u64::MAX),
                kind,
                "ipc.handle (stream takeover)",
            );
            return until_server_shutdown(
                &mut stopping,
                stream_transitions(
                    writer,
                    transitions,
                    stream_proto,
                    lagged_markers,
                    public_omissions.then(|| Arc::clone(collaboration)),
                ),
            )
            .await
            .unwrap_or(Ok(()));
        }
        other => unreachable!("dispatch routed {other:?} to the stream takeover"),
    }
}

/// Stream one content-free update per mailbox or review signal. The two
/// stores count independently, so the revision is this connection's own: it
/// only ever grows, and says nothing about either store.
async fn stream_decision_updates(
    mut writer: WriteHalf,
    mut mailbox: watch::Receiver<u64>,
    mut reviews: watch::Receiver<u64>,
    protocol: u32,
) -> Result<(), RuntimeError> {
    let mut keepalive = tokio::time::interval(STREAM_KEEPALIVE_INTERVAL);
    keepalive.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    keepalive.tick().await;
    let mut revision = 0_u64;
    loop {
        let signal = tokio::select! {
            signal = mailbox.changed() => signal,
            signal = reviews.changed() => signal,
            _ = keepalive.tick() => {
                if !write_line_or_closed(&mut writer, b"\n").await? {
                    return Ok(());
                }
                continue;
            }
        };
        if signal.is_err() {
            return Ok(());
        }
        revision += 1;
        let bytes = encode_line(&serde_json::json!({ "revision": revision }), protocol)?;
        if !write_line_or_closed(&mut writer, &bytes).await? {
            return Ok(());
        }
    }
}

async fn provider_permission(
    ctx: &ServerCtx,
    mut conn: Conn,
    mut writer: WriteHalf,
    mut agent: crate::AgentId,
    tool: String,
    detail: String,
) -> Result<(), RuntimeError> {
    use crate::provider_approval as approval;
    let protocol = conn.negotiated.unwrap_or(PROTOCOL_VERSION);
    if let Some(socket) = &agent.tmux_socket {
        agent.tmux_socket = Some(crate::backend::pane_endpoint_identity(
            agent.pane.as_deref(),
            socket,
        ));
    }
    let mut choice = None;
    if permission_origin(ctx, &conn, &agent).await {
        if let Some((lease, answer)) = approval::register(agent.clone(), tool, detail) {
            ctx.store
                .apply(&AgentEvent::NotificationFired {
                    id: agent,
                    level: crate::event::NotificationLevel::NeedsChoice,
                    // This is also the instruction when the request outlives the
                    // hook, or the daemon is too slow to return a decision.
                    message: approval::OPEN_AGENT.into(),
                    at: time::OffsetDateTime::now_utc(),
                })
                .await;
            choice = until_server_shutdown(&mut conn.stopping, async {
                tokio::select! {
                    biased;
                    _ = conn.reader.fill_buf() => None,
                    result = tokio::time::timeout(approval::WAIT, answer) => result.ok().and_then(Result::ok),
                }
            }).await.flatten();
            drop(lease);
        }
    }
    let bytes = match choice {
        Some(choice) => encode_line(&serde_json::json!({"ok": true, "choice": choice}), protocol)?,
        None => encode_line(&Response::err(approval::OPEN_AGENT), protocol)?,
    };
    let _ = write_line_or_closed(&mut writer, &bytes).await?;
    Ok(())
}

/// Fence registration by OS ancestry, independent of the app's environment.
/// A fresh session may introduce itself in its own surface, but may never
/// move an already-known agent's permission card to another surface.
async fn permission_origin(ctx: &ServerCtx, conn: &Conn, agent: &crate::AgentId) -> bool {
    use crate::adapters::proc_ancestry::{ancestor_in_set, parent_pid};
    use crate::session::SessionBackend as _;
    let Some(pid) = conn.collaboration_actor.live_pid() else {
        return false;
    };
    if !matches!(
        agent.kind,
        crate::AgentKind::ClaudeCode | crate::AgentKind::Codex
    ) || ctx
        .store
        .by_session(&agent.session_id)
        .await
        .is_some_and(|row| !crate::provider_approval::matches_agent(agent, &row))
    {
        return false;
    }
    let backends = ctx.backends.clone();
    let sessions = ctx.sessions.clone();
    let agent = agent.clone();
    tokio::task::spawn_blocking(move || {
        let mut roots: HashSet<u32> = HashSet::new();
        if let Some(surface) = agent.surface {
            if let Some(session) = sessions
                .resolve_session(&surface.id)
                .filter(|session| !session.exited && session.surface() == surface)
            {
                roots.extend(session.pid);
            }
        } else if let Some(pane) = agent.pane {
            let panes = super::super::identity::RequestPaneScan::take(&backends).panes();
            roots.extend(
                panes
                    .into_iter()
                    .filter(|found| {
                        found.pane_id == pane
                            && found.socket == agent.tmux_socket
                            && found.pane_pid != 0
                    })
                    .map(|found| found.pane_pid),
            );
        }
        roots.contains(&pid) || ancestor_in_set(pid, &roots, parent_pid).is_some()
    })
    .await
    .unwrap_or(false)
}
