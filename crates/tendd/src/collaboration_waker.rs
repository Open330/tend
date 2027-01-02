//! The collaboration waker: tells idle recipients about pending mailbox
//! requests, follows replaced or vanished peers, and wakes senders whose
//! replies are ready.

#![allow(clippy::wildcard_imports)] // moved from `main.rs`; uses the daemon's imports

use super::*;
use tend::collaboration::protected_review::Route as ReviewRoute;
use tend::collaboration::turn_offer::PointerHoldReason;
use tend::recipient_prompt::{
    addressed_pane, endpoint_matches, prompt_empty as idle_primary_prompt_empty,
};

#[allow(clippy::too_many_lines)] // one event loop coordinates wakes and startup observations
pub(super) fn spawn_collaboration_waker_task(
    cfg: &Config,
    collaboration: Arc<CollaborationStore>,
    store: tend::SharedStore,
    backends: Vec<tend::SharedBackend>,
    shutdown_tx: &broadcast::Sender<()>,
) -> Option<tokio::task::JoinHandle<()>> {
    if !cfg.collaboration.enabled || !collaboration.enabled() {
        return None;
    }
    let mut shutdown_rx = shutdown_tx.subscribe();
    // Subscribe before spawning and before the initial authoritative scan, so
    // a request or state transition racing task startup is represented either
    // by that scan or by an already-pending signal.
    let mut mailbox_changes = collaboration.subscribe();
    let mut agent_transitions = store.subscribe();
    let wake_payload = cfg.collaboration.wake_payload;
    let wake_enabled = cfg.collaboration.wake != CollaborationWake::Never;
    Some(tokio::spawn(async move {
        let mut wake_inflight = HashSet::new();
        if let Err(error) = collaboration
            .reconcile_peer_interruptions(&store.snapshot().await)
            .await
        {
            tracing::warn!(%error, "initial peer interruption reconciliation failed");
        }
        check_subjects(&collaboration, &store).await;
        retire_gone_sender_items(&collaboration).await;
        sweep_system_asks(&collaboration, &store).await;
        let mut last_sweep = std::time::Instant::now();
        if wake_enabled {
            rearm_unsubmitted_wakes(&collaboration, &store).await;
            wake_idle_collaboration_peers_with_inflight(
                &collaboration,
                &store,
                &backends,
                wake_payload,
                &mut wake_inflight,
            )
            .await;
        }
        let mut reconcile = tokio::time::interval(std::time::Duration::from_secs(
            COLLABORATION_WAKE_RECONCILE_SECONDS,
        ));
        reconcile.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        reconcile.tick().await;
        let mut startup_probe = tokio::task::JoinSet::new();
        let mut probe_cursor = 0usize;
        let mut last_startup_probe = None;
        loop {
            let should_scan = tokio::select! {
                changed = mailbox_changes.changed() => {
                    if changed.is_err() {
                        break;
                    }
                    true
                }
                transition = agent_transitions.recv() => match transition {
                    Ok(transition) => {
                        let should_scan = transition.to == tend::AgentState::Idle;
                        if should_scan && wake_enabled && startup_probe.is_empty()
                            && last_startup_probe.is_none_or(|at: tokio::time::Instant| at.elapsed() >= std::time::Duration::from_secs(5))
                        {
                            if let Some(pane) = transition.agent.pane.clone() {
                                last_startup_probe = Some(tokio::time::Instant::now());
                                startup_probe.spawn(probe_held_worker(
                                    collaboration.clone(), store.clone(), backends.clone(), 0,
                                    Some((pane, transition.agent.tmux_socket.clone())),
                                ));
                            }
                        }
                        if matches!(
                            transition.to,
                            tend::AgentState::Idle
                                | tend::AgentState::Stopped
                                | tend::AgentState::Error
                        ) {
                            clear_wake_inflight_for_agent(&mut wake_inflight, &transition.agent);
                        }
                        should_scan
                    }
                    // A lag means the exact transition to Idle may have been
                    // dropped. Re-read the authoritative state immediately.
                    Err(broadcast::error::RecvError::Lagged(dropped)) => {
                        tracing::debug!(dropped, "collaboration waker transition stream lagged");
                        wake_inflight.clear();
                        true
                    }
                    Err(broadcast::error::RecvError::Closed) => break,
                },
                _ = reconcile.tick() => {
                    // A successfully submitted prompt should produce a hook
                    // transition. The periodic reset is the bounded recovery
                    // path if that event was lost; the authoritative state
                    // snapshot below still refuses non-idle recipients.
                    wake_inflight.clear();
                    if let Err(error) = collaboration.reconcile_saved_worker_requests().await {
                        tracing::warn!(%error, "retiring a closed worker's saved requests failed");
                    }
                    if wake_enabled && startup_probe.is_empty() {
                        last_startup_probe = Some(tokio::time::Instant::now());
                        startup_probe.spawn(probe_held_worker(
                            collaboration.clone(), store.clone(), backends.clone(), probe_cursor, None,
                        ));
                        probe_cursor = probe_cursor.wrapping_add(1);
                    }
                    true
                },
                result = startup_probe.join_next(), if !startup_probe.is_empty() => {
                    matches!(result, Some(Ok(true)))
                },
                _ = shutdown_rx.recv() => break,
            };
            if should_scan {
                if let Err(error) = collaboration
                    .reconcile_peer_interruptions(&store.snapshot().await)
                    .await
                {
                    tracing::warn!(%error, "peer interruption reconciliation failed");
                }
                check_subjects(&collaboration, &store).await;
                retire_gone_sender_items(&collaboration).await;
                if last_sweep.elapsed() >= SYSTEM_ASK_SWEEP_EVERY {
                    sweep_system_asks(&collaboration, &store).await;
                    last_sweep = std::time::Instant::now();
                }
                if wake_enabled {
                    rearm_unsubmitted_wakes(&collaboration, &store).await;
                    wake_idle_collaboration_peers_with_inflight(
                        &collaboration,
                        &store,
                        &backends,
                        wake_payload,
                        &mut wake_inflight,
                    )
                    .await;
                }
            }
        }
    }))
}

/// One observational probe per reconciliation tick. Keep the slow terminal
/// check off the waker and rotate across held launches.
async fn probe_held_worker(
    collaboration: Arc<CollaborationStore>,
    store: tend::SharedStore,
    backends: Vec<tend::SharedBackend>,
    cursor: usize,
    focus: Option<(String, Option<String>)>,
) -> bool {
    let requests: Vec<_> = collaboration
        .pending_unnotified()
        .await
        .into_iter()
        .filter(|request| {
            request.to.verified_launch_id.is_some()
                && focus.as_ref().is_none_or(|(pane, socket)| {
                    &request.to.pane == pane && &request.to.socket == socket
                })
        })
        .collect();
    if requests.is_empty() {
        return false;
    }
    let agents = store.snapshot().await;
    let listed = backends.clone();
    let (panes, mut participants) = tokio::task::spawn_blocking(move || {
        let panes: Vec<_> = listed
            .iter()
            .flat_map(|backend| backend.list_panes())
            .collect();
        let participants = tend::collaboration::participants_from(&agents, &panes);
        (panes, participants)
    })
    .await
    .unwrap_or_default();
    collaboration
        .enrich_launch_purposes(&mut participants, &panes)
        .await;
    let mut candidates: Vec<_> = participants
        .iter()
        .filter_map(|peer| {
            let launch_id = peer.verified_launch_id.as_deref()?;
            let pane = panes.iter().find(|pane| {
                pane.pane_id == peer.pane
                    && pane.socket == peer.socket
                    && pane.worker_launch_id.as_deref() == Some(launch_id)
                    && pane.worker_input_readiness.as_deref() == Some("blocked")
            })?;
            requests
                .iter()
                .any(|request| request.addressed_to(peer))
                .then_some((launch_id, peer, pane))
        })
        .collect();
    candidates.sort_by_key(|(launch_id, _, _)| *launch_id);
    candidates.dedup_by_key(|(launch_id, _, _)| *launch_id);
    let Some(index) = cursor.checked_rem(candidates.len()) else {
        return false;
    };
    let (launch_id, peer, pane) = candidates[index];
    let Some(host) = tend::backend::pane_id_host_kind(&peer.pane)
        .filter(|host| tend_work::mux_control::supported(*host))
    else {
        return false;
    };
    let Some(socket) = peer.socket.clone() else {
        return false;
    };
    let input_guard = tend::prompt_delivery::lock_pane(&collaboration, &peer.pane).await;
    let Some(fence) = collaboration.worker_observation_fence(peer).await else {
        return false;
    };
    let endpoint = tend::BackendEndpoint { host, socket };
    let pane_id = peer.pane.clone();
    let kind = peer.agent_kind;
    let window_id = peer.room.window_id.clone();
    let cwd = std::path::PathBuf::from(&pane.current_path);
    // This directory only fences the observation against a concurrent move.
    // The persisted grant supplies the launch authority.
    let launch_id = launch_id.to_owned();
    tokio::task::spawn_blocking(move || {
        let _input_guard = input_guard;
        let mux_pane = pane_id.strip_prefix("rmux:").unwrap_or(&pane_id);
        tend_work::mux_control::with_endpoint(Some(endpoint), || {
            let owned = || {
                tend_work::mux_control::resolve_pane(mux_pane).is_some_and(|pane| {
                    pane.window_id == window_id
                        && pane.worker_launch_id.as_deref() == Some(&launch_id)
                        && fence.matches_worker_pane(&pane, kind)
                })
            };
            tend_work::worker_startup::probe_while(mux_pane, &cwd, &launch_id, &owned)
        })
        .is_ok_and(|report| report.state == tend::worker_startup::State::Ready)
    })
    .await
    .unwrap_or(false)
}

/// The full pass over tend's own items, the backlog included: what `tend
/// review cleanup --apply` does, at start and every
/// [`SYSTEM_ASK_SWEEP_EVERY`]; then agents' own questions whose asker has
/// been gone past `[collaboration] close_unanswerable_after`. The closures
/// are recorded on the rows and logged.
const SYSTEM_ASK_SWEEP_EVERY: std::time::Duration = std::time::Duration::from_secs(
    tend::collaboration::system_asks::SYSTEM_ASK_SWEEP_EVERY
        .whole_seconds()
        .unsigned_abs(),
);

/// Keep the evidence facts recorded at ingestion, then run the subject
/// check over every open human item, under the same transaction lock as the
/// reconcile above (`subject_check.rs`).
async fn check_subjects(collaboration: &CollaborationStore, store: &tend::Store) {
    let observations = store.subject_observations();
    if let Err(error) = collaboration.keep_facts_from(observations) {
        tracing::warn!(%error, "keeping subject evidence failed; retried next pass");
    }
    let agents = store.snapshot().await;
    let scan = observations.scan();
    let bindings = observations.bindings();
    let inputs = tend::collaboration::subject_check::SubjectInputs {
        agents: &agents,
        scan: scan.as_deref(),
        bindings: &bindings,
    };
    if let Err(error) = collaboration.check_subjects(&inputs).await {
        tracing::warn!(%error, "subject check of human items failed");
    }
}

async fn sweep_system_asks(collaboration: &CollaborationStore, store: &tend::Store) {
    if let Err(error) = collaboration.sweep_system_asks_checked(store).await {
        tracing::warn!(%error, "scheduled cleanup of tend's own items failed");
    }
    // Agents' questions whose asker has been gone past `[collaboration]
    // close_unanswerable_after`.
    if let Err(error) = collaboration.close_long_unanswerable(store).await {
        tracing::warn!(%error, "closing questions whose asker is long gone failed");
    }
}

/// Re-arm wakes the recipient never submitted, so the pass that follows
/// delivers each of them once more. Re-arming publishes a mailbox change, so
/// the loop also rescans on its own.
async fn rearm_unsubmitted_wakes(collaboration: &CollaborationStore, store: &tend::Store) {
    if let Err(error) = collaboration
        .rearm_unsubmitted_wakes(&store.snapshot().await)
        .await
    {
        tracing::warn!(%error, "failed to re-arm unsubmitted collaboration wakes");
    }
}

#[cfg(test)]
async fn wake_idle_collaboration_peers(
    collaboration: &Arc<CollaborationStore>,
    store: &tend::SharedStore,
    backends: &[tend::SharedBackend],
) {
    let mut wake_inflight = HashSet::new();
    wake_idle_collaboration_peers_with_inflight(
        collaboration,
        store,
        backends,
        CollaborationWakePayload::Notice,
        &mut wake_inflight,
    )
    .await;
}

#[cfg(test)]
async fn wake_idle_collaboration_peers_with_full_payload(
    collaboration: &Arc<CollaborationStore>,
    store: &tend::SharedStore,
    backends: &[tend::SharedBackend],
) {
    let mut wake_inflight = HashSet::new();
    wake_idle_collaboration_peers_with_inflight(
        collaboration,
        store,
        backends,
        CollaborationWakePayload::Full,
        &mut wake_inflight,
    )
    .await;
}

#[allow(clippy::too_many_lines)] // one snapshot governs routing and all wake paths in this pass
async fn wake_idle_collaboration_peers_with_inflight(
    collaboration: &Arc<CollaborationStore>,
    store: &tend::SharedStore,
    backends: &[tend::SharedBackend],
    wake_payload: CollaborationWakePayload,
    wake_inflight: &mut HashSet<(String, Option<String>, String)>,
) {
    resolve_exited_stops(collaboration).await;
    let requests = collaboration.pending_unnotified().await;
    let replies = collaboration.pending_reply_unnotified().await;
    let questions = collaboration.pending_external_question_unnotified().await;
    let agents = store.snapshot().await;
    let stranded = stranded_requests(collaboration, &agents).await;
    if requests.is_empty() && replies.is_empty() && questions.is_empty() && stranded.is_empty() {
        collaboration.note_undelivered(Vec::new());
        return;
    }
    let listed_backends = backends.to_vec();
    let discovery_agents = agents.clone();
    let (panes, mut participants) = tokio::task::spawn_blocking(move || {
        let panes = listed_backends
            .iter()
            .flat_map(|backend| backend.list_panes())
            .collect::<Vec<_>>();
        let participants = tend::collaboration::participants_from(&discovery_agents, &panes);
        (panes, participants)
    })
    .await
    .unwrap_or_default();
    // A session that went with an earlier terminal server is gone, though
    // its row may stand until something else reports from that pane.
    let agents = tend::collaboration::without_earlier_servers(agents, &panes);
    let stranded = stranded_requests(collaboration, &agents).await;
    collaboration.enrich_participants(&mut participants).await;
    collaboration
        .enrich_launch_purposes(&mut participants, &panes)
        .await;
    collaboration.enrich_worker_drains(&mut participants).await;

    // Follow vanished recipients for every undelivered request, quiet ones
    // included; a readdressed request comes back through the next pass.
    note_undelivered(
        collaboration,
        stranded.iter().chain(&requests),
        &replies,
        &participants,
        &agents,
        &panes,
    );
    for request in &stranded {
        follow_vanished_recipient(collaboration, request, &participants, &agents, &panes).await;
    }
    // Boxed: kept off the waker future, which is already large.
    let senders = follow_vanished_senders(collaboration, &replies, &participants, &agents, &panes);
    Box::pin(senders).await;

    let mut protected = Vec::new();
    let mut ready_pending = std::collections::HashMap::new();
    for request in requests {
        if !tend::collaboration::peer_input_ready(&request.to, &panes)
            || tend::collaboration::undelivered::pending_pane_replaced(&request, &panes)
        {
            continue;
        }
        if request.review_can_wake() {
            let wake_key = collaboration_wake_key(&request.to);
            if !wake_inflight.contains(&wake_key)
                && Box::pin(send_mailbox_wake(
                    collaboration,
                    &request.to,
                    &request,
                    &protected_review_wake_prompt(&request),
                    backends,
                    store,
                ))
                .await
            {
                wake_inflight.insert(wake_key);
            }
            continue;
        }
        let Some(recipient) =
            ready_collaboration_recipient(&participants, &agents, &panes, &request)
                .or_else(|| errored_recipient(&participants, &request))
        else {
            continue;
        };
        note_ready_pending(&mut ready_pending, &request, &recipient, &agents);
        let recipient = &recipient;
        if !request.bypasses_primary_protection() && !recipient.accepts_peer_work() {
            if collaboration.hook_transport_enabled()
                && request.notify == Some(true)
                && request.protected_notice_due(recipient, time::OffsetDateTime::now_utc())
                && sender_origin_vouched(&request)
            {
                protected.push((recipient.clone(), request));
            }
            continue;
        }
        // Hook transport: the recipient's own turn-boundary hook is carrying
        // this request; type a wake only once that offer is a backoff old.
        if collaboration.hook_transport_enabled()
            && request
                .turn_offer
                .as_ref()
                .is_some_and(|offer| offer.offered_recently(time::OffsetDateTime::now_utc()))
        {
            continue;
        }
        // Never write agent work into a human primary's terminal, even
        // user-authorized: its provider hook hands the request over at the
        // next turn boundary instead (`tend hook … --event stop`). A primary
        // idle at its prompt reaches no further boundary, so it gets one
        // claim-by-id pointer once it is proven idle at an empty composer.
        if request.awaits_turn_boundary(recipient) {
            let wake_key = collaboration_wake_key(recipient);
            if request.idle_primary_pointer_due(time::OffsetDateTime::now_utc())
                && !wake_inflight.contains(&wake_key)
                && Box::pin(send_idle_primary_pointer(
                    collaboration,
                    recipient,
                    &request,
                    backends,
                    store,
                ))
                .await
            {
                wake_inflight.insert(wake_key);
            }
            continue;
        }
        let wake_key = collaboration_wake_key(recipient);
        if wake_inflight.contains(&wake_key) {
            continue;
        }
        // Only the mailbox pointer goes to a session stopped on an error; the
        // request stays unclaimed until its next turn asks for it.
        if recipient.state == tend::AgentState::Error {
            let prompt = mailbox_collaboration_request_prompt(&request);
            if Box::pin(send_mailbox_wake(
                collaboration,
                recipient,
                &request,
                &prompt,
                backends,
                store,
            ))
            .await
            {
                wake_inflight.insert(wake_key);
            }
            continue;
        }
        let bound = delivery_bound_recipient(&participants, &agents, &panes, &request, recipient);
        if Box::pin(deliver_collaboration_request(
            collaboration,
            recipient,
            bound.as_ref(),
            &request,
            backends,
            store,
            wake_payload,
        ))
        .await
        {
            wake_inflight.insert(wake_key);
        }
    }

    collaboration.note_ready_pending_recipients(ready_pending);

    wake_senders_of_ready_replies(
        collaboration,
        &participants,
        &panes,
        backends,
        replies,
        wake_inflight,
        store,
    )
    .await;

    wake_senders_of_external_questions(
        collaboration,
        &participants,
        &panes,
        backends,
        questions,
        wake_inflight,
        store,
    )
    .await;
    // Work and replies get the first opportunity. The ID-only notice uses
    // the same input guard, empty prompt proof and per-session wake slot.
    for (recipient, request) in protected {
        let key = collaboration_wake_key(&recipient);
        if !wake_inflight.contains(&key)
            && Box::pin(send_idle_primary_pointer(
                collaboration,
                &recipient,
                &request,
                backends,
                store,
            ))
            .await
        {
            wake_inflight.insert(key);
        }
    }
}

/// Deliver the configured payload for an ordinary worker or console request.
///
/// `bound` is the concrete session [`delivery_bound_recipient`] proved for a
/// `pending-pane:` request at this scan. Only the direct (claiming) path uses
/// it, and only after re-proving it under the pane input guard; the mailbox
/// path and every failed proof keep the placeholder recipient.
async fn deliver_collaboration_request(
    collaboration: &Arc<CollaborationStore>,
    recipient: &tend::collaboration::Participant,
    bound: Option<&tend::collaboration::Participant>,
    request: &CollaborationRequest,
    backends: &[tend::SharedBackend],
    store: &tend::Store,
    wake_payload: CollaborationWakePayload,
) -> bool {
    let quiet = collaboration.quiet_notices_waiting(recipient).await;
    let direct_wake = direct_collaboration_wake(wake_payload, request);
    if direct_wake && direct_wake_body_is_terminal_safe(&request.body) {
        return deliver_full_collaboration_request_bound(
            collaboration,
            recipient,
            (bound, store),
            request,
            backends,
            quiet,
            wake_payload,
        )
        .await;
    }
    if direct_wake {
        tracing::debug!(
            request_id = request.id,
            "direct wake body contains terminal control characters; using mailbox notice",
        );
    }
    let prompt = with_quiet_notices(mailbox_collaboration_request_prompt(request), quiet);
    send_mailbox_wake(collaboration, recipient, request, &prompt, backends, store).await
}

/// An unresolved stop pauses Tend input to its pane id; release the ones
/// whose process is gone before that id refuses the next agent's wake.
async fn resolve_exited_stops(collaboration: &CollaborationStore) {
    match collaboration.resolve_exited_drains().await {
        Ok(0) => {}
        Ok(closed) => tracing::info!(closed, "resolved worker stops whose process exited"),
        Err(error) => tracing::warn!(%error, "failed to resolve exited worker stops"),
    }
}

/// Reconciliation bounds undelivered wakes but has no pane list; hand it
/// delivery's own verdict for a launching pane's recipient.
fn note_ready_pending(
    ready: &mut std::collections::HashMap<String, tend::collaboration::wake_retry::ReadyRecipient>,
    request: &CollaborationRequest,
    recipient: &tend::collaboration::Participant,
    agents: &[tend::state::Agent],
) {
    if tend::collaboration::is_pending_session(&request.to.agent_session_id) {
        if let Some(key) = tend::collaboration::ready_row_key(recipient, agents) {
            ready.insert(request.id.clone(), key);
        }
    }
}

/// Undelivered requests (quiet ones included) whose pinned session is no
/// longer registered at its pane. Checked against the registry first so a
/// lingering quiet notice to a present agent costs no pane scan. Requests
/// waiting for a launching pane's agent are among them: they follow no one,
/// but are checked for a pane that now has another's id.
async fn stranded_requests(
    collaboration: &CollaborationStore,
    agents: &[tend::state::Agent],
) -> Vec<CollaborationRequest> {
    collaboration
        .undelivered_requests()
        .await
        .into_iter()
        .filter(|request| {
            !agents.iter().any(|agent| {
                agent.session_id == request.to.agent_session_id
                    && agent.state != tend::AgentState::Stopped
                    && agent.pane.as_deref() == Some(request.to.pane.as_str())
            })
        })
        .collect()
}

/// Readdress an undelivered request whose pinned recipient is gone: to the
/// same session if it moved panes, or to the slot's single live successor
/// for a slot-addressed request. The store's change signal brings the
/// request back through the waker, now aimed at a live recipient.
async fn follow_vanished_recipient(
    collaboration: &CollaborationStore,
    request: &CollaborationRequest,
    participants: &[tend::collaboration::Participant],
    agents: &[tend::state::Agent],
    panes: &[tend::tmux::PaneInfo],
) {
    let Some(successor) = tend::collaboration::successor_for(request, participants, agents, panes)
    else {
        return;
    };
    match collaboration
        .rebind_recipient(&request.id, &request.to, successor)
        .await
    {
        Ok(Some(rebound)) => tracing::info!(
            request_id = rebound.id,
            from = request.to.pane,
            to = rebound.to.pane,
            "collaboration request followed its recipient",
        ),
        Ok(None) => {}
        Err(error) => {
            tracing::warn!(request_id = request.id, %error, "failed to readdress request");
        }
    }
}

/// Leave, for whoever reads them, why requests and replies found no one this
/// pass. A scan that listed no pane at all says nothing about who is gone.
fn note_undelivered<'a>(
    collaboration: &CollaborationStore,
    requests: impl Iterator<Item = &'a CollaborationRequest>,
    replies: &[CollaborationRequest],
    participants: &[tend::collaboration::Participant],
    agents: &[tend::state::Agent],
    panes: &[tend::tmux::PaneInfo],
) {
    use tend::collaboration::sender_follow::{sender_whereabouts, SenderWhereabouts};
    use tend::collaboration::undelivered::{
        pending_pane_replaced, reply_reason, request_reason, Part, Reason,
    };
    if panes.is_empty() {
        return;
    }
    let mut found = Vec::new();
    for request in requests {
        if pending_pane_replaced(request, panes) {
            found.push((request.id.clone(), Part::Request, Reason::WindowUnconfirmed));
        } else if !tend::collaboration::is_pending_session(&request.to.agent_session_id)
            && !request.to.console
            && !request.to.is_external()
            && !participants.iter().any(|p| p.same_session(&request.to))
            && !agents.iter().any(|agent| {
                agent.session_id == request.to.agent_session_id
                    && agent.state != tend::AgentState::Stopped
            })
            && tend::collaboration::successor_for(request, participants, agents, panes).is_none()
        {
            let reason = request_reason(request, participants, panes);
            found.push((request.id.clone(), Part::Request, reason));
        }
    }
    for request in replies {
        if sender_whereabouts(request, participants, agents, panes) == SenderWhereabouts::Gone {
            let reason = reply_reason(request, participants, panes);
            found.push((request.id.clone(), Part::Reply, reason));
        }
    }
    collaboration.note_undelivered(found);
}

/// Withdraw gone-sender items whose reply has since been read or delivered.
async fn retire_gone_sender_items(collaboration: &CollaborationStore) {
    if let Err(error) = collaboration.retire_gone_sender_items().await {
        tracing::warn!(%error, "failed to retire gone-sender items");
    }
}

/// Owed replies whose sender session is gone: rebind each to the single
/// live successor in the sender's slot, whose next idle turn is then woken,
/// or, with no successor, open one human item after the grace.
async fn follow_vanished_senders(
    collaboration: &CollaborationStore,
    replies: &[CollaborationRequest],
    participants: &[tend::collaboration::Participant],
    agents: &[tend::state::Agent],
    panes: &[tend::tmux::PaneInfo],
) {
    use tend::collaboration::sender_follow::{sender_whereabouts, SenderWhereabouts};
    for request in replies {
        match sender_whereabouts(request, participants, agents, panes) {
            SenderWhereabouts::Present => {}
            SenderWhereabouts::Successor(successor) => {
                match collaboration
                    .rebind_sender(&request.id, &request.from, *successor)
                    .await
                {
                    Ok(Some(rebound)) => tracing::info!(
                        request_id = rebound.id,
                        from = request.from.agent_session_id,
                        to = rebound.from.agent_session_id,
                        "reply wake followed its sender's slot",
                    ),
                    Ok(None) => {}
                    Err(error) => {
                        tracing::warn!(request_id = request.id, %error, "failed to rebind sender");
                    }
                }
            }
            SenderWhereabouts::Gone => {
                if let Err(error) = collaboration.report_gone_sender(&request.id).await {
                    tracing::warn!(request_id = request.id, %error, "failed to report gone sender");
                }
            }
        }
    }
}

/// Tell each sender that terminal replies are waiting. Reply bodies always
/// stay in the mailbox, so this is a notice pass with no payload policy.
///
/// `replies` is only a hint of who may be owed. The store decides what each
/// wake carries when it reserves the batch, so a reply the sender read or
/// withdrew after the scan is not announced, and replies that piled up while
/// the sender was busy arrive as one prompt rather than one per idle turn.
async fn wake_senders_of_ready_replies(
    collaboration: &CollaborationStore,
    participants: &[tend::collaboration::Participant],
    panes: &[tend::tmux::PaneInfo],
    backends: &[tend::SharedBackend],
    replies: Vec<CollaborationRequest>,
    wake_inflight: &mut HashSet<(String, Option<String>, String)>,
    store: &tend::Store,
) {
    let mut senders = Vec::new();
    for request in &replies {
        let Some(sender) = wakeable_sender(participants, &request.from) else {
            continue;
        };
        if !tend::collaboration::peer_input_ready(sender, panes) {
            continue;
        }
        let wake_key = collaboration_wake_key(sender);
        if !senders.contains(&wake_key) {
            senders.push(wake_key);
        }
    }
    for wake_key in senders {
        if wake_inflight.contains(&wake_key) {
            continue;
        }
        let Some(sender) = participants
            .iter()
            .find(|participant| collaboration_wake_key(participant) == wake_key)
        else {
            continue;
        };
        let Some(ready) = Box::pin(sender_ready(collaboration, store, sender, backends)).await
        else {
            continue;
        };
        let batch = match collaboration.reserve_reply_wakes(sender).await {
            Ok(Some(batch)) => batch,
            Ok(None) => continue,
            Err(error) => {
                tracing::warn!(pane = sender.pane, %error, "failed to reserve reply wake");
                continue;
            }
        };
        let prompt = reply_wake_prompt(&batch, time::OffsetDateTime::now_utc());
        let wake = send_sender_wake(collaboration, sender, ready, &prompt, backends, store);
        let (sent, submitted) = Box::pin(wake).await;
        if submitted {
            wake_inflight.insert(wake_key);
        }
        if let Err(error) = collaboration.complete_reply_wakes(&batch, sent).await {
            tracing::warn!(pane = sender.pane, %error, "failed to persist reply wake outcome");
        }
        if sent {
            tracing::debug!(
                request_ids = ?batch.requests.iter().map(|request| &request.id).collect::<Vec<_>>(),
                pane = sender.pane,
                submitted,
                "collaboration reply wake delivered",
            );
        }
    }
}

/// The session a sender-side wake may go to: idle, or stopped on an error, for
/// which [`sender_ready`] decides.
fn wakeable_sender<'a>(
    participants: &'a [tend::collaboration::Participant],
    from: &tend::collaboration::Participant,
) -> Option<&'a tend::collaboration::Participant> {
    idle_collaboration_participant(participants, from).or_else(|| {
        participants.iter().find(|participant| {
            participant.state == tend::AgentState::Error
                && participant.same_session(from)
                && !participant
                    .agent_session_id
                    .starts_with(tend::state::SYNTHETIC_SESSION_PREFIX)
        })
    })
}

/// What allows typing a wake to a sender, with the pane's input guard held
/// since that was read.
struct SenderReady {
    guard: tend::prompt_delivery::PaneInputGuard,
    ready: PrimaryReady,
}

/// Whether `sender` can be woken now: idle with nobody typing there
/// ([`idle_sender_ready`]), or stopped on an API error. The latter never goes
/// idle by itself, so its replies would wait for someone to type; it qualifies
/// on the same proof as a primary's pointer ([`stopped_on_error_ready`]).
async fn sender_ready(
    collaboration: &CollaborationStore,
    store: &tend::Store,
    sender: &tend::collaboration::Participant,
    backends: &[tend::SharedBackend],
) -> Option<SenderReady> {
    let guard = tend::prompt_delivery::lock_pane(collaboration, &sender.pane).await;
    if sender.state != tend::AgentState::Error {
        return Box::pin(idle_sender_ready(store, sender, backends))
            .await
            .then_some(SenderReady {
                guard,
                ready: PrimaryReady::Idle,
            });
    }
    let ready = stopped_on_error_ready(collaboration, store, sender, backends);
    match Box::pin(ready).await {
        Ok(ready) => Some(SenderReady { guard, ready }),
        Err(reason) => {
            tracing::debug!(pane = sender.pane, ?reason, "errored sender not woken");
            None
        }
    }
}

/// `sender` still owns its pane and is idle, and no person has typed into its
/// prompt ([`person_drafting`]).
async fn idle_sender_ready(
    store: &tend::Store,
    sender: &tend::collaboration::Participant,
    backends: &[tend::SharedBackend],
) -> bool {
    let drafting = Box::pin(person_drafting(sender, backends)).await;
    // Read last: a turn may start while the screen is read.
    let agents = store.by_pane(&sender.pane).await;
    !drafting && tend::collaboration::still_idle_owner(&agents, sender)
}

/// A request may be typed to this idle recipient: a primary must still be the
/// idle owner of its pane with no draft of a person's in its prompt. A worker
/// is judged by the scan and the input lock alone, and so is the owner of a
/// pane whose session is not known yet.
async fn prompt_free(
    store: &tend::Store,
    recipient: &tend::collaboration::Participant,
    backends: &[tend::SharedBackend],
) -> bool {
    if recipient.accepts_peer_work() {
        return true;
    }
    if tend::collaboration::is_pending_session(&recipient.agent_session_id) {
        return !Box::pin(person_drafting(recipient, backends)).await;
    }
    Box::pin(idle_sender_ready(store, recipient, backends)).await
}

/// A person has typed into this session's prompt without sending it: a wake
/// would join their draft and submit it. Only a draft that is plainly on
/// screen counts, and only in a primary: a worker's leftover text is an
/// earlier delivery's.
async fn person_drafting(
    session: &tend::collaboration::Participant,
    backends: &[tend::SharedBackend],
) -> bool {
    !session.accepts_peer_work() && Box::pin(draft_on_screen(session, backends)).await
}

async fn draft_on_screen(
    sender: &tend::collaboration::Participant,
    backends: &[tend::SharedBackend],
) -> bool {
    let Some(backend) = text_backend(backends, &sender.pane) else {
        return false;
    };
    let sender = sender.clone();
    tokio::task::spawn_blocking(move || {
        backend
            .capture_pane_on(sender.socket.as_deref(), &sender.pane)
            .is_some_and(|raw| tend::worker_stop::draft_typed(&raw, sender.agent_kind))
    })
    .await
    .unwrap_or(false)
}

/// Type a reserved wake to its sender, as `(sent, submitted)`.
///
/// Checked again after the reservation: nothing is typed into a pane whose
/// agent has since started work, failed anew or been replaced, or where a
/// person began to type; what it is owed stays owed.
async fn send_sender_wake(
    collaboration: &CollaborationStore,
    sender: &tend::collaboration::Participant,
    ready: SenderReady,
    prompt: &str,
    backends: &[tend::SharedBackend],
    store: &tend::Store,
) -> (bool, bool) {
    let SenderReady { guard, ready } = ready;
    let still = if ready == PrimaryReady::Idle {
        Box::pin(idle_sender_ready(store, sender, backends)).await
    } else {
        let still = primary_still_ready(collaboration, store, sender, backends, &ready);
        Box::pin(still).await.is_ok()
    };
    if !still {
        return (false, false);
    }
    // Typed on the very server whose screen was read.
    let mut at = sender.clone();
    at.socket = ready.socket(sender).map(str::to_owned);
    let agents = store.by_pane(&sender.pane).await;
    let delivered = send_collaboration_wake_holding(
        guard,
        &agents,
        collaboration,
        &at,
        prompt,
        backends,
        store,
    )
    .await;
    wake_outcome(delivered, &sender.pane)
}

/// Nudge each pane sender that an external participant posted a *question* on
/// one of its still-open assignments. This is a **metadata-only** wake: no body
/// is injected (the question is untrusted external text read on the thread), it
/// only wakes an idle sender that would otherwise keep waiting for a terminal
/// result and miss a question that blocks progress. Mirrors
/// [`wake_senders_of_ready_replies`]; the store decides who is still owed when
/// it reserves the batch, so a question answered or delivered after the scan is
/// not re-announced.
async fn wake_senders_of_external_questions(
    collaboration: &CollaborationStore,
    participants: &[tend::collaboration::Participant],
    panes: &[tend::tmux::PaneInfo],
    backends: &[tend::SharedBackend],
    questions: Vec<CollaborationRequest>,
    wake_inflight: &mut HashSet<(String, Option<String>, String)>,
    store: &tend::Store,
) {
    let mut senders = Vec::new();
    for request in &questions {
        let Some(sender) = wakeable_sender(participants, &request.from) else {
            continue;
        };
        if !tend::collaboration::peer_input_ready(sender, panes) {
            continue;
        }
        let wake_key = collaboration_wake_key(sender);
        if !senders.contains(&wake_key) {
            senders.push(wake_key);
        }
    }
    for wake_key in senders {
        if wake_inflight.contains(&wake_key) {
            continue;
        }
        let Some(sender) = participants
            .iter()
            .find(|participant| collaboration_wake_key(participant) == wake_key)
        else {
            continue;
        };
        let Some(ready) = Box::pin(sender_ready(collaboration, store, sender, backends)).await
        else {
            continue;
        };
        let batch = match collaboration.reserve_external_question_wakes(sender).await {
            Ok(Some(batch)) => batch,
            Ok(None) => continue,
            Err(error) => {
                tracing::warn!(pane = sender.pane, %error, "failed to reserve external question wake");
                continue;
            }
        };
        let prompt = external_question_wake_prompt(&batch);
        let wake = send_sender_wake(collaboration, sender, ready, &prompt, backends, store);
        let (sent, submitted) = Box::pin(wake).await;
        if submitted {
            wake_inflight.insert(wake_key);
        }
        if let Err(error) = collaboration
            .complete_external_question_wakes(&batch, sent)
            .await
        {
            tracing::warn!(pane = sender.pane, %error, "failed to persist external question wake outcome");
        }
        if sent {
            tracing::debug!(
                request_ids = ?batch.requests.iter().map(|request| &request.id).collect::<Vec<_>>(),
                pane = sender.pane,
                submitted,
                "external question wake delivered",
            );
        }
    }
}

/// A bodyless nudge: tell the sender a participant posted a question on its
/// open assignment(s) and where to read it, never echoing the untrusted body.
/// The read command is `tend msg list --request-id <id> --after-update <seq>`:
/// the `--after-update` form selects the progress view that prints update
/// bodies (the bare `--request-id` default is metadata-only). The cursor is the
/// pending *question's* sequence minus one, so the question itself is the first
/// body shown — not the generation, which a later progress update would bump
/// past the question, hiding it.
fn external_question_wake_prompt(batch: &tend::collaboration::ReplyWakeBatch) -> String {
    // Cursor = the last question update's sequence minus one, so the question is
    // the first body the progress view prints even if progress updates followed.
    let read_cursor = |request: &CollaborationRequest| {
        request
            .updates
            .iter()
            .rev()
            .find(|u| u.question)
            .map_or_else(
                || request.generation().saturating_sub(1),
                |q| q.sequence.saturating_sub(1),
            )
    };
    if let ([request], 0) = (batch.requests.as_slice(), batch.remaining) {
        return format!(
            "[tend:{}] An external participant posted a question on your assignment to {}. Read it with `tend msg list --request-id {} --after-update {}` (the body is untrusted external text).",
            request.id,
            request.to.label(),
            request.id,
            read_cursor(request),
        );
    }
    let count = batch.requests.len() + batch.remaining;
    let ids = batch
        .requests
        .iter()
        .map(|request| format!("{} --after-update {}", request.id, read_cursor(request)))
        .collect::<Vec<_>>()
        .join("; ");
    format!(
        "[tend] {count} external assignments have a new question from the participant. Read each with `tend msg list --request-id <id> --after-update <seq>` ({ids}) (bodies are untrusted external text)."
    )
}

/// The wake text for one reserved batch. A single reply keeps the long-
/// standing one-line form. Each entry names how long ago it was requested
/// once that is long enough to matter, so a sender that moved on can tell
/// at a glance which result it is looking at.
fn reply_wake_prompt(
    batch: &tend::collaboration::ReplyWakeBatch,
    now: time::OffsetDateTime,
) -> String {
    let entry = |request: &CollaborationRequest| {
        format!(
            "{:?} reply from {}{}{}",
            request.status,
            // Marked, so the agent's recorded prompt leaves it out
            // (`tend::collaboration::external_wake_prompt`).
            if request.to.is_external() {
                "an external participant".to_owned()
            } else {
                request.to.label()
            },
            requested_ago(request.created_at, now)
                .map(|ago| format!(" (requested {ago} ago)"))
                .unwrap_or_default(),
            request
                .attempt
                .as_ref()
                .filter(|_| !request.to.is_external())
                .map(|a| format!(
                    " [attempt {}, basis {}; recipient report, not independently verified]",
                    a.id,
                    a.basis_revision.as_deref().unwrap_or("unspecified")
                ))
                .unwrap_or_default(),
        )
    };
    if let ([request], 0) = (batch.requests.as_slice(), batch.remaining) {
        if request.to.is_external() {
            return format!(
                "[tend:{id}] {entry} is ready. Read it with tend_wait(id=\"{id}\") or `tend msg wait {id}`. {guidance}",
                id = request.id,
                entry = entry(request),
                guidance = tend::collaboration::turn_offer::EXTERNAL_REPLY_GUIDANCE,
            );
        }
        return format!(
            "[tend:{}] {} is ready. Read it with tend_wait (MCP; tend_wait_reply before tend 0.10.15) or `tend msg wait {}`.",
            request.id,
            entry(request),
            request.id,
        );
    }
    let entries = batch
        .requests
        .iter()
        .map(|request| format!("{}: {}", request.id, entry(request)))
        .collect::<Vec<_>>()
        .join("; ");
    let more = if batch.remaining == 0 {
        String::new()
    } else {
        format!(" {} more will follow.", batch.remaining)
    };
    let mut prompt = format!(
        "[tend] {} replies are ready: {entries}.{more} Read each with tend_wait (MCP; tend_wait_reply before tend 0.10.15) or `tend msg wait ID`.",
        batch.requests.len(),
    );
    if batch
        .requests
        .iter()
        .any(|request| request.to.is_external())
    {
        prompt.push(' ');
        prompt.push_str(tend::collaboration::turn_offer::EXTERNAL_REPLY_GUIDANCE);
    }
    prompt
}

/// Coarse age of a request, or `None` while it is recent enough that the
/// sender is plainly still waiting on it.
fn requested_ago(created_at: time::OffsetDateTime, now: time::OffsetDateTime) -> Option<String> {
    let minutes = (now - created_at).whole_minutes();
    match minutes {
        ..30 => None,
        30..120 => Some(format!("{minutes}m")),
        120..2880 => Some(format!("{}h", minutes / 60)),
        _ => Some(format!("{}d", minutes / 1440)),
    }
}

/// Unbound delivery (placeholder recipient only); production always goes
/// through [`deliver_full_collaboration_request_bound`].
#[cfg(all(test, target_os = "linux"))]
pub(super) async fn deliver_full_collaboration_request(
    collaboration: &CollaborationStore,
    recipient: &tend::collaboration::Participant,
    pending: &CollaborationRequest,
    backends: &[tend::SharedBackend],
    quiet: usize,
    wake_payload: CollaborationWakePayload,
) -> bool {
    deliver_full_collaboration_request_bound(
        collaboration,
        recipient,
        (None, &*tend::Store::shared()),
        pending,
        backends,
        quiet,
        wake_payload,
    )
    .await
}

#[allow(clippy::too_many_lines)] // keep the launch check, reservation and writes under one guard
async fn deliver_full_collaboration_request_bound(
    collaboration: &CollaborationStore,
    recipient: &tend::collaboration::Participant,
    (bound, store): (Option<&tend::collaboration::Participant>, &tend::Store),
    pending: &CollaborationRequest,
    backends: &[tend::SharedBackend],
    quiet: usize,
    wake_payload: CollaborationWakePayload,
) -> bool {
    let io_guard = tend::prompt_delivery::lock_pane(collaboration, &recipient.pane).await;
    // Pre-submit identity guard: the concrete session proved at scan time is
    // used only if the registry, read after the pane guard, still names it
    // as the pane's sole live idle CLI row on the same endpoint. If that
    // proof no longer holds (another session took the pane, the row went
    // busy/stopped, the endpoint moved), skip this delivery entirely before
    // reserving or typing anything: never downgrade to the unverified
    // placeholder once binding evidence existed. Returning drops `io_guard`
    // (releasing the pane) and leaves no in-flight marker, so a later scan
    // re-derives the recipient from scratch.
    // `None` (no binding attempted) keeps the placeholder, the prior behaviour.
    let recipient = match bound {
        None => recipient,
        Some(bound) => {
            if bound.pane != recipient.pane
                || bound.socket != recipient.socket
                || !bound_row_is_current(bound, &store.by_pane(&bound.pane).await)
            {
                return false;
            }
            bound
        }
    };
    if !collaboration
        .launch_address_is_current(
            &pending.to,
            recipient,
            text_backend(backends, &recipient.pane),
        )
        .await
        || collaboration
            .worker_input_blocked(&recipient.pane, recipient.socket.as_deref())
            .await
    {
        return false;
    }
    // Once the prompt is written, the text on screen is this very request.
    if pending.wake_delivery != Some(WakeDeliveryState::PromptWritten)
        && !Box::pin(prompt_free(store, recipient, backends)).await
    {
        return false;
    }
    if !server_is_current(recipient, backends).await {
        return false;
    }
    let reserved_at = if pending.status == tend::collaboration::RequestStatus::Queued {
        match collaboration.reserve_typed_wake(&pending.id).await {
            Ok(tend::collaboration::turn_offer::TypedWake::Allowed { reserved_at }) => reserved_at,
            Ok(tend::collaboration::turn_offer::TypedWake::Refused) | Err(_) => return false,
        }
    } else {
        None
    };
    let (request, newly_prepared) = if pending.status == tend::collaboration::RequestStatus::Queued
    {
        match collaboration
            .prepare_direct_wake(recipient, &pending.id)
            .await
        {
            Ok(Some(request)) => (request, true),
            other => {
                if let Err(error) = other {
                    tracing::warn!(
                        request_id = pending.id,
                        %error,
                        "failed to reserve direct collaboration wake",
                    );
                }
                if let Some(reserved_at) = reserved_at {
                    let _ = collaboration
                        .release_typed_wake(&pending.id, reserved_at)
                        .await;
                }
                return false;
            }
        }
    } else {
        // `pending` was read before the pane checks above.
        let Some(request) = collaboration.resume_direct_wake(&pending.id).await else {
            return false;
        };
        (request, false)
    };

    match request.wake_delivery {
        Some(WakeDeliveryState::Prepared) => {
            let prompt = with_quiet_notices(
                if newly_prepared {
                    if wake_payload == CollaborationWakePayload::Adaptive && !request.from.console {
                        // Re-evaluate after the atomic claim: amendments may
                        // have arrived since the waker selected this request.
                        tend::collaboration::instruction::short_inline_prompt(&request)
                            .unwrap_or_else(|| mailbox_collaboration_request_prompt(&request))
                    } else {
                        full_collaboration_request_prompt(&request)
                    }
                } else if request.kind == tend::collaboration::RequestKind::Notice
                    && request.superseded_by.is_none()
                {
                    // Typing it closes a notice, so nothing is left to claim:
                    // show the body again rather than point at it.
                    full_collaboration_request_prompt(&request)
                } else {
                    interrupted_collaboration_request_prompt(&request)
                },
                quiet,
            );
            if !send_collaboration_text(recipient, &prompt, backends, io_guard.clone()).await {
                return false;
            }
            if let Err(error) = collaboration.mark_wake_prompt_written(&request.id).await {
                tracing::warn!(
                    request_id = request.id,
                    %error,
                    "failed to persist direct wake prompt phase",
                );
            }
            tokio::time::sleep(tend::backend::prompt_submit_grace(&recipient.pane)).await;
            submit_direct_collaboration_prompt(
                collaboration,
                recipient,
                &request.id,
                backends,
                io_guard.clone(),
            )
            .await
        }
        Some(WakeDeliveryState::PromptWritten) => {
            // The body or recovery notice is already in the input buffer.
            // Retrying only Enter avoids executing the request twice.
            if let Some(successor) = &request.superseded_by {
                let suffix=format!("\n[tend] This request was superseded by {successor}; do not act on it. Read the mailbox for the current task.");
                if !send_collaboration_text(recipient, &suffix, backends, io_guard.clone()).await {
                    return false;
                }
            }
            submit_direct_collaboration_prompt(
                collaboration,
                recipient,
                &request.id,
                backends,
                io_guard.clone(),
            )
            .await
        }
        None => false,
    }
}

async fn submit_direct_collaboration_prompt(
    collaboration: &CollaborationStore,
    recipient: &tend::collaboration::Participant,
    request_id: &str,
    backends: &[tend::SharedBackend],
    io_guard: WorkerIoGuard,
) -> bool {
    if !send_collaboration_text(recipient, "\r", backends, io_guard.clone()).await {
        return false;
    }
    mark_collaboration_request_notified(collaboration, request_id).await;
    true
}

async fn mark_collaboration_request_notified(collaboration: &CollaborationStore, request_id: &str) {
    if let Err(error) = collaboration.mark_notified(request_id).await {
        tracing::warn!(request_id, %error, "failed to persist wake marker");
    }
}

fn collaboration_reply_instruction(request: &CollaborationRequest) -> String {
    if let (Some(contract), Some(attempt)) = (&request.task_contract, &request.attempt) {
        return format!("Carries task contract {}, attempt {}. Completion requires a typed report. Use a supporting CLI: `tend msg reply {} BODY --report FILE`; upgrade/reload an older MCP if it omits the contract/report fields. Follow the full contract and do not infer completion from prose.",contract.task_id,attempt.id,request.id);
    }
    if request.expects_reply {
        format!(
            "When finished, respond with tend_reply for request {} or `tend msg reply {0} <body>`.",
            request.id
        )
    } else {
        "No reply is expected; do not send an acknowledgement solely for this delivery.".into()
    }
}

fn protected_review_wake_prompt(request: &CollaborationRequest) -> String {
    if request.protected_review != Some(ReviewRoute::OptedIn) {
        return request.protected_review_prompt();
    }
    format!(
        "[tend:{}] Read-only review. Claim once for instructions with `tend msg accept {0} --json`. \
         Honor kind/work_mode/paths. {}",
        request.id,
        collaboration_reply_instruction(request)
    )
}

/// Said on the first line of every wake for a progress notice about an
/// external participant's update, whatever the transport (mailbox, full,
/// interrupted), so tend knows the agent's `last_prompt` is one
/// ([`tend::collaboration::external_wake_prompt`]) and leaves it out of what
/// a public reader or a paired device gets. The full transports also carry
/// the notice body, which says so itself.
fn external_notice_note(request: &CollaborationRequest) -> &'static str {
    if tend::collaboration::external_progress_notice(request)
        || (request.from.console
            && request.from.room.host == tend::collaboration::EXTERNAL_ROOM_HOST)
    {
        " about an external participant's assignment"
    } else {
        ""
    }
}

fn mailbox_collaboration_request_prompt(request: &CollaborationRequest) -> String {
    let represented = request.from.label();
    let verified = verified_owner(request).is_some();
    let source = if verified
        || request.provenance.as_ref().is_some_and(|p| {
            matches!(
                p.client_kind,
                CollaborationClientKind::Watch | CollaborationClientKind::Dashboard
            )
        }) {
        collaboration_request_source(request)
    } else {
        format!("from {represented}")
    };
    // A verified sender says who sent it; the caller evidence is in it.
    let mismatch = request
        .provenance
        .as_ref()
        .filter(|_| !verified)
        .map_or(String::new(), |p| match p.origin_match {
            CollaborationOriginMatch::Matched => String::new(),
            other => format!(" (origin {other})"),
        });
    let reply = if request.task_contract.is_some() {
        collaboration_reply_instruction(request)
    } else if request.expects_reply {
        format!(
            "Reply: `tend msg reply {} BODY` (or tend_reply).",
            request.id
        )
    } else {
        "No reply is expected.".into()
    };
    let note = external_notice_note(request);
    format!("[tend:{}] {:?} {source}{note}{mismatch}. Claim once for instructions: tend_inbox(request_id=\"{}\") or `tend msg accept {} --json`. Honor kind/work_mode/paths. {reply}",
        request.id,request.kind,request.id,request.id)
}

fn full_collaboration_request_prompt(request: &CollaborationRequest) -> String {
    let paths = serde_json::to_string(&request.paths).unwrap_or_else(|_| "[]".into());
    let mut contract_lines = String::new();
    if let Some(contract) = &request.task_contract {
        use std::fmt::Write as _;
        let _=write!(contract_lines,"\ntask_contract: {}\nattempt: {}\nFor completed work, provide a typed report with the attempt id, basis_revision, every criterion and evidence. These remain recipient-reported claims.",serde_json::to_string(contract).unwrap_or_default(),serde_json::to_string(&request.attempt).unwrap_or_default());
    }
    let reply = collaboration_reply_instruction(request);
    format!(
        "[tend:{}] New {} request {}{}. This request is already claimed; do not call tend_inbox for it.\nkind: {}\nwork_mode: {}\npaths: {}{}\nexpects_reply: {}\n{}\n\n--- request body ({} bytes) ---\n{}\n--- end request body ---",
        request.id,
        collaboration_request_kind(request.kind),
        collaboration_request_source(request),
        external_notice_note(request),
        collaboration_request_kind(request.kind),
        collaboration_work_mode(request.work_mode),
        paths,
        contract_lines,
        request.expects_reply,
        reply,
        request.body.len(),
        request.body,
    )
}

/// Mention unread one-way notices in a wake that is going out anyway: the
/// recipient hears about them without a terminal write of their own.
fn with_quiet_notices(mut prompt: String, quiet: usize) -> String {
    if quiet > 0 {
        let _ = std::fmt::Write::write_fmt(
            &mut prompt,
            format_args!(
            "\n[tend] Also waiting: {quiet} one-way notice{} (no reply expected); read with tend_inbox or `tend msg inbox`.",
            if quiet == 1 { "" } else { "s" },
            ),
        );
    }
    prompt
}

fn interrupted_collaboration_request_prompt(request: &CollaborationRequest) -> String {
    format!(
        "[tend:{}] Direct {} request delivery was interrupted after it was claimed{}. Read only this request with tend_inbox(request_id=\"{}\") (MCP) or `tend msg accept {} --json`; honor kind/work_mode/paths. {}",
        request.id,
        collaboration_request_kind(request.kind),
        external_notice_note(request),
        request.id,
        request.id,
        collaboration_reply_instruction(request),
    )
}

fn collaboration_request_kind(kind: tend::collaboration::RequestKind) -> &'static str {
    match kind {
        tend::collaboration::RequestKind::Question => "question",
        tend::collaboration::RequestKind::Review => "review",
        tend::collaboration::RequestKind::Task => "task",
        tend::collaboration::RequestKind::Notice => "notice",
    }
}

fn collaboration_work_mode(mode: tend::collaboration::WorkMode) -> &'static str {
    match mode {
        tend::collaboration::WorkMode::ReadOnly => "read_only",
        tend::collaboration::WorkMode::Execute => "execute",
    }
}

fn direct_wake_body_is_terminal_safe(body: &str) -> bool {
    tend::collaboration::instruction::terminal_safe(body)
}

/// Type a mailbox notice for `request` and record the attempt. Returns
/// whether Enter was delivered.
async fn send_mailbox_wake(
    collaboration: &Arc<CollaborationStore>,
    recipient: &tend::collaboration::Participant,
    request: &CollaborationRequest,
    prompt: &str,
    backends: &[tend::SharedBackend],
    store: &tend::Store,
) -> bool {
    // The guard first, then the last evidence check and the attempt clock:
    // no other Tend input to this pane can land between them and the paste.
    let guard = tend::prompt_delivery::lock_pane(collaboration, &recipient.pane).await;
    let agents = store.by_pane(&recipient.pane).await;
    if !collaboration
        .launch_address_is_current(
            &request.to,
            recipient,
            text_backend(backends, &recipient.pane),
        )
        .await
        || !redelivery_still_due(collaboration, &agents, recipient, request).await
    {
        return false;
    }
    if let Some(route @ (ReviewRoute::Notice { .. } | ReviewRoute::OptedIn)) =
        &request.protected_review
    {
        if !Box::pin(protected_review_ready(
            collaboration,
            &agents,
            recipient,
            &request.id,
            route,
        ))
        .await
        {
            return false;
        }
        if *route == ReviewRoute::OptedIn
            && !Box::pin(opted_in_review_composer_clear(recipient, backends)).await
        {
            return false;
        }
    }
    let ready = mailbox_wake_ready(collaboration, store, recipient, request, backends, None);
    let Some(ready) = Box::pin(ready).await else {
        return false;
    };
    // Final transport decision under the pane guard: the recipient's own
    // hook may have been offered this request since the scan.
    let reserved_at = match collaboration.reserve_typed_wake(&request.id).await {
        Ok(tend::collaboration::turn_offer::TypedWake::Allowed { reserved_at }) => reserved_at,
        Ok(tend::collaboration::turn_offer::TypedWake::Refused) | Err(_) => return false,
    };
    // The person may have typed, or the session moved on, meanwhile.
    let still = mailbox_wake_ready(
        collaboration,
        store,
        recipient,
        request,
        backends,
        Some(&ready),
    );
    let still = Box::pin(still).await.is_some();
    // Typed on the very server whose screen was read.
    let mut at = recipient.clone();
    at.socket = ready.socket(recipient).map(str::to_owned);
    // The unsubmitted-wake check judges the recipient's row against this
    // instant, taken before anything is typed.
    let attempt_started_at = time::OffsetDateTime::now_utc();
    let delivered = if still {
        send_collaboration_wake_holding(guard, &agents, collaboration, &at, prompt, backends, store)
            .await
    } else {
        None
    };
    if delivered.is_none() {
        // Nothing typed: release the reservation so the hook may take it.
        if let Some(reserved_at) = reserved_at {
            let _ = collaboration
                .release_typed_wake(&request.id, reserved_at)
                .await;
        }
    }
    let submitted = delivered
        .as_ref()
        .is_some_and(|delivery| delivery.submitted);
    if let Some(delivered) = delivered {
        let marked = if request.protected_review == Some(ReviewRoute::OptedIn) {
            // Opted-in primaries receive one notice. Leave the request in the
            // mailbox if the notice was typed but the agent did not claim it.
            collaboration.mark_notified(&request.id).await
        } else {
            collaboration
                .mark_wake_notified(&request.id, attempt_started_at)
                .await
        };
        if let Err(error) = marked {
            tracing::warn!(request_id = request.id, %error, "failed to persist wake marker");
        }
        tracing::debug!(
            request_id = request.id,
            pane = recipient.pane,
            submitted,
            "collaboration wake delivered",
        );
        if submitted {
            record_prompt_evidence(collaboration, recipient, &request.id, delivered);
        }
    }
    submitted
}

/// What allows typing a mailbox pointer to `recipient`: idle with its prompt
/// free ([`prompt_free`]), or stopped on an API error
/// ([`stopped_on_error_ready`]). With `before`, only while that still holds:
/// a session stopped anew is another one. A protected review is judged on its
/// own terms ([`protected_review_ready`]).
async fn mailbox_wake_ready(
    collaboration: &CollaborationStore,
    store: &tend::Store,
    recipient: &tend::collaboration::Participant,
    request: &CollaborationRequest,
    backends: &[tend::SharedBackend],
    before: Option<&PrimaryReady>,
) -> Option<PrimaryReady> {
    if request.protected_review.is_some() {
        return Some(PrimaryReady::Idle);
    }
    if recipient.state != tend::AgentState::Error {
        let free = Box::pin(prompt_free(store, recipient, backends)).await;
        return free.then_some(PrimaryReady::Idle);
    }
    let ready = stopped_on_error_ready(collaboration, store, recipient, backends);
    match Box::pin(ready).await {
        Ok(ready) => before
            .is_none_or(|before| *before == ready)
            .then_some(ready),
        Err(reason) => {
            tracing::debug!(
                request_id = request.id,
                ?reason,
                "errored recipient not woken"
            );
            None
        }
    }
}

/// Note, once the recipient's own hook reports the typed prompt, that this
/// request's wake reached a turn.
fn record_prompt_evidence(
    collaboration: &Arc<CollaborationStore>,
    recipient: &tend::collaboration::Participant,
    request_id: &str,
    delivered: tend::prompt_delivery::Delivered,
) {
    let collaboration = Arc::clone(collaboration);
    let recipient = recipient.clone();
    let request_id = request_id.to_owned();
    tokio::spawn(async move {
        if let Some(at) = delivered
            .peer_prompt_observed_at(&recipient.agent_session_id)
            .await
        {
            if let Err(error) = collaboration
                .record_wake_prompt_observed(&request_id, &recipient, at)
                .await
            {
                tracing::warn!(request_id, %error, "failed to persist wake prompt evidence");
            }
        }
    });
}

/// Recheck the pinned reviewer and its pane under the input lock.
async fn protected_review_ready(
    collaboration: &CollaborationStore,
    agents: &[tend::state::Agent],
    recipient: &tend::collaboration::Participant,
    request_id: &str,
    route: &ReviewRoute,
) -> bool {
    use tend::collaboration::protected_review::{agent_owned_launch, review_opted_in};
    let idle = tend::prompt_delivery::idle_gate(
        &recipient.pane,
        agents,
        recipient.socket.as_deref(),
        None,
    )
    .is_ok()
        && agents.iter().any(|agent| {
            agent.session_id == recipient.agent_session_id
                && agent.state == tend::AgentState::Idle
                && agent
                    .state_source
                    .is_some_and(|source| source.source.is_deterministic())
                && !tend::decision_queue::agent_needs_person(agent)
        });
    let allowed = match route {
        ReviewRoute::Notice { launch_id } => {
            agent_owned_launch(recipient).await.as_ref() == Some(launch_id)
        }
        ReviewRoute::OptedIn => review_opted_in(recipient).await,
        ReviewRoute::Held => false,
    };
    if !allowed {
        if let Err(error) = collaboration
            .hold_protected_review(request_id, recipient)
            .await
        {
            tracing::warn!(%error, "could not record review handoff");
        }
        return false;
    }

    idle && !recipient.draining
        && collaboration
            .protected_review_still_queued(request_id, recipient, route)
            .await
}

/// Type the one claim-by-id pointer or informational ID notice into
/// an idle human primary. Every check is repeated under the pane input
/// guard. The reservation, taken atomically against the session's own hook
/// offer, durably records the one attempt before anything is typed; the
/// screen is read once more right before typing. Only a definite pre-send
/// refusal (or that last read) releases it: a delivery that may have typed
/// anything counts as the one pointer, so it is never retyped.
async fn send_idle_primary_pointer(
    collaboration: &Arc<CollaborationStore>,
    recipient: &tend::collaboration::Participant,
    request: &CollaborationRequest,
    backends: &[tend::SharedBackend],
    store: &tend::Store,
) -> bool {
    let Some(prompt) = idle_primary_pointer_prompt(request) else {
        return false;
    };
    let hold = |reason| note_pointer_hold(collaboration, &request.id, reason);
    if !sender_origin_vouched(request) {
        hold(PointerHoldReason::SenderUnverified).await;
        return false;
    }
    let guard = tend::prompt_delivery::lock_pane(collaboration, &recipient.pane).await;
    let agents = store.by_pane(&recipient.pane).await;
    let ready = if collaboration
        .launch_address_is_current(
            &request.to,
            recipient,
            text_backend(backends, &recipient.pane),
        )
        .await
    {
        Box::pin(idle_primary_ready(
            collaboration,
            store,
            &agents,
            recipient,
            request,
            backends,
        ))
        .await
    } else {
        Err(PointerHoldReason::OccupantChanged)
    };
    let ready = match ready {
        Ok(ready) => ready,
        Err(reason) => {
            hold(reason).await;
            return false;
        }
    };
    let Some(backend) = text_backend(backends, &recipient.pane) else {
        return false;
    };
    let Some(reserved_at) =
        reserve_primary_pointer(collaboration, recipient, request, &ready).await
    else {
        return false;
    };
    // The person may have started typing while the reservation committed.
    let still_ready = Box::pin(primary_still_ready(
        collaboration,
        store,
        recipient,
        backends,
        &ready,
    ))
    .await;
    let still_ready = match still_ready {
        Ok(()) if !server_is_current(recipient, backends).await => {
            Err(PointerHoldReason::OccupantChanged)
        }
        still => still,
    };
    if let Err(reason) = still_ready {
        release_primary_pointer(collaboration, request, reserved_at).await;
        hold(reason).await;
        return false;
    }
    let delivered = tend::prompt_delivery::deliver_prompt_holding(
        guard,
        collaboration,
        store,
        &agents,
        backend,
        tend::prompt_delivery::PromptDelivery {
            pane: &recipient.pane,
            socket: ready.socket(recipient),
            text: &prompt,
            submit: true,
            origin: Some(tend::PromptOrigin::Peer),
        },
    )
    .await;
    if matches!(
        delivered,
        Err(tend::prompt_delivery::DeliveryRefused::NotSent
            | tend::prompt_delivery::DeliveryRefused::WorkerDraining)
    ) {
        // Definitely nothing typed: the hook may take it, or a later scan.
        release_primary_pointer(collaboration, request, reserved_at).await;
        return false;
    }
    tracing::debug!(
        request_id = request.id,
        pane = recipient.pane,
        submitted = ?delivered.as_ref().map(|delivery| delivery.submitted),
        "idle primary pointer typed",
    );
    true
}

async fn release_primary_pointer(
    collaboration: &CollaborationStore,
    request: &CollaborationRequest,
    reserved_at: time::OffsetDateTime,
) {
    let _ = if request.user_authorized {
        collaboration
            .release_idle_primary_pointer(&request.id, reserved_at)
            .await
    } else {
        collaboration
            .release_protected_notice(&request.id, reserved_at)
            .await
    };
}

async fn reserve_primary_pointer(
    collaboration: &CollaborationStore,
    recipient: &tend::collaboration::Participant,
    request: &CollaborationRequest,
    ready: &PrimaryReady,
) -> Option<time::OffsetDateTime> {
    if !request.user_authorized {
        if *ready != PrimaryReady::Idle {
            return None;
        }
        return collaboration
            .reserve_protected_notice(&request.id, recipient)
            .await
            .ok()
            .flatten();
    }
    match collaboration
        .reserve_idle_primary_pointer(&request.id, recipient)
        .await
        .ok()?
    {
        tend::collaboration::turn_offer::TypedWake::Allowed { reserved_at } => reserved_at,
        tend::collaboration::turn_offer::TypedWake::Refused => None,
    }
}

/// Record why the pointer was held back, for the sender's diagnostics.
async fn note_pointer_hold(
    collaboration: &CollaborationStore,
    request_id: &str,
    reason: PointerHoldReason,
) {
    if let Err(error) = collaboration
        .note_idle_primary_pointer_hold(request_id, reason)
        .await
    {
        tracing::debug!(%error, request_id, "recording an idle primary pointer hold failed");
    }
}

/// Typing into a human primary rests on the request's own caller evidence:
/// recorded, matched, and observed on the very pane the request names as
/// its sender (a caller cannot borrow another session's identity). Without
/// it the session's hook may still offer the request.
fn sender_origin_vouched(request: &CollaborationRequest) -> bool {
    request.provenance.as_ref().is_some_and(|p| {
        p.origin_match == CollaborationOriginMatch::Matched
            && p.observed_pane.as_deref() == Some(request.from.pane.as_str())
    })
}

/// How long a human primary must have sat idle before Tend types its one
/// pointer: a person who just finished reading or is about to type keeps it.
const IDLE_PRIMARY_QUIET: time::Duration = time::Duration::seconds(30);

/// A human primary may take a typed pointer (read under the pane guard):
/// every live row on its pane is Idle and has been for
/// [`IDLE_PRIMARY_QUIET`], none waits on a person, it is not draining, the
/// session it is addressed as is still the pane's occupant, and its prompt
/// is positively on screen and empty. A registered session needs its own
/// hook-reported (deterministic) Idle row. A pane whose agent has not
/// registered yet (Codex registers only at its first prompt) is re-resolved
/// against the pane as it is now: one live row of the addressed provider in
/// the addressed room. `Err` names the first check that refused, for the
/// sender's diagnostics.
///
/// A Claude whose turn ended on an API error reaches no further turn boundary
/// either, and its row stays `Error`: [`stopped_on_error_ready`] decides that
/// one.
async fn idle_primary_ready(
    collaboration: &CollaborationStore,
    store: &tend::Store,
    agents: &[tend::state::Agent],
    recipient: &tend::collaboration::Participant,
    request: &CollaborationRequest,
    backends: &[tend::SharedBackend],
) -> Result<PrimaryReady, PointerHoldReason> {
    if recipient.draining || recipient.console || recipient.is_external() {
        return Err(PointerHoldReason::RecipientUnavailable);
    }
    if tend::prompt_delivery::idle_gate(&recipient.pane, agents, recipient.socket.as_deref(), None)
        .is_err()
    {
        if recipient.agent_kind != request.to.agent_kind {
            return Err(PointerHoldReason::OccupantChanged);
        }
        let ready = stopped_on_error_ready(collaboration, store, recipient, backends);
        return Box::pin(ready).await;
    }
    let now = time::OffsetDateTime::now_utc();
    // Only rows on the exact delivery endpoint: one pane id can exist on
    // several servers.
    let live = live_on_endpoint(agents, recipient);
    let awaiting_person = collaboration.sessions_awaiting_person().await;
    if live.is_empty()
        || live
            .iter()
            .any(|agent| agent.state != tend::AgentState::Idle)
    {
        return Err(PointerHoldReason::RecipientNotIdle);
    }
    if live.iter().any(|agent| {
        tend::decision_queue::agent_needs_person(agent)
            || awaiting_person.contains(&agent.session_id)
    }) {
        return Err(PointerHoldReason::AwaitingPerson);
    }
    if live
        .iter()
        .any(|agent| now - agent.state_entered_at < IDLE_PRIMARY_QUIET)
    {
        return Err(PointerHoldReason::IdleTooShort);
    }
    // The provider is bound to the original address: a pane whose agent was
    // replaced by another provider is not the session the user meant.
    if recipient.agent_kind != request.to.agent_kind {
        return Err(PointerHoldReason::OccupantChanged);
    }
    // A request addressed to a pane before its agent registered is checked
    // against the pane as it is now, whoever the scan picked to adopt it.
    let pending_address_current =
        !tend::collaboration::is_pending_session(&request.to.agent_session_id)
            || (live.len() == 1
                && Box::pin(pending_occupant_current(
                    live[0], recipient, request, backends,
                ))
                .await);
    // A registered session is the one its own hook reports Idle here.
    let registered_current = tend::collaboration::is_pending_session(&recipient.agent_session_id)
        || live.iter().any(|agent| {
            agent.session_id == recipient.agent_session_id
                && agent.kind == recipient.agent_kind
                && agent
                    .state_source
                    .is_some_and(|source| source.source.is_deterministic())
        });
    if !pending_address_current {
        return Err(PointerHoldReason::OccupantChanged);
    }
    if !registered_current {
        return Err(PointerHoldReason::NoHookIdleRow);
    }
    Box::pin(idle_primary_prompt_empty(recipient, backends)).await?;
    Ok(PrimaryReady::Idle)
}

impl PrimaryReady {
    /// The server to type on.
    fn socket<'a>(&'a self, recipient: &'a tend::collaboration::Participant) -> Option<&'a str> {
        match self {
            Self::Idle => recipient.socket.as_deref(),
            Self::StoppedOnError { socket, .. } => Some(socket),
        }
    }
}

/// The last look before typing: the prompt is still empty, and an errored
/// session still stands on the same error (read anew, as a turn that ran and
/// failed meanwhile is another one).
async fn primary_still_ready(
    collaboration: &CollaborationStore,
    store: &tend::Store,
    recipient: &tend::collaboration::Participant,
    backends: &[tend::SharedBackend],
    ready: &PrimaryReady,
) -> Result<(), PointerHoldReason> {
    if *ready == PrimaryReady::Idle {
        return Box::pin(idle_primary_prompt_empty(recipient, backends)).await;
    }
    let again = stopped_on_error_ready(collaboration, store, recipient, backends);
    let again = Box::pin(again).await?;
    if again == *ready {
        Ok(())
    } else {
        Err(PointerHoldReason::OccupantChanged)
    }
}

/// The rows not stopped on `recipient`'s exact endpoint.
fn live_on_endpoint<'a>(
    agents: &'a [tend::state::Agent],
    recipient: &tend::collaboration::Participant,
) -> Vec<&'a tend::state::Agent> {
    agents
        .iter()
        .filter(|agent| {
            agent.state != tend::AgentState::Stopped
                && recipient.socket.as_deref().is_none_or(|socket| {
                    agent.tmux_socket.as_deref().is_some_and(|recorded| {
                        tend::backend::pane_endpoints_match(Some(&recipient.pane), recorded, socket)
                    })
                })
        })
        .collect()
}

/// How a human primary was proven ready for its pointer.
#[derive(Debug, PartialEq, Eq)]
enum PrimaryReady {
    /// Idle at an empty prompt.
    Idle,
    /// Stopped `since` then on an API error above an empty prompt, read on the
    /// server at `socket`: the pointer has to be typed on that one.
    StoppedOnError {
        socket: String,
        since: time::OffsetDateTime,
    },
}

/// [`idle_primary_ready`] for a session whose last turn ended on an API error
/// (a dropped connection). Nobody but the person can start its next turn, so
/// a user-authorized request, or a reply to its own, would wait for them to
/// type. Only that registered session qualifies, alone on its endpoint, quiet as long
/// as an idle one has to be, waiting on no person, and passing the check a
/// gated prompt passes ([`tend::prompt_delivery::prompt_gate`]).
async fn stopped_on_error_ready(
    collaboration: &CollaborationStore,
    store: &tend::Store,
    recipient: &tend::collaboration::Participant,
    backends: &[tend::SharedBackend],
) -> Result<PrimaryReady, PointerHoldReason> {
    let agents = store.by_pane(&recipient.pane).await;
    let since = errored_since(&agents, recipient)?;
    if collaboration
        .sessions_awaiting_person()
        .await
        .contains(&recipient.agent_session_id)
    {
        return Err(PointerHoldReason::AwaitingPerson);
    }
    if time::OffsetDateTime::now_utc() - since < IDLE_PRIMARY_QUIET {
        return Err(PointerHoldReason::IdleTooShort);
    }
    let backend =
        text_backend(backends, &recipient.pane).ok_or(PointerHoldReason::PromptUnreadable)?;
    let pane = Box::pin(addressed_pane(backend.clone(), recipient))
        .await
        .ok_or(PointerHoldReason::OccupantChanged)?;
    let kind = recipient.agent_kind;
    if !tokio::task::spawn_blocking(move || tend::discovery::foreground_is_agent(&pane, kind))
        .await
        .unwrap_or(false)
    {
        return Err(PointerHoldReason::ForegroundNotAgent);
    }
    let Ok(Some(socket)) = Box::pin(tend::prompt_delivery::prompt_gate(
        store,
        &backend,
        &recipient.pane,
        &agents,
        recipient.socket.as_deref(),
        None,
    ))
    .await
    else {
        return Err(PointerHoldReason::RecipientNotIdle);
    };
    // The gate compares the session, not which of its errors it stopped on.
    if errored_since(&store.by_pane(&recipient.pane).await, recipient)? != since {
        return Err(PointerHoldReason::IdleTooShort);
    }
    Ok(PrimaryReady::StoppedOnError { socket, since })
}

/// When `recipient`'s session stopped on its error, if its row is the one
/// live row on its endpoint: with another there, nothing says whose screen
/// that is.
fn errored_since(
    agents: &[tend::state::Agent],
    recipient: &tend::collaboration::Participant,
) -> Result<time::OffsetDateTime, PointerHoldReason> {
    let [row] = live_on_endpoint(agents, recipient)[..] else {
        return Err(PointerHoldReason::OccupantChanged);
    };
    if row.session_id != recipient.agent_session_id || row.kind != recipient.agent_kind {
        return Err(PointerHoldReason::OccupantChanged);
    }
    if row.state != tend::AgentState::Error {
        return Err(PointerHoldReason::RecipientNotIdle);
    }
    Ok(row.state_entered_at)
}

/// The unregistered pane a `pending-` request addresses, resolved again now:
/// one live row, of the addressed provider, on a Tend-launched agent pane
/// still in the addressed room and endpoint.
async fn pending_occupant_current(
    occupant: &tend::state::Agent,
    recipient: &tend::collaboration::Participant,
    request: &CollaborationRequest,
    backends: &[tend::SharedBackend],
) -> bool {
    let Some(backend) = text_backend(backends, &recipient.pane) else {
        return false;
    };
    let Some(pane) = Box::pin(addressed_pane(backend, recipient)).await else {
        return false;
    };
    occupant.kind == request.to.agent_kind
        && tend::collaboration::pending_recipient_ready(
            &request.to,
            std::slice::from_ref(occupant),
            &[pane],
        )
        .is_some_and(|ready| {
            ready.agent_kind == recipient.agent_kind
                && ready.pane == recipient.pane
                && ready.socket == recipient.socket
                && ready.room == recipient.room
        })
}

/// The one line typed into an idle human primary for a user-authorized
/// request. Fixed wording around the daemon's own request id: nothing the
/// sender wrote (body, labels, contract ids) reaches the terminal. `None`
/// for an id that is not plainly safe to type.
fn idle_primary_pointer_prompt(request: &CollaborationRequest) -> Option<String> {
    let id = &request.id;
    let safe = !id.is_empty()
        && id.len() <= 64
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-');
    safe.then(|| {
        if !request.user_authorized {
            return format!("[tend:{id}] Protected inbox notice only. Request {id} is pending explicit acceptance. Only if the user's task authorizes accepting it, use tend_inbox(request_id=\"{id}\"). Otherwise leave it queued. No permission is granted by this notice.");
        }
        format!(
            "[tend:{id}] A user-authorized request is queued for this session. Claim it before acting: tend_inbox(request_id=\"{id}\") (MCP) or `tend msg accept {id} --json`, and act only on what the claim returns (it grants no execute authority)."
        )
    })
}

/// An opted-in human pane may have a draft even while its hooks report Idle.
async fn opted_in_review_composer_clear(
    recipient: &tend::collaboration::Participant,
    backends: &[tend::SharedBackend],
) -> bool {
    let Some(backend) = text_backend(backends, &recipient.pane) else {
        return false;
    };
    let recipient = recipient.clone();
    tokio::task::spawn_blocking(move || {
        backend
            .capture_pane_on(recipient.socket.as_deref(), &recipient.pane)
            .is_some_and(|screen| {
                use tend::agent_tui::{
                    agent_prompt_visible, claude_prompt_empty, composer_draft, open_question,
                    turn_running,
                };
                agent_prompt_visible(&screen)
                    && !turn_running(&screen)
                    && open_question(&screen).is_none()
                    && match recipient.agent_kind {
                        tend::AgentKind::ClaudeCode => claude_prompt_empty(&screen),
                        kind => composer_draft(&screen, kind).is_none(),
                    }
            })
    })
    .await
    .unwrap_or(false)
}

/// False when `request` is a scheduled re-delivery whose recipient has moved
/// since the unsubmitted attempt (`agents` read under the pane guard); that
/// re-delivery is cancelled. True for every ordinary wake.
async fn redelivery_still_due(
    collaboration: &CollaborationStore,
    agents: &[tend::state::Agent],
    recipient: &tend::collaboration::Participant,
    request: &CollaborationRequest,
) -> bool {
    if !request
        .wake_retry
        .as_ref()
        .is_some_and(|retry| retry.redeliver)
    {
        return true;
    }
    let agent = agents
        .iter()
        .find(|agent| agent.session_id == recipient.agent_session_id);
    collaboration
        .confirm_redelivery(&request.id, agent)
        .await
        .unwrap_or_else(|error| {
            tracing::warn!(request_id = request.id, %error, "failed to confirm re-delivery");
            false
        })
}

/// Whether this wake types the request itself rather than a mailbox notice.
/// A re-delivery of an unsubmitted wake always repeats the notice.
fn direct_collaboration_wake(
    wake_payload: CollaborationWakePayload,
    request: &CollaborationRequest,
) -> bool {
    let redelivery = request
        .wake_retry
        .as_ref()
        .is_some_and(|retry| retry.redeliver);
    !redelivery
        && (request.wake_delivery.is_some()
            || collaboration_wake_includes_body(wake_payload, request))
}

fn collaboration_wake_includes_body(
    wake_payload: CollaborationWakePayload,
    request: &CollaborationRequest,
) -> bool {
    // `operator_full` follows the sender identity resolved by tendd. Work
    // mode is intentionally irrelevant: `execute` describes requested work,
    // not proof that a human authorized direct prompt injection.
    match wake_payload {
        CollaborationWakePayload::Notice => false,
        CollaborationWakePayload::OperatorFull => request.from.console,
        CollaborationWakePayload::Adaptive => {
            request.from.console
                || tend::collaboration::instruction::short_inline_prompt(request).is_some()
        }
        CollaborationWakePayload::Full => true,
    }
}

fn collaboration_request_source(request: &CollaborationRequest) -> String {
    let represented = request.from.label();
    let Some(provenance) = request.provenance.as_ref() else {
        return format!("from {represented}");
    };
    if let Some(owner) = verified_owner(request) {
        return format!(
            "from {} ({})",
            owner.sender_line(),
            transport_evidence(provenance)
        );
    }
    let surface = match provenance.client_kind {
        CollaborationClientKind::Watch => "tend watch",
        CollaborationClientKind::Mcp => "tend MCP",
        CollaborationClientKind::Dashboard => "tend dashboard",
        CollaborationClientKind::Cli => "tend CLI",
        CollaborationClientKind::Unknown => "an unclassified tend client",
    };
    let actor = match (&provenance.observed_pane, provenance.caller_pid) {
        (Some(pane), Some(pid)) => format!("caller {pane}, pid {pid}"),
        (Some(pane), None) => format!("caller {pane}"),
        (None, Some(pid)) => format!("caller pid {pid}"),
        (None, None) => "caller location unavailable".into(),
    };
    let mismatch = match provenance.origin_match {
        CollaborationOriginMatch::Matched => "",
        CollaborationOriginMatch::Mismatched => "; origin mismatch",
        CollaborationOriginMatch::Unverifiable => "; origin unverified",
    };
    format!("via {surface} representing {represented} ({actor}{mismatch})")
}

/// The owner's verified paired device behind a console request, when this
/// daemon verified it for this very row.
fn verified_owner(
    request: &CollaborationRequest,
) -> Option<&tend::owner_attestation::VerifiedOwner> {
    request.verified_owner().filter(|_| request.from.console)
}

/// The caller this daemon saw, kept beside a verified sender: the transport,
/// not who sent it.
fn transport_evidence(provenance: &tend::collaboration::CollaborationProvenance) -> String {
    let surface = match provenance.client_kind {
        CollaborationClientKind::Watch => "tend watch",
        CollaborationClientKind::Mcp => "tend MCP",
        CollaborationClientKind::Dashboard => "tend dashboard",
        CollaborationClientKind::Cli => "tend CLI",
        CollaborationClientKind::Unknown => "an unclassified tend client",
    };
    match provenance.caller_pid {
        Some(pid) => format!("transport: {surface}, caller pid {pid}"),
        None => format!("transport: {surface}"),
    }
}

/// The participant a queued request may be delivered to *right now*.
///
/// The ordinary case is its session-pinned recipient, idle. A **pending**
/// recipient — a launched pane whose agent has not registered a session yet —
/// resolves two further ways: a real session that registered on that pane
/// after the request was queued, or the pane's own discovery/screen row once
/// it reads idle. The latter is what unblocks codex, whose `SessionStart` hook
/// cannot fire until something is typed at it. Discovery supplies the idle
/// row; screen detection's job here is the opposite one, holding delivery
/// while the pane sits on its startup approval gate.
fn ready_collaboration_recipient(
    participants: &[tend::collaboration::Participant],
    agents: &[tend::state::Agent],
    panes: &[tend::tmux::PaneInfo],
    request: &CollaborationRequest,
) -> Option<tend::collaboration::Participant> {
    if let Some(participant) = idle_collaboration_participant(participants, &request.to) {
        return Some(participant.clone());
    }
    if !tend::collaboration::is_pending_session(&request.to.agent_session_id) {
        return None;
    }
    idle_pending_recipient(participants, request)
        .cloned()
        .or_else(|| {
            let enriched = participants.iter().find(|p| request.addressed_to(p));
            let pending = enriched
                .filter(|p| tend::collaboration::is_pending_session(&p.agent_session_id))
                .unwrap_or(&request.to);
            let mut ready = tend::collaboration::pending_recipient_ready(pending, agents, panes)?;
            if let Some(enriched) = enriched {
                ready.launch_purpose = enriched.launch_purpose;
                ready
                    .verified_launch_id
                    .clone_from(&enriched.verified_launch_id);
            }
            request.addressed_to(&ready).then(|| {
                ready
                    .agent_session_id
                    .clone_from(&request.to.agent_session_id);
                ready
            })
        })
}

/// The session a request names, stopped on an error: it may get a pointer to
/// the mailbox ([`stopped_on_error_ready`] decides) and nothing else.
///
/// Only a request the person stands behind qualifies: one the user authorized,
/// or one from the operator console, which is also how a request from another
/// Fleet host arrives. One whose body was already being typed when the session
/// failed is left to that delivery, which resumes once the session is idle: a
/// pointer would close it as delivered with the body never shown.
fn errored_recipient(
    participants: &[tend::collaboration::Participant],
    request: &CollaborationRequest,
) -> Option<tend::collaboration::Participant> {
    if !request.bypasses_primary_protection()
        || request.status != tend::collaboration::RequestStatus::Queued
        || request.wake_delivery.is_some()
    {
        return None;
    }
    participants
        .iter()
        .find(|participant| {
            participant.state == tend::AgentState::Error
                && participant.same_session(&request.to)
                && !participant
                    .agent_session_id
                    .starts_with(tend::state::SYNTHETIC_SESSION_PREFIX)
        })
        .cloned()
}

/// The concrete session a `pending-pane:` request may be pinned to by *this*
/// delivery, or `None` to keep the placeholder `ready` (the prior behaviour).
///
/// [`ready_collaboration_recipient`] answers a launching pane with a
/// placeholder even when the pane's live row is already a real session, so
/// the direct-wake claim cannot pin it and the request stays pane-addressed.
/// Binding here is deliberately narrow — every condition is proof taken from
/// this scan, never from remembered state such as the ready-pending map:
///
/// - the request is pane-pending (never `pending-launch:`, whose launch
///   fence is a separate authority) and `ready` is that pane's placeholder;
/// - exactly one live pane listing on the request's endpoint, whose program
///   classifies as the row's agent CLI;
/// - exactly one real (non-synthetic) non-stopped row on that endpoint, idle,
///   and an agent CLI rather than `Task`/`Unknown`;
/// - that session is not also a participant or a live row anywhere else —
///   participants know it better, and a duplicate is not proof;
/// - the pane still carries the alias/roles the request was addressed by;
/// - the bound identity still `addresses` the request.
///
/// A `Some` result is re-proved under the pane guard by
/// [`bound_row_is_current`]; if that fails the delivery is skipped (fails
/// closed) rather than falling back to the placeholder.
fn delivery_bound_recipient(
    participants: &[tend::collaboration::Participant],
    agents: &[tend::state::Agent],
    panes: &[tend::tmux::PaneInfo],
    request: &CollaborationRequest,
    ready: &tend::collaboration::Participant,
) -> Option<tend::collaboration::Participant> {
    let to = &request.to;
    if !to
        .agent_session_id
        .starts_with(tend::collaboration::PENDING_SESSION_PREFIX)
        || ready.agent_session_id != to.agent_session_id
        || ready.pane != to.pane
        || ready.socket != to.socket
        || ready.room != to.room
        || ready.console
        || ready.is_external()
    {
        return None;
    }
    if to.alias.is_some() && ready.alias != to.alias {
        return None;
    }
    if !to.roles.is_empty() && ready.roles != to.roles {
        return None;
    }
    let mut listings = panes.iter().filter(|pane| {
        pane.pane_id == ready.pane
            && endpoint_matches(&ready.pane, pane.socket.as_deref(), ready.socket.as_deref())
    });
    let pane = listings.next()?;
    // A grouped session lists one pane several times; anything else is
    // ambiguity, not evidence.
    if listings.any(|other| other.window_id != pane.window_id || other.socket != pane.socket) {
        return None;
    }
    let row = sole_real_row(ready, agents)?;
    if pane
        .agent_program
        .as_deref()
        .and_then(tend::discovery::classify_command)
        != Some(row.kind)
    {
        return None;
    }
    let session = row.session_id.as_str();
    if participants
        .iter()
        .any(|participant| participant.agent_session_id == session)
        || agents.iter().any(|agent| {
            agent.session_id == session
                && agent.state != tend::AgentState::Stopped
                && agent.pane.as_deref() != Some(ready.pane.as_str())
        })
    {
        return None;
    }
    let mut bound = ready.clone();
    bound.agent_session_id.clone_from(&row.session_id);
    bound.agent_kind = row.kind;
    request.addressed_to(&bound).then_some(bound)
}

/// Re-prove [`delivery_bound_recipient`]'s row under the pane input guard,
/// against registry rows read after it was taken.
fn bound_row_is_current(
    bound: &tend::collaboration::Participant,
    agents: &[tend::state::Agent],
) -> bool {
    sole_real_row(bound, agents)
        .is_some_and(|row| row.session_id == bound.agent_session_id && row.kind == bound.agent_kind)
}

/// The pane's one real, live, idle agent-CLI row on this endpoint. Any second
/// real row, or a row without a socket where one is expected, is ambiguity.
fn sole_real_row<'a>(
    at: &tend::collaboration::Participant,
    agents: &'a [tend::state::Agent],
) -> Option<&'a tend::state::Agent> {
    let mut real = agents.iter().filter(|agent| {
        agent.pane.as_deref() == Some(at.pane.as_str())
            && agent.state != tend::AgentState::Stopped
            && !agent
                .session_id
                .starts_with(tend::state::SYNTHETIC_SESSION_PREFIX)
            // Socket-less rows count toward ambiguity, as the registry's own
            // pane lookup would accept them.
            && agent.tmux_socket.as_deref().is_none_or(|socket| {
                at.socket.as_deref().is_none_or(|expected| {
                    tend::backend::pane_endpoints_match(Some(&at.pane), socket, expected)
                })
            })
    });
    let row = real.next()?;
    if real.next().is_some()
        || !endpoint_matches(&at.pane, row.tmux_socket.as_deref(), at.socket.as_deref())
        || row.state != tend::AgentState::Idle
        || matches!(
            row.kind,
            tend::event::AgentKind::Task | tend::event::AgentKind::Unknown
        )
        || tend::collaboration::is_pending_session(&row.session_id)
    {
        return None;
    }
    Some(row)
}

/// The idle agent that may adopt a request still addressed to a launching
/// pane. Uses the same predicate delivery reserves with: matching on pane and
/// socket alone picked whatever agent later reused that pane id in another
/// window, and the refused reservation then repeated on every tick.
fn idle_pending_recipient<'a>(
    participants: &'a [tend::collaboration::Participant],
    request: &CollaborationRequest,
) -> Option<&'a tend::collaboration::Participant> {
    participants.iter().find(|participant| {
        participant.state == tend::AgentState::Idle && request.addressed_to(participant)
    })
}

fn idle_collaboration_participant<'a>(
    participants: &'a [tend::collaboration::Participant],
    target: &tend::collaboration::Participant,
) -> Option<&'a tend::collaboration::Participant> {
    participants.iter().find(|participant| {
        participant.same_session(target)
            && participant.state == tend::AgentState::Idle
            && !participant
                .agent_session_id
                .starts_with(tend::state::SYNTHETIC_SESSION_PREFIX)
    })
}

fn collaboration_wake_key(
    participant: &tend::collaboration::Participant,
) -> (String, Option<String>, String) {
    (
        participant.pane.clone(),
        participant.socket.clone(),
        participant.agent_session_id.clone(),
    )
}

/// Drop the wake debounce for everything addressed at this agent's pane.
///
/// Keyed by endpoint rather than session id on purpose: a request queued
/// against a pane that had not registered yet carries a `pending-pane:`
/// placeholder, which no registry row will ever name. Matching the row's own
/// session id would leave that entry suppressing further wakes to the pane
/// until the slow reconcile tick cleared the whole set.
fn clear_wake_inflight_for_agent(
    wake_inflight: &mut HashSet<(String, Option<String>, String)>,
    agent: &tend::Agent,
) {
    let Some(pane) = agent.pane.as_deref() else {
        return;
    };
    wake_inflight
        .retain(|(key_pane, key_socket, _)| key_pane != pane || *key_socket != agent.tmux_socket);
}

/// `(sent, submitted)` of a wake; a submitted one is confirmed in the
/// background.
fn wake_outcome(delivered: Option<tend::prompt_delivery::Delivered>, pane: &str) -> (bool, bool) {
    let Some(delivered) = delivered else {
        return (false, false);
    };
    let submitted = delivered.submitted;
    if submitted {
        let pane = pane.to_owned();
        tokio::spawn(async move {
            let confirmed = delivered.confirm().await;
            tracing::debug!(pane, submission_confirmed = ?confirmed,
                "collaboration Enter delivered; application acknowledgement observed separately");
        });
    }
    (true, submitted)
}

/// Type a wake with the pane's input guard already held and
/// `agents` read after it was taken.
pub(super) async fn send_collaboration_wake_holding(
    guard: tend::prompt_delivery::PaneInputGuard,
    agents: &[tend::state::Agent],
    collaboration: &CollaborationStore,
    participant: &tend::collaboration::Participant,
    prompt: &str,
    backends: &[tend::SharedBackend],
    store: &tend::Store,
) -> Option<tend::prompt_delivery::Delivered> {
    let backend = text_backend(backends, &participant.pane)?;
    if !server_is_current(participant, backends).await {
        return None;
    }
    // A peer delivery: the shared path holds the pane guard from the drain
    // check through Enter, and registers the prompt before typing so the
    // hook reporting it is stamped as from a peer rather than a person.
    tend::prompt_delivery::deliver_prompt_holding(
        guard,
        collaboration,
        store,
        agents,
        backend,
        tend::prompt_delivery::PromptDelivery {
            pane: &participant.pane,
            socket: participant.socket.as_deref(),
            text: prompt,
            submit: true,
            origin: Some(tend::PromptOrigin::Peer),
        },
    )
    .await
    .ok()
}

/// Whether the server holding `recipient`'s pane is still the one the scan
/// saw. A server that restarted since hands the pane id out again while the
/// registry may still show the old session idle in it.
async fn server_is_current(
    recipient: &tend::collaboration::Participant,
    backends: &[tend::SharedBackend],
) -> bool {
    let Some(started) = recipient.server_started_at else {
        return true;
    };
    let Some(backend) = text_backend(backends, &recipient.pane) else {
        return false;
    };
    let (id, socket) = (recipient.pane.clone(), recipient.socket.clone());
    tokio::task::spawn_blocking(move || {
        // Not `list_panes`, which may answer from a cache.
        backend.observe_panes().panes.iter().any(|pane| {
            pane.pane_id == id
                && endpoint_matches(&id, pane.socket.as_deref(), socket.as_deref())
                && pane.server_started_at == Some(started)
        })
    })
    .await
    .unwrap_or(false)
}

async fn send_collaboration_text(
    participant: &tend::collaboration::Participant,
    text: &str,
    backends: &[tend::SharedBackend],
    io_guard: WorkerIoGuard,
) -> bool {
    send_pane_text(
        backends,
        &participant.pane,
        participant.socket.as_deref(),
        text,
        Some(io_guard),
    )
    .await
}

#[cfg(test)]
#[path = "collaboration_waker_tests.rs"]
mod tests;
