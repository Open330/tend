//! SSH stdio relay used by Tend Fleet.
//!
//! The remote shell sees only a fixed `tend relay --stdio` command. Prompt
//! text and pane metadata travel as length-bounded JSON lines on stdin, never
//! as shell arguments. Every pane action is revalidated against its complete
//! backend/socket/session/window/pane key before it can run.

use std::fmt::Write as _;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{bail, Context, Result};
use tend::backend::lookup::{look, look_again, unread_message, PaneLookup};
use tend::backend::TextSend;
use tend::collaboration::CollaborationOrigin;
use tend::fleet::{
    load_or_create_node_id, read_bounded_line, sanitize_capture_text, DecisionQueueBatchRead,
    DecisionQueueBatchResult, FleetBackendInfo, FleetCapturedWindowPane, FleetCommandResult,
    FleetWindowCapture, GlobalPaneRef, RelayFrame, RelayHello, RelayRequest, RemoteSnapshot,
    RemoteSnapshotDelta, SnapshotBases, FLEET_CAPABILITIES, FLEET_MAX_FRAME_BYTES,
    FLEET_MIN_PROTOCOL_VERSION, FLEET_PROTOCOL_VERSION,
};
use tend::ipc::{Client, CollaborationUpdateStream, RuntimeError};
use tend::tmux::SessionInfo;
use tend::work_control::{self, WorkCommandLimits, WorkCommandSurface};
use tend::{HostKind, PaneKey, SharedBackend};
use time::OffsetDateTime;
use tokio::io::{AsyncWriteExt, BufReader};
use tokio::sync::{mpsc, Semaphore};
use uuid::Uuid;

type HomeHistory = tend::history_burst::HistoryBurst<tend::decision_queue::DecisionHistory>;

const RELAY_OUTPUT_CAPACITY: usize = 256;
const RELAY_REQUEST_CONCURRENCY: usize = 32;
const RELAY_KEEPALIVE: Duration = Duration::from_secs(10);

#[allow(clippy::too_many_lines)] // relay lifecycle and its owned tasks are one protocol boundary
pub(crate) async fn run(client: Client) -> Result<()> {
    let client = client.with_mailbox_compat_cache();
    let id_path = tend::paths::default_node_id_file()
        .context("no data directory is available for the fleet host id")?;
    let node_id = load_or_create_node_id(&id_path)
        .with_context(|| format!("loading fleet host identity from {}", id_path.display()))?;
    let daemon = client
        .hello(Duration::from_secs(3))
        .await
        .context("local tendd is unavailable")?;
    let backends = tend::active_backends();
    let backend_info = backend_info(&backends);
    // Its daemon classifies each agent's public fields: every transition's
    // agent record comes with its own list, computed from that record.
    let public_view = daemon
        .capabilities
        .iter()
        .any(|c| c == tend::collaboration::AGENT_PUBLIC_VIEW_CAPABILITY);
    let mut transitions = if public_view {
        client.subscribe_with_public_omissions().await
    } else {
        client.subscribe().await
    }
    .context("subscribing to local tendd")?;
    let mailbox_updates = MailboxUpdates::subscribe(&client, &daemon.capabilities).await?;
    let revision = Arc::new(AtomicU64::new(0));
    let (output_tx, mut output_rx) = mpsc::channel::<RelayFrame>(RELAY_OUTPUT_CAPACITY);

    let writer = tokio::spawn(async move {
        let mut stdout = tokio::io::stdout();
        while let Some(frame) = output_rx.recv().await {
            let mut encoded = serde_json::to_vec(&frame)?;
            if encoded.len() > FLEET_MAX_FRAME_BYTES {
                bail!("relay response exceeds {FLEET_MAX_FRAME_BYTES} bytes");
            }
            encoded.push(b'\n');
            stdout.write_all(&encoded).await?;
            stdout.flush().await?;
        }
        Ok::<(), anyhow::Error>(())
    });

    output_tx
        .send(RelayFrame::Hello {
            hello: RelayHello {
                fleet_protocol: FLEET_PROTOCOL_VERSION,
                min_fleet_protocol: FLEET_MIN_PROTOCOL_VERSION,
                node_id,
                hostname: hostname(),
                os: std::env::consts::OS.into(),
                arch: std::env::consts::ARCH.into(),
                tend_version: env!("CARGO_PKG_VERSION").into(),
                capabilities: FLEET_CAPABILITIES
                    .iter()
                    .filter(|capability| {
                        (**capability != tend::fleet::FLEET_MAILBOX_WATCH_CAPABILITY
                            || mailbox_updates.is_some())
                            && (**capability != "collaboration_update"
                                || daemon
                                    .capabilities
                                    .iter()
                                    .any(|c| c == "collaboration_update"))
                    })
                    .filter(|c| {
                        !matches!(
                            **c,
                            "collaboration_dispatch_v1"
                                | "orchestration_v1"
                                | tend::task_control::FINISH_CAPABILITY
                                | tend::review_evidence::CAPABILITY
                        ) || daemon.capabilities.iter().any(|d| d == *c)
                    })
                    // Its daemon must apply the filter, or a device's read
                    // of this host would come back whole.
                    .filter(|c| {
                        **c != tend::fleet::FLEET_DECISION_EXTERNAL_FILTER_CAPABILITY
                            || daemon.capabilities.iter().any(|d| {
                                d == tend::decision_queue::DECISION_EXTERNAL_FILTER_CAPABILITY
                            })
                    })
                    // Its daemon must treat a relayed device decision as a
                    // device's, or a device could decide or probe an
                    // external card there.
                    .filter(|c| {
                        **c != tend::fleet::FLEET_DEVICE_DECISIONS_CAPABILITY
                            || daemon
                                .capabilities
                                .iter()
                                .any(|d| d == tend::decision_queue::DEVICE_DECISIONS_CAPABILITY)
                    })
                    .filter(|c| relays_over_daemon(c, &daemon.capabilities))
                    // Its daemon must redact the device reads it answers.
                    .filter(|c| {
                        **c != tend::fleet::FLEET_DEVICE_REDACTION_CAPABILITY
                            || daemon.capabilities.iter().any(|d| {
                                d == tend::collaboration::redact::DEVICE_REDACTION_CAPABILITY
                            })
                    })
                    // Its daemon must classify its agents' public fields.
                    .filter(|c| {
                        **c != tend::fleet::FLEET_AGENT_PUBLIC_VIEW_CAPABILITY
                            || daemon
                                .capabilities
                                .iter()
                                .any(|d| d == tend::collaboration::AGENT_PUBLIC_VIEW_CAPABILITY)
                    })
                    .copied()
                    .chain(
                        mailbox_updates
                            .as_ref()
                            .and_then(MailboxUpdates::decision_events),
                    )
                    .map(str::to_string)
                    .collect(),
                daemon_generation: daemon.generation,
                boot_id: boot_id(),
                backends: backend_info,
                server_time: OffsetDateTime::now_utc(),
                trusted_hubs: trusted_hubs(),
            },
        })
        .await
        .context("relay output closed")?;

    let transition_tx = output_tx.clone();
    let transition_revision = Arc::clone(&revision);
    let transition_task = tokio::spawn(async move {
        loop {
            match transitions.recv().await {
                Ok(Some(transition)) => {
                    let next = transition_revision.fetch_add(1, Ordering::SeqCst) + 1;
                    if transition_tx
                        .send(RelayFrame::Transition {
                            revision: next,
                            transition,
                        })
                        .await
                        .is_err()
                    {
                        break;
                    }
                }
                Ok(None) => {
                    let _ = transition_tx
                        .send(RelayFrame::ResyncRequired {
                            reason: "local tendd subscription closed".into(),
                        })
                        .await;
                    break;
                }
                Err(error) => {
                    let _ = transition_tx
                        .send(RelayFrame::ResyncRequired {
                            reason: format!("local tendd subscription failed: {error}"),
                        })
                        .await;
                    break;
                }
            }
        }
    });

    // Only a live decision stream can invalidate both reviews and answers.
    let history = mailbox_updates
        .as_ref()
        .and_then(MailboxUpdates::decision_events)
        .map(|_| Arc::new(HomeHistory::default()));
    let mailbox_task = mailbox_updates.map(|updates| {
        let forward = updates.forward(
            client.clone(),
            output_tx.clone(),
            Arc::clone(&revision),
            history.clone(),
        );
        tokio::spawn(forward)
    });

    let keepalive_tx = output_tx.clone();
    let keepalive_revision = Arc::clone(&revision);
    let keepalive_task = tokio::spawn(async move {
        let mut interval = tokio::time::interval(RELAY_KEEPALIVE);
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        interval.tick().await;
        loop {
            interval.tick().await;
            if keepalive_tx
                .send(RelayFrame::Keepalive {
                    revision: keepalive_revision.load(Ordering::SeqCst),
                    observed_at: OffsetDateTime::now_utc(),
                    mailbox_revision: None,
                })
                .await
                .is_err()
            {
                break;
            }
        }
    });

    let mut stdin = BufReader::new(tokio::io::stdin());
    let mut line = String::new();
    let request_permits = Arc::new(Semaphore::new(RELAY_REQUEST_CONCURRENCY));
    // The snapshots this connection sent lately, for a controller's delta.
    let snapshots = Arc::new(Mutex::new(SnapshotBases::default()));
    loop {
        line.clear();
        let read = read_bounded_line(&mut stdin, &mut line, FLEET_MAX_FRAME_BYTES).await?;
        if read == 0 {
            break;
        }
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let request = match serde_json::from_str::<RelayRequest>(trimmed) {
            Ok(request) => request,
            Err(error) => {
                output_tx
                    .send(RelayFrame::Error {
                        request_id: String::new(),
                        code: "bad_request".into(),
                        message: error.to_string(),
                    })
                    .await
                    .ok();
                continue;
            }
        };
        let tx = output_tx.clone();
        let request_client = client.clone();
        let request_backends = backends.clone();
        let request_revision = Arc::clone(&revision);
        // All of a batch's permits at once: a batch holding one while it
        // waits for more could deadlock with others doing the same.
        let permit = Arc::clone(&request_permits)
            .acquire_many_owned(request_reads(&request))
            .await
            .context("relay request semaphore closed")?;
        let request_snapshots = Arc::clone(&snapshots);
        let request_history = history.clone();
        tokio::spawn(async move {
            let _permit = permit;
            let request = match request {
                RelayRequest::DecisionQueues { request_id, reads } => {
                    let frames = answer_decision_batch(
                        request_id,
                        reads,
                        &request_client,
                        &request_backends,
                        &request_revision,
                    )
                    .await;
                    for frame in frames {
                        if tx.send(frame).await.is_err() {
                            break;
                        }
                    }
                    return;
                }
                request => request,
            };
            let request_id = request.request_id().to_string();
            let answer = match request {
                RelayRequest::Snapshot {
                    request_id,
                    delta: true,
                    basis,
                } => {
                    answer_snapshot(
                        request_id,
                        Some((&request_snapshots, basis)),
                        &request_client,
                        &request_backends,
                        request_revision,
                    )
                    .await
                }
                request => {
                    serve_history_burst(
                        request,
                        request_client,
                        request_backends,
                        request_revision,
                        request_history.as_deref(),
                    )
                    .await
                }
            };
            let frame = match answer {
                Ok(frame) => frame,
                Err(error) => RelayFrame::Error {
                    request_id,
                    code: "request_failed".into(),
                    message: relay_error_message(&error),
                },
            };
            let _ = tx.send(frame).await;
        });
    }

    drop(output_tx);
    transition_task.abort();
    if let Some(mailbox_task) = mailbox_task {
        mailbox_task.abort();
    }
    keepalive_task.abort();
    writer.await.context("joining relay writer")??;
    Ok(())
}

/// Daemon capability: `decision_subscribe` streams every mailbox revision and
/// every review change.
const DECISION_SUBSCRIBE_CAPABILITY: &str = "decision_subscribe_v1";

/// The daemon's change stream, opened before the relay's `hello` so that the
/// `hello` claims only what is already being delivered.
enum MailboxUpdates {
    /// Mailbox changes only; reopened in place when it drops.
    Mailbox(CollaborationUpdateStream),
    /// Mailbox and review changes, claimed as
    /// [`tend::fleet::FLEET_DECISION_EVENTS_CAPABILITY`]: when it drops, the
    /// claim ends with this connection.
    Decisions(CollaborationUpdateStream),
}

impl MailboxUpdates {
    /// The widest stream this daemon gives. A refused decision stream costs
    /// only the claim: the mailbox stream still serves the connection.
    async fn subscribe(client: &Client, daemon: &[String]) -> Result<Option<Self>> {
        let has = |capability: &str| daemon.iter().any(|d| d == capability);
        if has(DECISION_SUBSCRIBE_CAPABILITY) {
            match client.decision_subscribe().await {
                Ok(stream) => return Ok(Some(Self::Decisions(stream))),
                Err(error) => {
                    tracing::warn!(%error, "decision stream refused; not offering its events");
                }
            }
        }
        if !has("collaboration_subscribe") {
            return Ok(None);
        }
        let stream = client
            .collaboration_subscribe()
            .await
            .context("subscribing to local collaboration changes")?;
        Ok(Some(Self::Mailbox(stream)))
    }

    /// The capability this stream backs in the relay's `hello`.
    fn decision_events(&self) -> Option<&'static str> {
        match self {
            Self::Mailbox(_) => None,
            Self::Decisions(_) => Some(tend::fleet::FLEET_DECISION_EVENTS_CAPABILITY),
        }
    }

    /// Send each revision to the controller until the relay's output closes
    /// or a claimed decision stream drops.
    async fn forward(
        mut self,
        client: Client,
        output: mpsc::Sender<RelayFrame>,
        topology_revision: Arc<AtomicU64>,
        history: Option<Arc<HomeHistory>>,
    ) {
        loop {
            let received = match &mut self {
                Self::Mailbox(stream) | Self::Decisions(stream) => stream.recv().await,
            };
            if let Some(slot) = &history {
                slot.invalidate();
            }
            let mailbox_revision = match (received, &mut self) {
                (Ok(Some(revision)), _) => revision,
                // Changes may already be lost and the hello still claims
                // them: the controller must reconnect and negotiate again.
                (received, Self::Decisions(_)) => {
                    let reason = match received {
                        Err(error) => format!("local decision stream failed: {error}"),
                        Ok(_) => "local decision stream closed".into(),
                    };
                    let _ = output.send(RelayFrame::ResyncRequired { reason }).await;
                    return;
                }
                (_, Self::Mailbox(stream)) => {
                    loop {
                        tokio::select! {
                            () = output.closed() => return,
                            () = tokio::time::sleep(Duration::from_secs(2)) => {},
                        }
                        if let Ok(reopened) = client.collaboration_subscribe().await {
                            *stream = reopened;
                            break;
                        }
                    }
                    // A fresh subscription alone cannot replay changes lost during disconnection.
                    0
                }
            };
            if output
                .send(RelayFrame::Keepalive {
                    revision: topology_revision.load(Ordering::SeqCst),
                    observed_at: OffsetDateTime::now_utc(),
                    mailbox_revision: Some(mailbox_revision),
                })
                .await
                .is_err()
            {
                return;
            }
        }
    }
}

/// How many request permits `request` takes: one per read of a batch. The
/// count is clamped because the batch is not validated yet.
fn request_reads(request: &RelayRequest) -> u32 {
    match request {
        RelayRequest::DecisionQueues { reads, .. } => match reads.len() {
            0 | 1 => 1,
            2 => 2,
            _ => 3,
        },
        _ => 1,
    }
}

/// Answer a batch of decision queue reads with one daemon request. Over a
/// daemon that does not batch them, or one whose batched answer would not
/// fit an IPC line, each runs concurrently as the single
/// [`RelayRequest::DecisionQueue`] it stands for (its own token and device
/// guard, [`handle_request`]) and fails alone. Each goes only over a
/// connection whose own `hello` lists its filter
/// ([`batch_filter_capability`]): the daemon may have been replaced since the
/// batch was tried. A batched request that fails
/// is every read's error, never retried as single reads: those would only
/// add load to a daemon that is already failing. An invalid batch is refused
/// whole, under the batch's own id, with nothing read.
///
/// The batched request needs no device guard of its own: every daemon that
/// lists the batch capability also redacts the device's view.
async fn answer_decision_batch(
    request_id: String,
    reads: Vec<DecisionQueueBatchRead>,
    client: &Client,
    backends: &[SharedBackend],
    revision: &Arc<AtomicU64>,
) -> Vec<RelayFrame> {
    if let Err(message) = tend::fleet::validate_decision_batch(&request_id, &reads) {
        return vec![RelayFrame::Error {
            request_id,
            code: "bad_request".into(),
            message,
        }];
    }
    match client.decision_queues_for_relay(&reads).await {
        Ok(Some(results)) => return decision_batch_frames(results, FLEET_MAX_FRAME_BYTES),
        Ok(None) => {}
        Err(error) => {
            let message = decision_batch_error(&error);
            let results = reads
                .into_iter()
                .map(|read| DecisionQueueBatchResult {
                    request_id: read.request_id,
                    external: read.external,
                    result: Err(message.into()),
                })
                .collect();
            return decision_batch_frames(results, FLEET_MAX_FRAME_BYTES);
        }
    }
    let reads = reads.into_iter().map(|read| async move {
        let DecisionQueueBatchRead {
            request_id,
            limit,
            external,
            if_unchanged,
        } = read;
        let client = match batch_filter_capability(external) {
            Some(capability) => client.requiring(capability),
            None => client.clone(),
        };
        let answer = handle_request(
            RelayRequest::DecisionQueue {
                request_id: request_id.clone(),
                limit,
                if_unchanged,
                external,
            },
            client,
            backends.to_vec(),
            Arc::clone(revision),
        )
        .await;
        DecisionQueueBatchResult {
            request_id,
            external,
            result: match answer {
                Ok(RelayFrame::Result { result, .. }) => Ok(result),
                Ok(_) => Err("unexpected answer to a decision queue read".into()),
                Err(error) => Err(relay_error_message(&error)),
            },
        }
    });
    let results = futures_util::future::join_all(reads).await;
    decision_batch_frames(results, FLEET_MAX_FRAME_BYTES)
}

/// What a daemon must list to apply `external` to a single queue read: an
/// older one ignores a filter it does not know and answers the whole queue.
/// The device's redaction (`Hide`) is required by [`handle_request`].
fn batch_filter_capability(external: tend::collaboration::ExternalCards) -> Option<&'static str> {
    use tend::collaboration::ExternalCards;
    match external {
        ExternalCards::Include => None,
        ExternalCards::Hide | ExternalCards::Only => {
            Some(tend::decision_queue::DECISION_EXTERNAL_FILTER_CAPABILITY)
        }
        ExternalCards::Ordinary => Some(tend::decision_queue::DECISION_ORDINARY_CAPABILITY),
    }
}

/// Why a batched queue read failed, in fixed words: the error itself may
/// name this host's socket path or carry the daemon's own text, and a
/// batch's error also answers the device's view.
fn decision_batch_error(error: &RuntimeError) -> &'static str {
    match error {
        RuntimeError::Timeout(_) => "reading the decision queue: tendd did not answer in time",
        RuntimeError::NotConnected(_) | RuntimeError::Disconnected => {
            "reading the decision queue: tendd is unavailable"
        }
        _ => "reading the decision queue: the batched read failed",
    }
}

/// One frame for the whole batch, or, when that would not fit in `limit`,
/// the frame each read would have had alone. A read too big even alone is
/// answered with an error rather than ending the connection.
fn decision_batch_frames(results: Vec<DecisionQueueBatchResult>, limit: usize) -> Vec<RelayFrame> {
    let batch = RelayFrame::DecisionQueues { results };
    if frame_fits(&batch, limit) {
        return vec![batch];
    }
    let RelayFrame::DecisionQueues { results } = batch else {
        unreachable!("built above")
    };
    results
        .into_iter()
        .map(|read| {
            let request_id = read.request_id;
            let frame = match read.result {
                Ok(result) => RelayFrame::Result {
                    request_id: request_id.clone(),
                    result,
                },
                Err(message) => RelayFrame::Error {
                    request_id: request_id.clone(),
                    code: "request_failed".into(),
                    message,
                },
            };
            if frame_fits(&frame, limit) {
                frame
            } else {
                RelayFrame::Error {
                    request_id,
                    code: "request_failed".into(),
                    message: format!("relay response exceeds {limit} bytes"),
                }
            }
        })
        .collect()
}

/// Whether `frame` and its newline, which the controller's
/// [`read_bounded_line`] counts, encode within `limit` bytes. Nothing is
/// buffered, and encoding stops at the limit.
fn frame_fits(frame: &RelayFrame, limit: usize) -> bool {
    struct Remaining(usize);
    impl std::io::Write for Remaining {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0 = self
                .0
                .checked_sub(bytes.len())
                .ok_or_else(|| std::io::Error::other("frame too large"))?;
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    serde_json::to_writer(Remaining(limit.saturating_sub(1)), frame).is_ok()
}

/// A `snapshot` answer. With `delta` (the request's, and the snapshots this
/// connection sent lately) it carries a token naming it, and when the
/// request's `basis` is one of those it travels as the changes from it.
async fn answer_snapshot(
    request_id: String,
    delta: Option<(&Mutex<SnapshotBases>, Option<String>)>,
    client: &Client,
    backends: &[SharedBackend],
    revision: Arc<AtomicU64>,
) -> Result<RelayFrame> {
    let snapshot = collect_snapshot(client, backends, revision).await?;
    let trusted_hubs = Some(trusted_hubs());
    let Some((sent, basis)) = delta else {
        return Ok(RelayFrame::Snapshot {
            request_id,
            snapshot,
            trusted_hubs,
            token: None,
        });
    };
    let token = Uuid::new_v4().simple().to_string();
    let mut sent = sent
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let changes = basis
        .as_deref()
        .and_then(|basis| sent.get(basis))
        .map(|held| RemoteSnapshotDelta::between(held, &snapshot))
        .transpose()
        .context("encoding the snapshot changes")?;
    sent.insert(token.clone(), snapshot.clone());
    drop(sent);
    Ok(match (changes, basis) {
        (Some(changes), Some(basis)) => RelayFrame::SnapshotDelta {
            request_id,
            basis,
            token,
            delta: Box::new(changes),
            trusted_hubs,
        },
        _ => RelayFrame::Snapshot {
            request_id,
            snapshot,
            trusted_hubs,
            token: Some(token),
        },
    })
}

/// Home reads 100 items plus one for pagination. A slot is dedicated
/// to this exact filtered view. A miss still takes the normal capability
/// checks. Do not reuse partial answers, errors or a previous request id.
async fn serve_history_burst(
    request: RelayRequest,
    client: Client,
    backends: Vec<SharedBackend>,
    revision: Arc<AtomicU64>,
    history: Option<&HomeHistory>,
) -> Result<RelayFrame> {
    let Some(slot) = history.filter(|_| {
        matches!(
            &request,
            RelayRequest::DecisionHistory {
                limit: 101,
                include_closures: false,
                hide_external: true,
                ..
            }
        )
    }) else {
        return handle_request(request, client, backends, revision).await;
    };
    let request_id = request.request_id().to_owned();
    let loaded = slot
        .read(Duration::from_secs(1), async {
            let frame = handle_request(request, client, backends, revision).await;
            if let Ok(RelayFrame::Result { result, .. }) = &frame {
                if let Some(page) = result
                    .decision_history
                    .as_deref()
                    .filter(|h| result.accepted && h.unavailable.is_empty())
                {
                    return Ok(page.clone());
                }
            }
            Err(frame)
        })
        .await;
    match loaded {
        Ok(page) => Ok(RelayFrame::Result {
            request_id,
            result: Box::new(FleetCommandResult::decision_history(page)),
        }),
        Err(frame) => frame,
    }
}

/// A paired device's read: answered only over a daemon that redacts it.
fn device_read(request: &RelayRequest) -> bool {
    match request {
        RelayRequest::Capture { device, .. }
        | RelayRequest::ReviewSubmissionCheck { device, .. }
        | RelayRequest::CollaborationGet { device, .. } => *device,
        RelayRequest::DecisionQueue { external, .. } => {
            *external == tend::collaboration::ExternalCards::Hide
        }
        RelayRequest::DecisionHistory { hide_external, .. } => *hide_external,
        RelayRequest::DecisionOlder { action, .. } => {
            action.surface == tend::collaboration_audit::DEVICE_SURFACE
        }
        _ => false,
    }
}

/// A paired device's write (an answer, Keep, Seen, Close all): answered
/// only over a daemon that treats the device flag as a device's
/// ([`tend::decision_queue::DEVICE_DECISIONS_CAPABILITY`]) on the connection
/// that carries it. A daemon rolled back under this relay would otherwise
/// ignore the flag and act as the owner, deciding an external card.
fn device_write(request: &RelayRequest) -> bool {
    match request {
        RelayRequest::DecisionKeep { keep, .. } => keep.device,
        RelayRequest::DecisionSeen { seen, .. } => seen.device,
        RelayRequest::DecisionCloseUnanswerable { close, .. } => close.device,
        RelayRequest::DecisionAnswer { device, .. }
        | RelayRequest::CollaborationReply { device, .. }
        | RelayRequest::CollaborationReplyContract { device, .. } => *device,
        _ => false,
    }
}

/// The capabilities the daemon on each connection must list for `request`
/// ([`device_read`], [`device_write`]); none for anything else.
fn required_capabilities(request: &RelayRequest) -> Vec<&'static str> {
    let mut required = Vec::new();
    if device_read(request) {
        required.push(tend::collaboration::redact::DEVICE_REDACTION_CAPABILITY);
    }
    if device_write(request) {
        required.push(tend::decision_queue::DEVICE_DECISIONS_CAPABILITY);
    }
    if matches!(request, RelayRequest::CollaborationCancel { .. }) {
        required.push(tend::collaboration::sender_cancel::SENDER_CANCEL_CAPABILITY);
    }
    if matches!(request, RelayRequest::CollaborationFollowupAttested { .. }) {
        required.push(tend::owner_attestation::DAEMON_FOLLOWUP_CAPABILITY);
    }
    if matches!(request, RelayRequest::DecisionApprovalAttested { .. }) {
        required.push(tend::owner_attestation::DAEMON_APPROVAL_CAPABILITY);
    }
    if matches!(request, RelayRequest::PersonCleanupAttested { .. }) {
        required.push(tend::owner_attestation::person::DAEMON_CAPABILITY);
    }
    required
}

/// Answer `request`. A device read ([`device_read`]) goes only over
/// connections whose own `hello` lists
/// [`tend::collaboration::redact::DEVICE_REDACTION_CAPABILITY`] (so a
/// daemon replaced under this relay by one without it is never asked), and
/// each of its daemon requests carries the device flag: the daemon answers
/// it already redacted, from its own store, in that one request (its
/// external row ids never leave it). A device write ([`device_write`])
/// goes only over connections whose `hello` lists
/// [`tend::decision_queue::DEVICE_DECISIONS_CAPABILITY`], whatever this
/// relay announced earlier: refused otherwise, nothing sent.
async fn handle_request(
    request: RelayRequest,
    client: Client,
    backends: Vec<SharedBackend>,
    revision: Arc<AtomicU64>,
) -> Result<RelayFrame> {
    let client = required_capabilities(&request)
        .into_iter()
        .fold(client, |client, capability| client.requiring(capability));
    Box::pin(answer_request(request, client, backends, revision)).await
}

#[allow(clippy::too_many_lines)] // exhaustive relay request dispatch
async fn answer_request(
    request: RelayRequest,
    client: Client,
    backends: Vec<SharedBackend>,
    revision: Arc<AtomicU64>,
) -> Result<RelayFrame> {
    match request {
        RelayRequest::Snapshot { request_id, .. } => {
            answer_snapshot(request_id, None, &client, &backends, revision).await
        }
        RelayRequest::Ping { request_id } => Ok(RelayFrame::Result {
            request_id,
            result: Box::new(FleetCommandResult::accepted("pong")),
        }),
        RelayRequest::Capture {
            request_id,
            pane,
            device,
        } => {
            if device {
                // This host's daemon captures the pane itself and redacts
                // it; a device gets the text only, never the raw bytes.
                let text = client
                    .device_capture(&pane)
                    .await
                    .context("capturing the pane for a device")?;
                return Ok(RelayFrame::Result {
                    request_id,
                    result: Box::new(FleetCommandResult::capture(text)),
                });
            }
            let backend = exact_backend(&backends, &pane).await?;
            let socket = pane.window.session.endpoint.socket.clone();
            let pane_id = pane.pane_id.clone();
            let capture = tokio::task::spawn_blocking(move || {
                backend.capture_pane_on(Some(&socket), &pane_id)
            })
            .await
            .context("capture task panicked")?;
            Ok(RelayFrame::Result {
                request_id,
                result: Box::new(FleetCommandResult::capture_with_raw(capture)),
            })
        }
        RelayRequest::CaptureWindow { request_id, window } => {
            if window.session.endpoint.host != HostKind::Tmux {
                bail!("window geometry is currently available only for tmux backends");
            }
            let backend = backends
                .iter()
                .find(|backend| backend.kind() == HostKind::Tmux)
                .cloned()
                .context("tmux backend is unavailable")?;
            let verify_backend = backend.clone();
            let verify_window = window.clone();
            let found = tokio::task::spawn_blocking(move || {
                look_again(
                    &verify_backend,
                    "%",
                    &verify_window.session.endpoint.socket,
                    |pane| PaneKey::from_pane(verify_backend.kind(), pane).window == verify_window,
                )
            })
            .await
            .context("window verification task panicked")?;
            match found {
                PaneLookup::Present => {}
                PaneLookup::Gone => bail!("exact window target is stale or no longer exists"),
                PaneLookup::Unread => bail!(unread_message("the window")),
            }
            let capture_window = window.clone();
            let capture = tokio::task::spawn_blocking(move || {
                let socket = capture_window.session.endpoint.socket.clone();
                let (geometries, zoomed) =
                    tend::tmux::layout::window_panes_on(Some(&socket), &capture_window.window_id);
                let visible = geometries
                    .into_iter()
                    .filter(|geometry| !zoomed || geometry.active)
                    .collect::<Vec<_>>();
                let mut panes = Vec::with_capacity(visible.len());
                for batch in visible.chunks(8) {
                    panes.extend(std::thread::scope(|scope| {
                        let handles = batch
                            .iter()
                            .map(|geometry| {
                                let backend = backend.clone();
                                let socket = socket.clone();
                                let geometry = geometry.clone();
                                scope.spawn(move || {
                                    let text = backend
                                        .capture_pane_on(Some(&socket), &geometry.pane_id)
                                        .map(sanitize_capture_text);
                                    FleetCapturedWindowPane { geometry, text }
                                })
                            })
                            .collect::<Vec<_>>();
                        handles
                            .into_iter()
                            .filter_map(|handle| handle.join().ok())
                            .collect::<Vec<_>>()
                    }));
                }
                FleetWindowCapture {
                    window: capture_window,
                    panes,
                    zoomed,
                    observed_at: OffsetDateTime::now_utc(),
                }
            })
            .await
            .context("window capture task panicked")?;
            Ok(RelayFrame::Result {
                request_id,
                result: Box::new(FleetCommandResult::window_capture(capture)),
            })
        }
        RelayRequest::SendPrompt {
            request_id,
            pane,
            text,
            submit,
            origin,
            force,
        } => {
            let backend = exact_backend(&backends, &pane).await?;
            if !backend.caps().send_text {
                bail!("{} backend does not support text injection", backend.kind());
            }
            let socket = pane.window.session.endpoint.socket.clone();
            let pane_id = pane.pane_id.clone();
            // A gated prompt goes through this host's daemon, whose
            // send_prompt holds the pane input guard across the final row
            // read, the idle gate and the typing. A daemon without the gate
            // would ignore `force`, so refuse rather than type ungated.
            if force == Some(false) {
                let hello = client
                    .hello(std::time::Duration::from_secs(3))
                    .await
                    .context("ask this host's daemon for the idle gate")?;
                let gate = tend::prompt_delivery::SEND_PROMPT_STATE_GATE_CAPABILITY;
                if !hello
                    .capabilities
                    .iter()
                    .any(|capability| capability == gate)
                {
                    bail!(
                        "{}: this host's tendd cannot check that the target is idle (no {gate}); nothing was sent",
                        tend::prompt_delivery::TARGET_NOT_IDLE
                    );
                }
                let outcome = client
                    .send_prompt_with_gate(
                        &pane_id,
                        &text,
                        submit,
                        Some(&socket),
                        None,
                        Some(false),
                        Some(tend::PromptOrigin::declared(origin)),
                    )
                    .await
                    .map_err(|error| match error {
                        // The daemon goes on with a request nobody waits for.
                        tend::ipc::RuntimeError::Timeout(_)
                        | tend::ipc::RuntimeError::Disconnected => anyhow::anyhow!(
                            "this host's tendd did not confirm the prompt ({error}); it may have \
                             been typed. Look at the pane before sending it again"
                        ),
                        error => anyhow::anyhow!("{error}"),
                    })?;
                return Ok(RelayFrame::Result {
                    request_id,
                    result: Box::new(FleetCommandResult::sent(outcome)),
                });
            }
            // Register with this host's daemon before typing, so the hook
            // reporting the prompt carries its origin. A daemon without
            // prompt_origin_v1 refuses; the prompt then stays unknown.
            let expected = if submit && !text.is_empty() {
                client
                    .expect_prompt(
                        &pane_id,
                        Some(&socket),
                        &text,
                        tend::PromptOrigin::declared(origin),
                    )
                    .await
                    .ok()
                    .flatten()
            } else {
                None
            };
            let outcome = tokio::task::spawn_blocking(move || {
                // Called refused, a text that did land would be sent again.
                match backend.send_prompt_text_checked(Some(&socket), &pane_id, &text) {
                    TextSend::Sent => {}
                    TextSend::Refused => {
                        return Err("backend refused text injection".to_owned());
                    }
                    TextSend::Unknown => {
                        return Err("backend did not confirm text injection; it may have been \
                                    typed"
                            .to_owned());
                    }
                }
                let submitted = if submit {
                    std::thread::sleep(tend::backend::prompt_submit_grace(&pane_id));
                    backend.send_text_on(Some(&socket), &pane_id, "\r")
                } else {
                    false
                };
                Ok(tend::ipc::SendPromptOutcome {
                    sent: true,
                    submitted,
                    submission_confirmed: None,
                })
            })
            .await
            .context("send task panicked")?;
            if !outcome.as_ref().is_ok_and(|outcome| outcome.submitted) {
                if let Some(token) = expected {
                    let _ = client.forget_expected_prompt(token).await;
                }
            }
            let outcome = outcome.map_err(anyhow::Error::msg)?;
            Ok(RelayFrame::Result {
                request_id,
                result: Box::new(FleetCommandResult::sent(outcome)),
            })
        }
        RelayRequest::WorktreeInventory { request_id } => {
            // One scan at a time; the scan bounds itself (see
            // `tend::worktree_inventory::SCAN_BUDGET`).
            static SCAN: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(1);
            let Ok(_permit) = SCAN.try_acquire() else {
                bail!("a worktree check is already running on this host");
            };
            let rows = tokio::task::spawn_blocking(|| {
                tend::worktree_inventory::inventory(
                    false,
                    Some(tend::worktree_inventory::FLEET_MAX_ROWS),
                )
            })
            .await
            .context("worktree inventory task panicked")?;
            Ok(RelayFrame::Result {
                request_id,
                result: Box::new(FleetCommandResult::worktrees(rows)),
            })
        }
        RelayRequest::DecisionQueue {
            request_id,
            limit,
            if_unchanged,
            external,
        } => {
            // As this host's operator console: the controller asking holds
            // the operator's Fleet control. `external` (a paired device's
            // read) is applied by this host's daemon, to the token too.
            let origin = tend::decision_queue::operator_origin();
            // A controller polling an unchanged queue gets its token back,
            // not the whole queue again. The daemon checks the token against
            // its own fresh read, so the queue does not cross IPC either; a
            // daemon that answers in full (an older one) is compared here.
            // `_for_relay` tags the daemon's audit line (`decision_relay`)
            // and nothing else: no authority, no identity.
            let result = match if_unchanged {
                Some(token) => match client
                    .decision_queue_if_changed_for_relay(&origin, limit, external, &token)
                    .await
                    .context("reading the decision queue")?
                {
                    Some(queue) => {
                        FleetCommandResult::decision_queue_since(queue, Some(token.as_str()))
                    }
                    None => FleetCommandResult::decision_queue_unchanged(token),
                },
                None => FleetCommandResult::decision_queue_since(
                    client
                        .decision_queue_filtered_for_relay(&origin, limit, external)
                        .await
                        .context("reading the decision queue")?,
                    None,
                ),
            };
            Ok(RelayFrame::Result {
                request_id,
                result: Box::new(result),
            })
        }
        // Answered before dispatch ([`answer_decision_batch`]).
        RelayRequest::DecisionQueues { .. } => {
            bail!("a decision queue batch is not a single request")
        }
        RelayRequest::DecisionHistory {
            request_id,
            limit,
            include_closures,
            hide_external,
        } => {
            // As this host's operator console, like the queue.
            let history = client
                .decision_history_filtered(
                    &tend::decision_queue::operator_origin(),
                    limit,
                    include_closures,
                    hide_external,
                )
                .await
                .context("reading the decision history")?;
            Ok(RelayFrame::Result {
                request_id,
                result: Box::new(FleetCommandResult::decision_history(history)),
            })
        }
        RelayRequest::ReviewEvidenceDiff {
            request_id,
            review_id,
        } => {
            let evidence = client
                .review_evidence_diff(&review_id)
                .await
                .context("reading the review diff")?;
            Ok(RelayFrame::Result {
                request_id,
                result: Box::new(FleetCommandResult::review_evidence_diff(evidence)),
            })
        }
        RelayRequest::ReviewSubmissionCheck {
            request_id,
            check,
            device,
        } => {
            let receipt = client.review_submission_check(&check, device).await?;
            Ok(RelayFrame::Result {
                request_id,
                result: Box::new(FleetCommandResult::review_submission_check(receipt)),
            })
        }
        RelayRequest::StartRecovery {
            request_id,
            recovery,
            target,
        } => {
            let request = client.start_recovery(&recovery, &target).await?;
            Ok(RelayFrame::Result {
                request_id,
                result: Box::new(FleetCommandResult::collaboration_request(request)),
            })
        }
        RelayRequest::TaskFinish {
            request_id,
            request,
            target,
        } => {
            let answer = match client.task_finish(&request, Some(&target)).await {
                Ok(answer) => answer,
                Err(tend::ipc::RuntimeError::NotConnected(_)) => {
                    tend::task_control::finish_offline(&request, "The owning daemon")
                }
                Err(error) => return Err(error).context("finishing the task on its owning daemon"),
            };
            Ok(RelayFrame::Result {
                request_id,
                result: Box::new(FleetCommandResult::task_finish(answer)),
            })
        }
        RelayRequest::ReviewDispose {
            request_id,
            dispose,
        } => {
            // As this host's operator: the controller asking holds the
            // operator's Fleet control and authenticated the person.
            let outcome = client
                .review_dispose_exactly(&dispose)
                .await
                .context("deciding the review item")?;
            Ok(RelayFrame::Result {
                request_id,
                result: Box::new(FleetCommandResult::review_dispose(outcome)),
            })
        }
        RelayRequest::DecisionAnswer {
            request_id,
            collaboration_request_id,
            status,
            body,
            generation,
            submission,
            device,
        } => {
            let origin = tend::decision_queue::operator_origin();
            let stored = client
                .collaboration_get(&origin, &collaboration_request_id)
                .await?;
            if tend::collaboration::start_failed::is_start_item(&stored) {
                bail!(tend::collaboration::start_failed::NEEDS_OPERATE);
            }
            // The store checks the generation and key itself.
            let request = client
                .collaboration_reply_as_operator(
                    &origin,
                    &collaboration_request_id,
                    status,
                    &body,
                    generation,
                    &submission,
                    device,
                )
                .await
                .map_err(|error| anyhow::anyhow!("{error}"))?;
            Ok(RelayFrame::Result {
                request_id,
                result: Box::new(FleetCommandResult::collaboration_request(request)),
            })
        }
        RelayRequest::DecisionKeep { request_id, keep } => {
            // As this host's operator, like a review decision; the daemon
            // records where it came from in its collaboration audit.
            let kept = client
                .decision_keep_from_fleet(&keep)
                .await
                // The holding daemon's own reason (not found, not in that
                // episode) is what the person needs to see.
                .map_err(|error| anyhow::anyhow!("keeping the question: {error}"))?;
            Ok(RelayFrame::Result {
                request_id,
                result: Box::new(FleetCommandResult::decision_keep(kept)),
            })
        }
        RelayRequest::DecisionSeen { request_id, seen } => {
            let outcome = client
                .decision_seen_from_fleet(&seen)
                .await
                .map_err(|error| anyhow::anyhow!("marking the FYI seen: {error}"))?;
            Ok(RelayFrame::Result {
                request_id,
                result: Box::new(FleetCommandResult::decision_seen(outcome)),
            })
        }
        RelayRequest::DecisionOutside { request_id, action } => {
            client.decision_outside(&action).await?;
            Ok(RelayFrame::Result {
                request_id,
                result: Box::new(FleetCommandResult::accepted("waiting status recorded")),
            })
        }
        RelayRequest::DecisionOlder { request_id, action } => {
            let receipts = client.decision_older(&action).await?;
            Ok(RelayFrame::Result {
                request_id,
                result: Box::new(FleetCommandResult::decision_older(receipts)),
            })
        }
        RelayRequest::DecisionCloseUnanswerable { request_id, close } => {
            // The daemon revalidates every pair under its own locks and
            // refuses while this host's Close all is off.
            let outcome = client
                .decision_close_unanswerable_from_fleet(&close)
                .await
                // Including Close all switched off since this relay's hello.
                .map_err(|error| anyhow::anyhow!("closing the questions: {error}"))?;
            Ok(RelayFrame::Result {
                request_id,
                result: Box::new(FleetCommandResult::decision_close_unanswerable(outcome)),
            })
        }
        RelayRequest::ServerInventory { request_id } => {
            static SCAN: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(1);
            let Ok(_permit) = SCAN.try_acquire() else {
                bail!("a server check is already running on this host");
            };
            // Without the daemon's agents, rows lean on worktrees and the
            // reply says attribution was partial; never an empty agent list
            // passed off as "no agents".
            let agents = client.snapshot().await.map_err(|error| error.to_string());
            let inventory = tokio::task::spawn_blocking(move || {
                tend::listener_inventory::inventory(
                    &agents,
                    Some(tend::worktree_inventory::FLEET_MAX_ROWS),
                )
            })
            .await
            .context("server inventory task panicked")?;
            Ok(RelayFrame::Result {
                request_id,
                result: Box::new(FleetCommandResult::servers(inventory)),
            })
        }
        RelayRequest::WorktreeChange { request_id, change } => {
            // The change takes the host-wide lock and bounds itself (see
            // `tend::worktree_change`).
            let outcomes =
                tokio::task::spawn_blocking(move || tend::worktree_change::change(&change))
                    .await
                    .context("worktree change task panicked")?
                    .map_err(anyhow::Error::msg)?;
            Ok(RelayFrame::Result {
                request_id,
                result: Box::new(FleetCommandResult::worktree_changes(outcomes)),
            })
        }
        RelayRequest::SendKeys {
            request_id,
            pane,
            keys,
        } => {
            if keys.is_empty() || keys.len() > tend::fleet::FLEET_MAX_KEYS {
                bail!("send_keys takes 1 to {} keys", tend::fleet::FLEET_MAX_KEYS);
            }
            let backend = exact_backend(&backends, &pane).await?;
            if !backend.caps().send_text {
                bail!("{} backend does not support key input", backend.kind());
            }
            let socket = pane.window.session.endpoint.socket.clone();
            let pane_id = pane.pane_id.clone();
            let pressed = tokio::task::spawn_blocking(move || {
                tend::fleet::press_keys(backend.as_ref(), Some(&socket), &pane_id, &keys)
            })
            .await
            .context("key task panicked")?;
            if !pressed {
                bail!("backend refused key input");
            }
            Ok(RelayFrame::Result {
                request_id,
                result: Box::new(FleetCommandResult::sent(tend::ipc::SendPromptOutcome {
                    sent: true,
                    submitted: false,
                    submission_confirmed: None,
                })),
            })
        }
        RelayRequest::WorkCommand {
            request_id,
            args,
            stdin,
        } => {
            // The controller already applied this allowlist; a relay never
            // trusts that and refuses anything else before a process exists.
            work_control::validate_work_command(
                &args,
                stdin.as_deref(),
                WorkCommandSurface::Relay,
            )?;
            let binary = std::env::current_exe().context("locating this tend binary")?;
            let limits = WorkCommandLimits::for_args(&args);
            let output = work_control::execute_work_command(
                &binary,
                &args,
                stdin.as_deref(),
                Some(client.socket()),
                limits,
            )
            .await?;
            Ok(RelayFrame::Result {
                request_id,
                result: Box::new(FleetCommandResult::command(output)),
            })
        }
        RelayRequest::CollaborationSend {
            request_id,
            pane,
            request,
            session,
        }
        | RelayRequest::CollaborationSendContract {
            request_id,
            pane,
            request,
            session,
        } => {
            request
                .validate_fleet_contract()
                .map_err(anyhow::Error::msg)?;
            exact_backend(&backends, &pane).await?;
            let origin = collaboration_origin(&pane, true);
            // `fleet_collaboration_session_v1`: a pinned send reaches that
            // session or nobody, never a successor in the same pane.
            let target = match session {
                Some(session) => format!("session:{session}"),
                None => format!("pane:{}", pane.pane_id),
            };
            let request = match client
                .collaboration_send_or_refusal(&origin, &target, &request)
                .await
                .context("sending collaboration request")?
            {
                Ok(request) => request,
                // The mailbox refused it before storing anything: say which
                // refusal in the frame's code, with the same message as
                // before for a controller that predates the code.
                Err((refusal, message)) => {
                    return Ok(RelayFrame::Error {
                        request_id,
                        code: refusal.relay_code().into(),
                        message: format!(
                            "sending collaboration request: {}",
                            refusal.fleet_message(&message)
                        ),
                    })
                }
            };
            Ok(RelayFrame::Result {
                request_id,
                result: Box::new(FleetCommandResult::collaboration_request(request)),
            })
        }
        RelayRequest::CollaborationFollowupAttested {
            request_id,
            pane,
            input,
            attestation,
        } => {
            exact_backend(&backends, &pane).await?;
            // As the console, as any follow-up; the daemon verifies the
            // hub's attestation and builds the request itself.
            let origin = collaboration_origin(&pane, true);
            let request = match client
                .collaboration_followup_attested_or_refusal(&origin, &input, &attestation)
                .await
                .map_err(|error| anyhow::anyhow!("{error}"))?
            {
                Ok(request) => request,
                // A definite mailbox refusal keeps its type, as for a send.
                Err((refusal, message)) => {
                    return Ok(RelayFrame::Error {
                        request_id,
                        code: refusal.relay_code().into(),
                        message: format!(
                            "sending collaboration request: {}",
                            refusal.fleet_message(&message)
                        ),
                    })
                }
            };
            Ok(RelayFrame::Result {
                request_id,
                result: Box::new(FleetCommandResult::collaboration_request(request)),
            })
        }
        RelayRequest::DecisionApprovalAttested {
            request_id,
            input,
            attestation,
        } => {
            // As this host's operator console, as a keyed decision; the
            // daemon verifies the hub's attestation and records it.
            let request = client
                .collaboration_approval_attested(
                    &tend::decision_queue::operator_origin(),
                    &input,
                    &attestation,
                )
                .await
                .map_err(|error| anyhow::anyhow!("{error}"))?;
            Ok(RelayFrame::Result {
                request_id,
                result: Box::new(FleetCommandResult::collaboration_request(request)),
            })
        }
        RelayRequest::PersonCleanupAttested {
            request_id,
            action,
            attestation,
        } => {
            let origin = tend::decision_queue::operator_origin();
            let seen = client
                .person_cleanup_attested(&origin, &action, &attestation)
                .await
                .map_err(|error| anyhow::anyhow!("{error}"))?;
            Ok(RelayFrame::Result {
                request_id,
                result: Box::new(FleetCommandResult::person_cleanup(seen)),
            })
        }
        RelayRequest::CollaborationMailbox {
            request_id,
            pane,
            operator_only,
            if_unchanged,
        } => {
            if !operator_only {
                exact_backend(&backends, &pane).await?;
            }
            let snapshot = client
                .collaboration_mailbox_snapshot(
                    &collaboration_origin(&pane, true),
                    operator_only,
                    if_unchanged.as_deref(),
                )
                .await
                .context("reading collaboration mailbox")?;
            Ok(RelayFrame::Result {
                request_id,
                result: Box::new(FleetCommandResult::collaboration_snapshot(snapshot)),
            })
        }
        RelayRequest::CollaborationGet {
            request_id,
            pane,
            collaboration_request_id,
            peek,
            device,
        } => {
            let origin = collaboration_origin(&pane, true);
            // The cause stays in the message: a dashboard tells "the host
            // has no such request" from "no answer" by it. A device's read
            // never acknowledges, and the daemon answers an external row as
            // an unknown id.
            let request = if device {
                client
                    .collaboration_peek_for_device(&origin, &collaboration_request_id)
                    .await
            } else if peek {
                client
                    .collaboration_peek(&origin, &collaboration_request_id)
                    .await
            } else {
                client
                    .collaboration_get(&origin, &collaboration_request_id)
                    .await
            }
            .map_err(|error| anyhow::anyhow!("reading collaboration request: {error}"))?;
            Ok(RelayFrame::Result {
                request_id,
                result: Box::new(FleetCommandResult::collaboration_request(request)),
            })
        }
        RelayRequest::CollaborationClaim { request_id, pane } => {
            exact_backend(&backends, &pane).await?;
            let agent = collaboration_origin(&pane, false);
            let incoming = client
                .collaboration_claim_recent_mailbox(&agent)
                .await
                .context("claiming collaboration inbox")?;
            Ok(RelayFrame::Result {
                request_id,
                result: Box::new(FleetCommandResult::collaboration_mailbox(
                    incoming,
                    Vec::new(),
                )),
            })
        }
        RelayRequest::CollaborationUpdate {
            request_id,
            pane,
            collaboration_request_id,
            body,
        } => {
            let request = client
                .collaboration_update(
                    &collaboration_origin(&pane, true),
                    &collaboration_request_id,
                    &body,
                )
                .await?;
            Ok(RelayFrame::Result {
                request_id,
                result: Box::new(FleetCommandResult::collaboration_request(request)),
            })
        }
        RelayRequest::CollaborationCancel {
            request_id,
            collaboration_request_id,
            sender,
        } => {
            // A relayed request is the console's here; the daemon matches
            // the node and agent it was sent from.
            if sender.source_node_id.is_none() {
                anyhow::bail!("a relayed cancel must name the node it comes from");
            }
            let request = client
                .collaboration_cancel_by_sender(
                    &tend::decision_queue::operator_origin(),
                    &collaboration_request_id,
                    &sender,
                )
                .await
                .map_err(|error| anyhow::anyhow!("{error}"))?;
            Ok(RelayFrame::Result {
                request_id,
                result: Box::new(FleetCommandResult::collaboration_request(request)),
            })
        }
        RelayRequest::CollaborationReply {
            request_id,
            pane,
            collaboration_request_id,
            status,
            body,
            report,
            device,
        }
        | RelayRequest::CollaborationReplyContract {
            request_id,
            pane,
            collaboration_request_id,
            status,
            body,
            report,
            device,
        } => {
            let agent = collaboration_origin(&pane, false);
            let stored = client
                .collaboration_get(
                    &collaboration_origin(&pane, true),
                    &collaboration_request_id,
                )
                .await?;
            // Start recovery has its own operate-authorized relay request.
            if tend::collaboration::start_failed::is_start_item(&stored) {
                anyhow::bail!(tend::collaboration::start_failed::NEEDS_OPERATE);
            }
            if !stored.to.console {
                exact_backend(&backends, &pane).await?;
            }
            let agent = if stored.to.console {
                collaboration_origin(&pane, true)
            } else {
                agent
            };
            let reply = client
                .collaboration_reply_report_view_as(
                    &agent,
                    &collaboration_request_id,
                    status,
                    &body,
                    &[],
                    report.as_ref(),
                    tend::collaboration::CollaborationReadView::Full,
                    device,
                )
                .await;
            // A device's refusal reaches the controller in the daemon's own
            // words ("request not found: ..."), as for an unknown id.
            let request = if device {
                reply.map_err(|error| anyhow::anyhow!("{error}"))?
            } else {
                reply.context("replying to collaboration request")?
            };
            Ok(RelayFrame::Result {
                request_id,
                result: Box::new(FleetCommandResult::collaboration_request(request)),
            })
        }
    }
}

fn collaboration_origin(pane: &PaneKey, console: bool) -> CollaborationOrigin {
    let endpoint = &pane.window.session.endpoint;
    CollaborationOrigin {
        exact_session: false,
        pane: pane.pane_id.clone(),
        socket: matches!(endpoint.host, HostKind::Tmux | HostKind::Rmux)
            .then(|| endpoint.socket.clone()),
        console,
        agent_session_id: None,
    }
}

/// Looks once: this relay does not know when its controller gives up, and what
/// goes ahead after a longer look may be asked for a second time by then.
async fn exact_backend(backends: &[SharedBackend], key: &PaneKey) -> Result<SharedBackend> {
    let backend = backends
        .iter()
        .find(|backend| backend.kind() == key.window.session.endpoint.host)
        .cloned()
        .with_context(|| {
            format!(
                "{} backend is unavailable",
                key.window.session.endpoint.host
            )
        })?;
    let (scan_backend, wanted) = (backend.clone(), key.clone());
    let found = tokio::task::spawn_blocking(move || {
        look(
            &scan_backend,
            &wanted.pane_id,
            &wanted.window.session.endpoint.socket,
            |pane| PaneKey::from_pane(scan_backend.kind(), pane) == wanted,
        )
    })
    .await
    .context("pane scan task panicked")?;
    present(found, key)?;
    Ok(backend)
}

/// Refuse a target that is gone, and one that could not be checked, each in
/// its own words.
fn present(found: PaneLookup, key: &PaneKey) -> Result<()> {
    match found {
        PaneLookup::Present => Ok(()),
        PaneLookup::Gone => bail!("exact pane target is stale or no longer exists"),
        PaneLookup::Unread => bail!(unread_message(&format!("pane {}", key.pane_id))),
    }
}

async fn collect_snapshot(
    client: &Client,
    backends: &[SharedBackend],
    revision: Arc<AtomicU64>,
) -> Result<RemoteSnapshot> {
    // Pin before any scans. Transitions that happen during collection receive
    // a strictly newer revision and therefore remain applicable regardless of
    // whether their frame is queued before or after this snapshot frame.
    let snapshot_revision = revision.load(Ordering::SeqCst);
    let pane_tasks: Vec<_> = backends
        .iter()
        .map(|backend| {
            let backend = backend.clone();
            tokio::task::spawn_blocking(move || backend.list_panes())
        })
        .collect();
    let session_tasks: Vec<_> = backends
        .iter()
        .map(|backend| {
            let kind = backend.kind();
            tokio::task::spawn_blocking(move || sessions_for_backend(kind))
        })
        .collect();
    // Each agent record with its own public fields when the daemon
    // classifies them (an older daemon ignores the ask and its records
    // carry no list: the controller reads them without free text).
    let agents = client
        .snapshot_with_public_omissions()
        .await
        .context("reading local agent snapshot")?;
    // The Runs this host owns; an older daemon without the read leaves
    // them out rather than failing the snapshot.
    let (pipeline_runs, owned_tasks, backlog, scheduled) = tokio::join!(
        client.pipeline_runs(),
        client.work_backlog(Some(tend::work::WorkStage::Done)),
        client.work_backlog(Some(tend::work::WorkStage::Queued)),
        client.work_queue_list(false),
    );
    // Accepted tasks it holds the record of, for tasks that ran without a
    // Run; likewise left out by an older daemon.
    let owned_tasks = owned_tasks
        .map(|records| tend::fleet::accepted_tasks(&records, OffsetDateTime::now_utc()))
        .unwrap_or_default();
    let mut panes = Vec::new();
    for task in pane_tasks {
        panes.extend(task.await.context("pane scan task panicked")?);
    }
    let mut sessions = Vec::new();
    for task in session_tasks {
        sessions.extend(task.await.context("session scan task panicked")?);
    }
    let paths = agents
        .iter()
        .filter_map(|a| a.cwd.clone())
        .chain(panes.iter().map(|pane| pane.current_path.clone()))
        .collect::<Vec<_>>();
    let roots = tokio::task::spawn_blocking(move || tend::home_board::checkout_roots(paths))
        .await
        .unwrap_or_default();
    let projects = tend::home_board::ProjectObservation {
        roots,
        backlog: backlog
            .ok()
            .map(|records| tend::home_board::backlog_events(&records)),
        scheduled: scheduled
            .ok()
            .and_then(|queue| tend::home_board::scheduled_events(&queue)),
    };
    Ok(RemoteSnapshot {
        revision: snapshot_revision,
        observed_at: OffsetDateTime::now_utc(),
        agents,
        panes,
        sessions,
        backends: backend_info(backends),
        pipeline_runs: pipeline_runs.unwrap_or_default(),
        owned_tasks,
        projects,
    })
}

fn sessions_for_backend(kind: HostKind) -> Vec<SessionInfo> {
    match kind {
        HostKind::Tmux => tend::tmux::list_sessions().unwrap_or_default(),
        HostKind::Herdr => {
            let socket = tend::backend::herdr::default_socket_path();
            tend::backend::herdr::herdr_list_workspaces(&socket)
                .into_iter()
                .map(|workspace| SessionInfo {
                    group: None,
                    session_id: workspace.id,
                    name: workspace.label,
                    attached_clients: 0,
                })
                .collect()
        }
        HostKind::Cmux | HostKind::Rmux | HostKind::Zellij => Vec::new(),
    }
}

fn backend_info(backends: &[SharedBackend]) -> Vec<FleetBackendInfo> {
    backends
        .iter()
        .map(|backend| FleetBackendInfo::new(backend.kind(), backend.caps()))
        .collect()
}

/// The hubs this host's daemon accepts owner attestations from, for the
/// hello: node ids only. Unreadable or absent reads as none.
fn trusted_hubs() -> Vec<tend::fleet::NodeId> {
    tend::owner_attestation::TrustPaths::default_paths()
        .and_then(|paths| tend::owner_attestation::TrustedHubs::load(&paths.trusted_hubs).ok())
        .map(|trusted| trusted.hubs.into_iter().map(|hub| hub.node_id).collect())
        .unwrap_or_default()
}

fn hostname() -> String {
    tend::fleet::local_hostname().unwrap_or_else(|| "unknown".into())
}

fn boot_id() -> String {
    tend::fleet::local_boot_id().unwrap_or_else(|| format!("relay-{}", tend::NodeId::generate()))
}

/// Encode an exact target into a shell-token-safe hexadecimal argument for a
/// separate `ssh -t` attach channel. The target remains validated remotely.
pub(crate) fn encode_attach_token(target: &GlobalPaneRef) -> Result<String> {
    let bytes = serde_json::to_vec(target)?;
    let mut token = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        write!(&mut token, "{byte:02x}").expect("writing to a String cannot fail");
    }
    Ok(token)
}

fn decode_attach_token(token: &str) -> Result<GlobalPaneRef> {
    if token.is_empty() || !token.len().is_multiple_of(2) || token.len() > 64 * 1024 {
        bail!("invalid remote attach token length");
    }
    let bytes = token
        .as_bytes()
        .as_chunks::<2>()
        .0
        .iter()
        .map(|pair| {
            let pair = std::str::from_utf8(pair)?;
            u8::from_str_radix(pair, 16).map_err(anyhow::Error::from)
        })
        .collect::<Result<Vec<_>>>()?;
    serde_json::from_slice(&bytes).context("decoding remote attach target")
}

struct TmuxFitGuard {
    socket: String,
    window_target: String,
    pane: String,
    previous_pane: String,
    previous_dimensions: Option<(String, String)>,
    previous_window_size: Option<String>,
    zoomed_by_us: bool,
    /// The window was zoomed on another pane; selecting ours cleared it.
    rezoom_previous: bool,
}

impl TmuxFitGuard {
    fn begin(pane: &PaneKey) -> Result<Option<Self>> {
        if pane.window.session.endpoint.host != HostKind::Tmux {
            return Ok(None);
        }
        let socket = pane.window.session.endpoint.socket.clone();
        let window_target = format!(
            "{}:{}",
            pane.window.session.session_id, pane.window.window_id
        );
        let previous_window_size = tend::tmux::capture_control_on(
            Some(&socket),
            &[
                "show-options",
                "-w",
                "-q",
                "-v",
                "-t",
                &window_target,
                "window-size",
            ],
        )?
        .trim()
        .to_string();
        let previous_window_size =
            (!previous_window_size.is_empty()).then_some(previous_window_size);
        let previous_pane = tend::tmux::capture_control_on(
            Some(&socket),
            &["display-message", "-p", "-t", &window_target, "#{pane_id}"],
        )?
        .trim()
        .to_string();
        let previous_dimensions = tend::tmux::capture_control_on(
            Some(&socket),
            &[
                "display-message",
                "-p",
                "-t",
                &window_target,
                "#{window_width} #{window_height}",
            ],
        )?;
        let mut dimensions = previous_dimensions.split_whitespace();
        let previous_dimensions = dimensions
            .next()
            .zip(dimensions.next())
            .map(|(width, height)| (width.to_string(), height.to_string()));
        let was_zoomed = window_zoomed(&socket, &pane.pane_id)?;
        let mut guard = Self {
            socket,
            window_target,
            pane: pane.pane_id.clone(),
            previous_pane,
            previous_dimensions,
            previous_window_size,
            zoomed_by_us: false,
            rezoom_previous: false,
        };
        tend::tmux::run_control_on(
            Some(&guard.socket),
            &[
                "set-option",
                "-w",
                "-t",
                &guard.window_target,
                "window-size",
                "latest",
            ],
        )?;
        tend::tmux::run_control_on(Some(&guard.socket), &["select-pane", "-t", &guard.pane])?;
        // Selecting another pane unzooms the window: mark the earlier pane's
        // zoom for restoring before anything else can fail, then read it
        // again.
        guard.rezoom_previous = was_zoomed && guard.previous_pane != guard.pane;
        // A failed read falls back to what select-pane does: selecting the
        // active pane keeps its zoom, selecting another clears it.
        let zoomed_now = window_zoomed(&guard.socket, &guard.pane)
            .unwrap_or(was_zoomed && guard.previous_pane == guard.pane);
        if zoomed_now {
            guard.rezoom_previous = false;
        }
        if !zoomed_now {
            tend::tmux::run_control_on(
                Some(&guard.socket),
                &["resize-pane", "-Z", "-t", &guard.pane],
            )?;
            guard.zoomed_by_us = true;
        }
        Ok(Some(guard))
    }
}

/// Whether the window holding `pane` is zoomed.
fn window_zoomed(socket: &str, pane: &str) -> Result<bool> {
    Ok(tend::tmux::capture_control_on(
        Some(socket),
        &["display-message", "-p", "-t", pane, "#{window_zoomed_flag}"],
    )?
    .trim()
        == "1")
}

impl Drop for TmuxFitGuard {
    fn drop(&mut self) {
        if self.zoomed_by_us {
            let _ = tend::tmux::run_control_on(
                Some(&self.socket),
                &["resize-pane", "-Z", "-t", &self.pane],
            );
        }
        if !self.previous_pane.is_empty() && self.previous_pane != self.pane {
            let _ = tend::tmux::run_control_on(
                Some(&self.socket),
                &["select-pane", "-t", &self.previous_pane],
            );
            if self.rezoom_previous {
                let _ = tend::tmux::run_control_on(
                    Some(&self.socket),
                    &["resize-pane", "-Z", "-t", &self.previous_pane],
                );
            }
        }
        if let Some((width, height)) = self.previous_dimensions.as_ref() {
            let _ = tend::tmux::run_control_on(
                Some(&self.socket),
                &[
                    "resize-window",
                    "-t",
                    &self.window_target,
                    "-x",
                    width,
                    "-y",
                    height,
                ],
            );
        }
        if let Some(previous) = self.previous_window_size.as_deref() {
            let _ = tend::tmux::run_control_on(
                Some(&self.socket),
                &[
                    "set-option",
                    "-w",
                    "-t",
                    &self.window_target,
                    "window-size",
                    previous,
                ],
            );
        } else {
            let _ = tend::tmux::run_control_on(
                Some(&self.socket),
                &[
                    "set-option",
                    "-w",
                    "-u",
                    "-t",
                    &self.window_target,
                    "window-size",
                ],
            );
        }
    }
}

pub(crate) fn remote_attach(token: &str, fit: bool) -> Result<()> {
    let target = decode_attach_token(token)?;
    let id_path = tend::paths::default_node_id_file()
        .context("no data directory is available for the fleet host id")?;
    let local = load_or_create_node_id(&id_path)?;
    if target.node_id != local {
        bail!(
            "attach target belongs to node {}, not this node {local}",
            target.node_id
        );
    }
    let backend = tend::active_backends()
        .into_iter()
        .find(|backend| backend.kind() == target.pane.window.session.endpoint.host)
        .context("target backend is unavailable")?;
    let found = look_again(
        &backend,
        &target.pane.pane_id,
        &target.pane.window.session.endpoint.socket,
        |pane| PaneKey::from_pane(backend.kind(), pane) == target.pane,
    );
    present(found, &target.pane)?;
    if fit {
        crate::interactive_child::capture_hangups();
    }
    let _fit_guard = fit
        .then(|| TmuxFitGuard::begin(&target.pane))
        .transpose()?
        .flatten();
    crate::jump_to_topology_pane(&target.pane);
    Ok(())
}

/// Keep and Close all are offered over Fleet only as this host's daemon
/// offers them: both need `decision_via_fleet_v1` (it records the person
/// and the controller), Keep `subject_check_v1`, Close all
/// `close_unanswerable_v1` (on only while `[review] close_unanswerable`
/// is). Keyed decisions (`fleet_decision_submission_v1`) need the
/// daemon's `decision_submission_v1`, the ordinary queue read
/// (`fleet_decision_ordinary_v1`) its `decision_ordinary_v1`, and batched
/// queue reads (`fleet_decision_batch_v1`) every filter a batch may name.
/// Every other capability passes.
fn relays_over_daemon(capability: &str, daemon: &[String]) -> bool {
    use tend::collaboration::subject_check::{
        CLOSE_UNANSWERABLE_CAPABILITY, DECISION_VIA_FLEET_CAPABILITY, SUBJECT_CHECK_CAPABILITY,
    };
    // A keyed decision is checked by the daemon's store: an older daemon
    // takes the same requests and ignores the key and generation.
    if capability == tend::owner_attestation::FLEET_FOLLOWUP_CAPABILITY {
        return daemon
            .iter()
            .any(|d| d == tend::owner_attestation::DAEMON_FOLLOWUP_CAPABILITY);
    }
    if capability == tend::owner_attestation::FLEET_APPROVAL_CAPABILITY {
        return daemon
            .iter()
            .any(|d| d == tend::owner_attestation::DAEMON_APPROVAL_CAPABILITY);
    }
    if capability == tend::owner_attestation::person::FLEET_CAPABILITY {
        return daemon
            .iter()
            .any(|d| d == tend::owner_attestation::person::DAEMON_CAPABILITY);
    }
    // An older daemon would ignore who sent the request and cancel as the
    // operator.
    if capability == tend::fleet::FLEET_SENDER_CANCEL_CAPABILITY {
        return daemon
            .iter()
            .any(|d| d == tend::collaboration::sender_cancel::SENDER_CANCEL_CAPABILITY);
    }
    if capability == tend::fleet::FLEET_DECISION_SUBMISSION_CAPABILITY {
        return daemon
            .iter()
            .any(|d| d == tend::decision::SUBMISSION_CAPABILITY);
    }
    if matches!(
        capability,
        tend::decision::SUBMISSION_CHECK_CAPABILITY
            | tend::collaboration::start_failed::START_RECOVERY_CAPABILITY
    ) {
        return daemon.iter().any(|d| d == capability);
    }
    // The operator's ordinary read is passed to the daemon as is: an older
    // daemon does not know it and would refuse the whole read.
    if capability == tend::fleet::FLEET_DECISION_ORDINARY_CAPABILITY {
        return daemon
            .iter()
            .any(|d| d == tend::decision_queue::DECISION_ORDINARY_CAPABILITY);
    }
    // A batch may mix the device's, the ordinary and the external-only read.
    if capability == tend::fleet::FLEET_DECISION_BATCH_CAPABILITY {
        return [
            tend::collaboration::redact::DEVICE_REDACTION_CAPABILITY,
            tend::decision_queue::DECISION_EXTERNAL_FILTER_CAPABILITY,
            tend::decision_queue::DECISION_ORDINARY_CAPABILITY,
        ]
        .iter()
        .all(|needed| daemon.iter().any(|d| d == needed));
    }
    let needs = match capability {
        tend::collaboration::outside::CAPABILITY => {
            return cfg!(unix) && daemon.iter().any(|d| d == capability)
        }
        tend::fleet::FLEET_DECISION_OLDER_CAPABILITY => {
            return cfg!(unix)
                && daemon
                    .iter()
                    .any(|d| d == tend::collaboration::older::CAPABILITY);
        }
        tend::fleet::FLEET_DECISION_UNANSWERABLE_CAPABILITY => SUBJECT_CHECK_CAPABILITY,
        tend::fleet::FLEET_CLOSE_UNANSWERABLE_CAPABILITY => CLOSE_UNANSWERABLE_CAPABILITY,
        // Seen needs a daemon that records it and can tell the relay is not
        // an agent. A Windows relay runs under sshd, which tendd reads as no
        // person, so it would refuse every Seen; the host does not offer it.
        tend::fleet::FLEET_DECISION_SEEN_CAPABILITY => {
            return cfg!(unix)
                && daemon
                    .iter()
                    .any(|d| d == tend::collaboration::fyi::FYI_CAPABILITY);
        }
        _ => return true,
    };
    let has = |c: &str| daemon.iter().any(|d| d == c);
    has(needs) && has(DECISION_VIA_FLEET_CAPABILITY)
}

/// The whole error chain, not only its outer context: the controller reads
/// the host's own refusal (for example the store's path-overlap message)
/// from it to tell a definite refusal from a lost answer.
fn relay_error_message(error: &anyhow::Error) -> String {
    format!("{error:#}")
}

#[cfg(test)]
mod tests {

    #[test]
    fn a_relay_error_keeps_the_hosts_own_reason() {
        let error = anyhow::anyhow!("execute paths overlap open execute request req_1")
            .context("sending collaboration request");
        let message = super::relay_error_message(&error);
        assert!(message.starts_with("sending collaboration request: "));
        assert!(message.contains("execute paths overlap open execute request req_1"));
    }
    use super::*;
    use tend::{BackendEndpoint, SessionKey, WindowKey};

    /// A daemon that answers each subscription with revision 7 and holds it
    /// open until told to hang up.
    struct UpdatesDaemon {
        _dir: tempfile::TempDir,
        client: Client,
        /// The subscriptions asked for, in order.
        asked: Arc<Mutex<Vec<String>>>,
        hang_up: Arc<tokio::sync::Notify>,
        server: tokio::task::JoinHandle<()>,
    }

    impl Drop for UpdatesDaemon {
        fn drop(&mut self) {
            self.server.abort();
        }
    }

    type Names = &'static [&'static str];
    const STREAMS: Names = &["collaboration_subscribe", DECISION_SUBSCRIBE_CAPABILITY];

    fn updates_daemon(refused: Names) -> UpdatesDaemon {
        use tokio::io::AsyncBufReadExt as _;
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("updates.sock");
        let listener = tend::transport::Listener::bind(&socket).unwrap();
        let asked = Arc::new(Mutex::new(Vec::new()));
        let hang_up = Arc::new(tokio::sync::Notify::new());
        let (log, disconnect) = (Arc::clone(&asked), Arc::clone(&hang_up));
        let server = tokio::spawn(async move {
            while let Ok(stream) = listener.accept().await {
                let (log, disconnect) = (Arc::clone(&log), Arc::clone(&disconnect));
                tokio::spawn(async move {
                    let (reader, mut writer) = tokio::io::split(stream);
                    let mut lines = BufReader::new(reader).lines();
                    while let Ok(Some(line)) = lines.next_line().await {
                        let request: serde_json::Value = serde_json::from_str(&line).unwrap();
                        let kind = request["kind"].as_str().unwrap().to_owned();
                        if kind == "hello" {
                            let hello = serde_json::json!({
                                "ok": true,
                                "capabilities": STREAMS,
                                "protocol": tend::event::PROTOCOL_VERSION,
                            });
                            let _ = writer.write_all(format!("{hello}\n").as_bytes()).await;
                            continue;
                        }
                        let refuse = refused.contains(&kind.as_str());
                        log.lock().unwrap().push(kind);
                        let reply: &[u8] = if refuse {
                            b"{\"ok\":false,\"error\":\"refused\"}\n"
                        } else {
                            b"{\"ok\":true}\n{\"revision\":7}\n"
                        };
                        let _ = writer.write_all(reply).await;
                        if !refuse {
                            disconnect.notified().await;
                        }
                        return;
                    }
                });
            }
        });
        UpdatesDaemon {
            _dir: dir,
            client: Client::new(socket),
            asked,
            hang_up,
            server,
        }
    }

    async fn next_frame(frames: &mut mpsc::Receiver<RelayFrame>) -> Option<RelayFrame> {
        tokio::time::timeout(Duration::from_secs(10), frames.recv())
            .await
            .expect("a frame or the end of them")
    }

    fn assert_mailbox_revision(frame: Option<RelayFrame>, expected: u64) {
        assert!(
            matches!(
                &frame,
                Some(RelayFrame::Keepalive { revision: 3, mailbox_revision: Some(got), .. })
                    if *got == expected
            ),
            "{frame:?}"
        );
    }

    /// Decision events are claimed only over an open decision stream: a
    /// daemon without it is never asked, and a refusal leaves the mailbox
    /// stream (when there is one) without the claim.
    #[tokio::test]
    async fn decision_events_are_claimed_only_over_an_open_decision_stream() {
        const MAILBOX: Names = &["collaboration_subscribe"];
        const DECISIONS: Names = &["decision_subscribe"];
        const FALLBACK: Names = &["decision_subscribe", "collaboration_subscribe"];
        // What the daemon lists and refuses; whether a stream opens and
        // whether it is claimed; what the daemon was asked.
        let cases: [(Names, Names, bool, bool, Names); 5] = [
            (STREAMS, &[], true, true, DECISIONS),
            (STREAMS, DECISIONS, true, false, FALLBACK),
            (MAILBOX, &[], true, false, MAILBOX),
            (&STREAMS[1..], DECISIONS, false, false, DECISIONS),
            (&[], &[], false, false, &[]),
        ];
        for (listed, refused, opens, claims, asked) in cases {
            let daemon = updates_daemon(refused);
            let listed: Vec<String> = listed.iter().map(|name| (*name).to_string()).collect();
            let updates = MailboxUpdates::subscribe(&daemon.client, &listed)
                .await
                .unwrap();
            assert_eq!(updates.is_some(), opens, "{listed:?}");
            assert_eq!(
                updates.as_ref().and_then(MailboxUpdates::decision_events),
                claims.then_some("fleet_decision_events_v1"),
                "{listed:?}"
            );
            assert_eq!(*daemon.asked.lock().unwrap(), asked, "{listed:?}");
        }
    }

    /// A dropped decision stream is not reopened behind a hello that still
    /// claims it: the controller is told to reconnect.
    #[tokio::test]
    async fn a_dropped_decision_stream_requires_a_new_handshake() {
        let daemon = updates_daemon(&[]);
        let updates = MailboxUpdates::Decisions(daemon.client.decision_subscribe().await.unwrap());
        let (output, mut frames) = mpsc::channel(4);
        let topology = Arc::new(AtomicU64::new(3));
        let forward = tokio::spawn(updates.forward(daemon.client.clone(), output, topology, None));

        assert_mailbox_revision(next_frame(&mut frames).await, 7);
        daemon.hang_up.notify_one();
        let stale = next_frame(&mut frames).await;
        assert!(
            matches!(
                &stale,
                Some(RelayFrame::ResyncRequired { reason }) if reason.contains("decision stream")
            ),
            "{stale:?}"
        );
        assert!(next_frame(&mut frames).await.is_none());
        forward.await.unwrap();
        assert_eq!(*daemon.asked.lock().unwrap(), ["decision_subscribe"]);
    }

    /// An older daemon's mailbox stream is still reopened in place, with one
    /// catch-all invalidation for what was missed.
    #[tokio::test]
    async fn a_dropped_mailbox_stream_is_reopened_in_place() {
        let daemon = updates_daemon(&[]);
        let stream = daemon.client.collaboration_subscribe().await.unwrap();
        let (output, mut frames) = mpsc::channel(4);
        let topology = Arc::new(AtomicU64::new(3));
        let updates = MailboxUpdates::Mailbox(stream);
        let forward = tokio::spawn(updates.forward(daemon.client.clone(), output, topology, None));

        assert_mailbox_revision(next_frame(&mut frames).await, 7);
        daemon.hang_up.notify_one();
        assert_mailbox_revision(next_frame(&mut frames).await, 0);
        assert_mailbox_revision(next_frame(&mut frames).await, 7);
        assert_eq!(
            *daemon.asked.lock().unwrap(),
            ["collaboration_subscribe", "collaboration_subscribe"]
        );
        forward.abort();
    }

    #[tokio::test]
    async fn three_identical_home_reads_take_one_ipc_read_and_keep_their_ids() {
        use tend::collaboration::{CollaborationOptions, CollaborationStore};
        use tend::collaboration_audit::{CollaborationAuditLog, CollaborationAuditOperation};
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("audit-relay.sock");
        let ledger = dir.path().join("collaboration-audit.ndjson");
        let audit = CollaborationAuditLog::at_path(ledger.clone());
        let server = tend::ipc::Server::new(socket.clone(), tend::Store::shared())
            .with_collaboration(CollaborationStore::in_memory(
                CollaborationOptions::default(),
            ))
            .with_reviews(tend::review::ReviewStore::in_memory())
            .with_collaboration_audit(audit.clone());
        let (shutdown, rx) = tokio::sync::broadcast::channel(1);
        let handle = tokio::spawn(async move { server.run(rx).await.unwrap() });
        for _ in 0..100 {
            if socket.exists() {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        let client = Client::new(socket);
        let slot = HomeHistory::default();
        for (id, limit, hide_external, include_closures) in [
            ("one", 101, true, false),
            ("two", 101, true, false),
            ("three", 101, true, false),
            ("operator", 101, false, false),
            ("closures", 101, true, true),
            ("other", 102, true, false),
            ("changed", 101, true, false),
        ] {
            if id == "changed" {
                slot.invalidate();
            }
            let frame = serve_history_burst(
                RelayRequest::DecisionHistory {
                    request_id: id.into(),
                    limit,
                    hide_external,
                    include_closures,
                },
                client.clone(),
                vec![],
                Arc::new(AtomicU64::new(0)),
                Some(&slot),
            )
            .await
            .unwrap();
            assert!(matches!(frame, RelayFrame::Result { request_id, result }
                if request_id == id && result.decision_history.is_some()));
        }
        let _ = shutdown.send(());
        handle.await.unwrap();
        audit.flush().await;
        let calls: u64 = tend::collaboration_audit::load(&ledger)
            .await
            .unwrap()
            .into_iter()
            .filter(|e| e.operation == CollaborationAuditOperation::DecisionHistory)
            .map(|e| e.coalesced_reads.unwrap_or(1))
            .sum();
        assert_eq!(calls, 5);
    }

    /// A queue read the relay serves is tagged `decision_relay` in the
    /// daemon's audit ledger; a plain console read is not, and the two
    /// never coalesce into one line. Neither is Fleet attribution.
    #[tokio::test]
    async fn relay_queue_reads_are_tagged_apart_in_the_audit() {
        use tend::collaboration::{CollaborationOptions, CollaborationStore};
        use tend::collaboration_audit::{CollaborationAuditLog, CollaborationAuditOperation};
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("audit-relay.sock");
        let ledger = dir.path().join("collaboration-audit.ndjson");
        let audit = CollaborationAuditLog::at_path(ledger.clone());
        let server = tend::ipc::Server::new(socket.clone(), tend::Store::shared())
            .with_collaboration(CollaborationStore::in_memory(
                CollaborationOptions::default(),
            ))
            .with_collaboration_audit(audit.clone());
        let (shutdown, rx) = tokio::sync::broadcast::channel(1);
        let handle = tokio::spawn(async move { server.run(rx).await.unwrap() });
        for _ in 0..100 {
            if socket.exists() {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        let client = Client::new(socket);
        for if_unchanged in [None, Some("dq1:held".to_string())] {
            handle_request(
                RelayRequest::DecisionQueue {
                    request_id: "q".into(),
                    limit: 100,
                    if_unchanged,
                    external: tend::collaboration::ExternalCards::Include,
                },
                client.clone(),
                vec![],
                Arc::new(AtomicU64::new(0)),
            )
            .await
            .unwrap();
        }
        client
            .decision_queue(&tend::decision_queue::operator_origin(), 100)
            .await
            .unwrap();
        let _ = shutdown.send(());
        handle.await.unwrap();
        audit.flush().await;

        let reads: Vec<_> = tend::collaboration_audit::load(&ledger)
            .await
            .unwrap()
            .into_iter()
            .filter(|e| e.operation == CollaborationAuditOperation::DecisionQueue)
            .collect();
        let relayed: u64 = reads
            .iter()
            .filter(|e| e.decision_relay)
            .map(|e| e.coalesced_reads.unwrap_or(1))
            .sum();
        let untagged: u64 = reads
            .iter()
            .filter(|e| !e.decision_relay)
            .map(|e| e.coalesced_reads.unwrap_or(1))
            .sum();
        assert_eq!((relayed, untagged), (2, 1), "{reads:?}");
        assert!(reads.iter().all(|e| e.via_fleet.is_none()), "{reads:?}");
    }

    /// The relay passes the controller's token on to the daemon: an unchanged
    /// queue comes back as its token alone, a changed one in full. A read
    /// with only (or without) external cards is the daemon's filtered read.
    #[tokio::test]
    #[allow(clippy::too_many_lines)] // one daemon: the operator's and a filtered read
    async fn conditional_decision_queue_reads_the_daemon_with_the_token() {
        use tend::collaboration::{
            CollaborationOptions, CollaborationStore, HumanAction, Participant, RequestStatus,
            RoomId,
        };
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("queue-relay.sock");
        let mailbox = CollaborationStore::in_memory(CollaborationOptions::default());
        let room = RoomId {
            host: "tmux".into(),
            socket: Some("default".into()),
            window_id: "@q".into(),
        };
        let mut sender = Participant::console(room.clone());
        sender.console = false;
        sender.agent_kind = tend::AgentKind::Codex;
        sender.agent_session_id = "asker".into();
        sender.pane = "%1".into();
        let request = mailbox
            .create(
                sender,
                Participant::console(room),
                tend::collaboration::NewRequest {
                    body: "Ship it?".into(),
                    human_action: Some(HumanAction::Choice),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        let (shutdown, handle) = serve_mailbox(&socket, mailbox).await;
        let client = Client::new(socket);
        let revision = Arc::new(AtomicU64::new(0));
        let read_as = |if_unchanged: Option<String>, external| {
            let (client, revision) = (client.clone(), revision.clone());
            async move {
                let RelayFrame::Result { result, .. } = handle_request(
                    RelayRequest::DecisionQueue {
                        request_id: "q".into(),
                        limit: 100,
                        if_unchanged,
                        external,
                    },
                    client,
                    vec![],
                    revision,
                )
                .await
                .unwrap() else {
                    panic!("expected a queue")
                };
                result
            }
        };

        let read =
            |if_unchanged| read_as(if_unchanged, tend::collaboration::ExternalCards::Include);
        let full = read(None).await;
        let queue = full.decision_queue.as_deref().expect("the queue");
        assert!(!queue.items.is_empty() && !full.decision_queue_unchanged);
        let token = full.decision_queue_token.clone().expect("a token");
        // The daemon's own validator agrees with the relay's.
        let daemon = client
            .decision_queue_if_changed(
                &tend::decision_queue::operator_origin(),
                100,
                tend::collaboration::ExternalCards::Include,
                &token,
            )
            .await
            .unwrap();
        assert_eq!(daemon, None, "the daemon left the unchanged queue out");

        // A read with only external cards (or without them) is the daemon's
        // own filtered read, conditional or not: never the operator's queue
        // nor its token.
        let only = tend::collaboration::ExternalCards::Only;
        for held in [None, Some(token.clone())] {
            let filtered = read_as(held, only).await;
            assert!(!filtered.decision_queue_unchanged, "{filtered:?}");
            let got = filtered
                .decision_queue
                .as_deref()
                .expect("the filtered queue");
            assert!(got.items.is_empty(), "{got:?}");
        }
        let same = read(Some(token.clone())).await;
        assert!(same.decision_queue_unchanged && same.decision_queue.is_none());
        assert_eq!(same.decision_queue_token.as_deref(), Some(token.as_str()));
        assert!(
            serde_json::to_vec(&same).unwrap().len() < serde_json::to_vec(&full).unwrap().len()
        );

        handle_request(
            RelayRequest::CollaborationReply {
                request_id: "reply".into(),
                pane: queue_console_pane(),
                collaboration_request_id: request.id.clone(),
                status: RequestStatus::Completed,
                body: "Yes".into(),
                report: None,
                device: false,
            },
            client.clone(),
            vec![],
            revision.clone(),
        )
        .await
        .unwrap();
        let changed = read(Some(token.clone())).await;
        assert!(!changed.decision_queue_unchanged && changed.decision_queue.is_some());
        assert_ne!(
            changed.decision_queue_token.as_deref(),
            Some(token.as_str())
        );
        shutdown.send(()).unwrap();
        handle.await.unwrap();
    }

    fn batch_read(
        request_id: &str,
        external: tend::collaboration::ExternalCards,
        if_unchanged: Option<String>,
    ) -> DecisionQueueBatchRead {
        DecisionQueueBatchRead {
            request_id: request_id.into(),
            limit: 100,
            external,
            if_unchanged,
        }
    }

    async fn answer_batch(client: &Client, reads: Vec<DecisionQueueBatchRead>) -> Vec<RelayFrame> {
        tokio::time::timeout(
            Duration::from_secs(10),
            answer_decision_batch(
                reads[0].request_id.clone(),
                reads,
                client,
                &[],
                &Arc::new(AtomicU64::new(0)),
            ),
        )
        .await
        .expect("the batch is answered")
    }

    fn one_batch(mut frames: Vec<RelayFrame>) -> Vec<DecisionQueueBatchResult> {
        assert_eq!(frames.len(), 1, "{frames:?}");
        match frames.remove(0) {
            RelayFrame::DecisionQueues { results } => results,
            frame => panic!("expected a batch, got {frame:?}"),
        }
    }

    #[test]
    fn batched_queue_reads_need_every_filter_and_device_redaction() {
        let capability = tend::fleet::FLEET_DECISION_BATCH_CAPABILITY;
        let all: Vec<String> = [
            tend::collaboration::redact::DEVICE_REDACTION_CAPABILITY,
            tend::decision_queue::DECISION_EXTERNAL_FILTER_CAPABILITY,
            tend::decision_queue::DECISION_ORDINARY_CAPABILITY,
        ]
        .map(String::from)
        .to_vec();
        assert!(relays_over_daemon(capability, &all));
        for missing in 0..all.len() {
            let mut daemon = all.clone();
            daemon.remove(missing);
            assert!(!relays_over_daemon(capability, &daemon), "{daemon:?}");
        }
    }

    /// Each read of a batch keeps its own id, filter and token: one held
    /// token comes back unchanged beside a full read, and a token of
    /// another filter's queue is never taken for this one's.
    #[tokio::test]
    async fn a_batch_answers_each_view_with_its_own_cards_and_token() {
        use tend::collaboration::ExternalCards::{Hide, Only, Ordinary};
        use tend::collaboration::{
            CollaborationOptions, CollaborationStore, HumanAction, NewRequest, Participant, RoomId,
        };
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("batch-relay.sock");
        let mailbox = CollaborationStore::in_memory(CollaborationOptions::default());
        let room = RoomId {
            host: "tmux".into(),
            socket: Some("default".into()),
            window_id: "@q".into(),
        };
        let mut sender = Participant::console(room.clone());
        sender.console = false;
        sender.agent_kind = tend::AgentKind::Codex;
        sender.agent_session_id = "asker".into();
        sender.pane = "%1".into();
        mailbox
            .create(
                sender,
                Participant::console(room),
                NewRequest {
                    body: "Ship it?".into(),
                    human_action: Some(HumanAction::Choice),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        let (shutdown, handle) = serve_mailbox(&socket, mailbox).await;
        let client = Client::new(socket);

        let first = one_batch(
            answer_batch(
                &client,
                vec![
                    batch_read("o", Ordinary, None),
                    batch_read("x", Only, None),
                    batch_read("h", Hide, None),
                ],
            )
            .await,
        );
        let views: Vec<_> = first
            .iter()
            .map(|read| {
                let queue = read.result.as_ref().unwrap().decision_queue.as_ref();
                let cards = queue.expect("a full queue").items.len();
                (read.request_id.as_str(), read.external, cards)
            })
            .collect();
        assert_eq!(views, [("o", Ordinary, 1), ("x", Only, 0), ("h", Hide, 1)]);

        let ordinary = first[0].result.as_ref().unwrap();
        let token = ordinary.decision_queue_token.clone();
        assert!(token.is_some());
        let second = one_batch(
            answer_batch(
                &client,
                vec![
                    batch_read("o2", Ordinary, token.clone()),
                    batch_read("x2", Only, token.clone()),
                ],
            )
            .await,
        );
        let ordinary = second[0].result.as_ref().unwrap();
        assert!(ordinary.decision_queue_unchanged && ordinary.decision_queue.is_none());
        assert_eq!(ordinary.decision_queue_token, token);
        let only = second[1].result.as_ref().unwrap();
        assert!(!only.decision_queue_unchanged && only.decision_queue.is_some());

        shutdown.send(()).unwrap();
        handle.await.unwrap();
    }

    /// Over a daemon rolled back to one that does not redact, the device's
    /// view fails alone, before its read is sent, and the others are still
    /// answered. Those meet at a barrier in the daemon, so they must run at
    /// the same time. Its hello lists no batch capability, so the batch costs
    /// one connection more than its reads. An invalid batch reaches the
    /// daemon not at all.
    #[tokio::test]
    async fn a_batch_runs_its_views_together_and_fails_them_apart() {
        use tend::collaboration::ExternalCards::{Hide, Include, Only, Ordinary};
        use tokio::io::{AsyncBufReadExt as _, AsyncWriteExt as _};
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("unredacting.sock");
        let listener = tend::transport::Listener::bind(&socket).unwrap();
        let asked = Arc::new(Mutex::new(Vec::<String>::new()));
        let log = Arc::clone(&asked);
        let together = Arc::new(tokio::sync::Barrier::new(2));
        let server = tokio::spawn(async move {
            while let Ok(stream) = listener.accept().await {
                let (log, together) = (Arc::clone(&log), Arc::clone(&together));
                tokio::spawn(async move {
                    let (reader, mut writer) = tokio::io::split(stream);
                    let mut lines = tokio::io::BufReader::new(reader).lines();
                    while let Ok(Some(line)) = lines.next_line().await {
                        let request: serde_json::Value = serde_json::from_str(&line).unwrap();
                        let answer = if request["kind"] == "hello" {
                            log.lock().unwrap().push("hello".into());
                            serde_json::json!({
                                "ok": true,
                                "capabilities": FILTERING,
                                "protocol": tend::event::PROTOCOL_VERSION,
                            })
                        } else {
                            assert_eq!(request["kind"], "decision_queue");
                            let external = request["external"].as_str().unwrap_or_default();
                            log.lock().unwrap().push(external.to_owned());
                            together.wait().await;
                            serde_json::json!({
                                "ok": true,
                                "decision_queue": tend::decision_queue::PendingQueue::default(),
                            })
                        };
                        let mut bytes = serde_json::to_vec(&answer).unwrap();
                        bytes.push(b'\n');
                        if writer.write_all(&bytes).await.is_err() {
                            return;
                        }
                    }
                });
            }
        });
        let client = Client::new(socket);

        let refused = answer_batch(
            &client,
            vec![
                batch_read("a", Ordinary, None),
                batch_read("b", Include, None),
            ],
        )
        .await;
        assert!(
            matches!(
                refused.as_slice(),
                [RelayFrame::Error { request_id, code, .. }]
                    if request_id == "a" && code == "bad_request"
            ),
            "{refused:?}"
        );
        assert!(asked.lock().unwrap().is_empty());

        let results = one_batch(
            answer_batch(
                &client,
                vec![
                    batch_read("h", Hide, None),
                    batch_read("o", Ordinary, None),
                    batch_read("x", Only, None),
                ],
            )
            .await,
        );
        let error = results[0].result.as_ref().unwrap_err();
        assert!(
            error.contains(tend::collaboration::redact::DEVICE_REDACTION_CAPABILITY),
            "{error}"
        );
        assert!(results[1].result.is_ok() && results[2].result.is_ok());
        let mut sent = asked.lock().unwrap().clone();
        sent.sort();
        // The batch's probe, then one connection per read.
        assert_eq!(
            sent,
            ["hello", "hello", "hello", "hello", "only", "ordinary"]
        );
        server.abort();
    }

    /// What [`batch_daemon`] does with a request that is not a hello.
    enum Reply {
        Line(serde_json::Value),
        Close,
        Hang,
    }

    type Answer = fn(&serde_json::Value) -> Reply;
    /// The request kinds a [`batch_daemon`] was sent, per connection.
    type Connections = Arc<Mutex<Vec<Vec<String>>>>;

    /// A daemon whose hello lists `first` on its first connection and `later`
    /// on every other, and which treats every other request as `reply` says.
    fn batch_daemon(
        socket: &std::path::Path,
        first: &'static [&'static str],
        later: &'static [&'static str],
        reply: Answer,
    ) -> (Connections, tokio::task::JoinHandle<()>) {
        use tokio::io::{AsyncBufReadExt as _, AsyncWriteExt as _};
        let listener = tend::transport::Listener::bind(socket).unwrap();
        let connections = Connections::default();
        let log = Arc::clone(&connections);
        let server = tokio::spawn(async move {
            while let Ok(stream) = listener.accept().await {
                let log = Arc::clone(&log);
                let connection = {
                    let mut log = log.lock().unwrap();
                    log.push(Vec::new());
                    log.len() - 1
                };
                let capabilities = if connection == 0 { first } else { later };
                tokio::spawn(async move {
                    let (reader, mut writer) = tokio::io::split(stream);
                    let mut lines = tokio::io::BufReader::new(reader).lines();
                    while let Ok(Some(line)) = lines.next_line().await {
                        let request: serde_json::Value = serde_json::from_str(&line).unwrap();
                        let kind = request["kind"].as_str().unwrap().to_owned();
                        let hello = kind == "hello";
                        log.lock().unwrap()[connection].push(kind);
                        let answer = if hello {
                            serde_json::json!({
                                "ok": true,
                                "capabilities": capabilities,
                                "protocol": tend::event::PROTOCOL_VERSION,
                            })
                        } else {
                            match reply(&request) {
                                Reply::Line(answer) => answer,
                                Reply::Close => return,
                                Reply::Hang => std::future::pending().await,
                            }
                        };
                        let mut bytes = serde_json::to_vec(&answer).unwrap();
                        bytes.push(b'\n');
                        if writer.write_all(&bytes).await.is_err() {
                            return;
                        }
                    }
                });
            }
        });
        (connections, server)
    }

    /// Answer an ordinary (`o`) and an external-only (`x`) read over a
    /// [`batch_daemon`]: the results, and the kinds each connection carried.
    async fn batch_over(
        capabilities: &'static [&'static str],
        reply: Answer,
    ) -> (Vec<DecisionQueueBatchResult>, Vec<Vec<String>>) {
        use tend::collaboration::ExternalCards::{Only, Ordinary};
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("batch.sock");
        let (connections, server) = batch_daemon(&socket, capabilities, capabilities, reply);
        let results = one_batch(
            answer_batch(
                &Client::new(socket),
                vec![
                    batch_read("o", Ordinary, None),
                    batch_read("x", Only, Some("dq1:held".into())),
                ],
            )
            .await,
        );
        server.abort();
        let ids: Vec<_> = results
            .iter()
            .map(|read| (read.request_id.as_str(), read.external))
            .collect();
        assert_eq!(ids, [("o", Ordinary), ("x", Only)]);
        let connections = connections.lock().unwrap().clone();
        (results, connections)
    }

    /// A daemon that applies every filter but neither batches nor redacts.
    const FILTERING: &[&str] = &[
        tend::decision_queue::DECISION_EXTERNAL_FILTER_CAPABILITY,
        tend::decision_queue::DECISION_ORDINARY_CAPABILITY,
    ];
    const BATCHING: &[&str] = &[
        "decision_queue_batch_v1",
        tend::decision_queue::DECISION_EXTERNAL_FILTER_CAPABILITY,
        tend::decision_queue::DECISION_ORDINARY_CAPABILITY,
        tend::collaboration::redact::DEVICE_REDACTION_CAPABILITY,
    ];

    fn single_queue() -> Reply {
        Reply::Line(serde_json::json!({
            "ok": true,
            "decision_queue": tend::decision_queue::PendingQueue::default(),
        }))
    }

    /// A daemon that batches is asked once, on one connection, and each
    /// read's own outcome is passed on: one read's error fails it alone.
    #[tokio::test]
    async fn a_batching_daemon_is_asked_once_for_the_whole_batch() {
        let (results, connections) = batch_over(BATCHING, |request| {
            assert_eq!(request["reads"][0]["request_id"], "o");
            assert_eq!(request["reads"][0]["external"], "ordinary");
            assert_eq!(request["reads"][1]["request_id"], "x");
            assert_eq!(request["reads"][1]["if_unchanged"], "dq1:held");
            Reply::Line(serde_json::json!({
                "ok": true,
                "decision_queues": [
                    DecisionQueueBatchResult {
                        request_id: "o".into(),
                        external: tend::collaboration::ExternalCards::Ordinary,
                        result: Err("store busy".into()),
                    },
                    DecisionQueueBatchResult {
                        request_id: "x".into(),
                        external: tend::collaboration::ExternalCards::Only,
                        result: Ok(Box::new(FleetCommandResult::decision_queue_unchanged(
                            "dq1:held".into(),
                        ))),
                    },
                ],
            }))
        })
        .await;
        assert_eq!(connections, [["hello", "decision_queues"]]);
        assert_eq!(results[0].result.as_ref().unwrap_err(), "store busy");
        let unchanged = results[1].result.as_ref().unwrap();
        assert!(unchanged.decision_queue_unchanged);
        assert_eq!(unchanged.decision_queue_token.as_deref(), Some("dq1:held"));
    }

    /// A daemon that does not batch is never sent the batch, and one that
    /// says its answer is too big for a line is asked read by read.
    #[tokio::test]
    async fn a_batch_falls_back_to_single_reads() {
        let (results, connections) = batch_over(FILTERING, |request| {
            assert_eq!(request["kind"], "decision_queue");
            single_queue()
        })
        .await;
        assert!(results.iter().all(|read| read.result.is_ok()));
        let single = vec!["hello".to_string(), "decision_queue".to_string()];
        assert_eq!(
            connections,
            [vec!["hello".to_string()], single.clone(), single.clone()]
        );

        let (results, connections) = batch_over(BATCHING, |request| {
            if request["kind"] == "decision_queues" {
                Reply::Line(serde_json::json!({"ok": true, "decision_queues_split": true}))
            } else {
                single_queue()
            }
        })
        .await;
        assert!(results.iter().all(|read| read.result.is_ok()));
        let batch = vec!["hello".to_string(), "decision_queues".to_string()];
        assert_eq!(connections, [batch, single.clone(), single]);
    }

    /// A daemon that split the batch may be replaced by an older one before
    /// the single reads: each read is sent only if its own connection lists
    /// its filter (and redaction, for the device's), and otherwise fails
    /// alone, so an ignored filter never passes the whole queue off as its
    /// view.
    #[tokio::test]
    async fn a_daemon_downgraded_after_the_split_is_sent_only_what_it_filters() {
        use tend::collaboration::redact::DEVICE_REDACTION_CAPABILITY as REDACTION;
        use tend::collaboration::ExternalCards::{Hide, Only, Ordinary};
        use tend::decision_queue::{
            DECISION_EXTERNAL_FILTER_CAPABILITY as EXTERNAL,
            DECISION_ORDINARY_CAPABILITY as ORDINARY,
        };
        // What the later daemon lists, and what the device's, the ordinary
        // and the external-only read then lack.
        type Lacks = [Option<&'static str>; 3];
        let cases: [(&'static [&'static str], Lacks); 6] = [
            (&[], [Some(EXTERNAL), Some(ORDINARY), Some(EXTERNAL)]),
            (
                &[REDACTION],
                [Some(EXTERNAL), Some(ORDINARY), Some(EXTERNAL)],
            ),
            (&[EXTERNAL], [Some(REDACTION), Some(ORDINARY), None]),
            (&[ORDINARY], [Some(EXTERNAL), None, Some(EXTERNAL)]),
            (FILTERING, [Some(REDACTION), None, None]),
            (&[EXTERNAL, ORDINARY, REDACTION], [None, None, None]),
        ];
        for (later, lacks) in cases {
            let dir = tempfile::tempdir().unwrap();
            let socket = dir.path().join("downgraded.sock");
            let (connections, server) = batch_daemon(&socket, BATCHING, later, |request| {
                if request["kind"] == "decision_queues" {
                    Reply::Line(serde_json::json!({"ok": true, "decision_queues_split": true}))
                } else {
                    single_queue()
                }
            });
            let results = one_batch(
                answer_batch(
                    &Client::new(socket),
                    vec![
                        batch_read("h", Hide, None),
                        batch_read("o", Ordinary, None),
                        batch_read("x", Only, Some("dq1:held".into())),
                    ],
                )
                .await,
            );
            server.abort();
            assert_eq!(results.len(), lacks.len(), "{later:?}");
            for (read, lacks) in results.iter().zip(lacks) {
                match (&read.result, lacks) {
                    (Ok(_), None) => {}
                    (Err(error), Some(missing)) => assert!(error.contains(missing), "{error}"),
                    _ => panic!("{later:?}: {read:?}"),
                }
            }
            // A refused read's connection carried nothing past its hello.
            let connections = connections.lock().unwrap().clone();
            assert_eq!(connections.len(), 4, "{later:?}");
            assert_eq!(connections[0], ["hello", "decision_queues"]);
            let sent = connections[1..]
                .iter()
                .filter(|kinds| **kinds != ["hello"])
                .count();
            let allowed = lacks.iter().filter(|lacks| lacks.is_none()).count();
            assert_eq!(sent, allowed, "{later:?}: {connections:?}");
        }
    }

    /// A batch that times out, is cut off or is refused fails every read
    /// under its own id, in the relay's words, and is not asked again.
    #[tokio::test]
    async fn a_failed_batch_fails_every_read_without_a_retry() {
        let refused: Answer = |_| {
            Reply::Line(serde_json::json!({
                "ok": false,
                "error": "cannot open /home/owner/private.db",
            }))
        };
        let cases: [(Answer, &str); 3] = [
            (refused, "the batched read failed"),
            (|_| Reply::Close, "tendd is unavailable"),
            (|_| Reply::Hang, "tendd did not answer in time"),
        ];
        for (reply, expected) in cases {
            let (results, connections) = batch_over(BATCHING, reply).await;
            assert_eq!(connections, [["hello", "decision_queues"]], "{expected}");
            for read in &results {
                assert_eq!(
                    read.result.as_ref().unwrap_err(),
                    &format!("reading the decision queue: {expected}")
                );
            }
        }
    }

    #[test]
    fn a_batch_error_never_names_the_daemon_socket() {
        let message = decision_batch_error(&RuntimeError::NotConnected("/run/me/tend.sock".into()));
        assert_eq!(message, "reading the decision queue: tendd is unavailable");
    }

    /// A batch too big for one frame goes out as the single answers its
    /// reads would have had, each under its own id; one too big even alone
    /// becomes that read's error.
    #[test]
    fn an_oversized_batch_is_split_into_single_answers() {
        use tend::collaboration::ExternalCards::{Hide, Only, Ordinary};
        let read = |request_id: &str, external, result| DecisionQueueBatchResult {
            request_id: request_id.into(),
            external,
            result,
        };
        let sized = |bytes: usize| Ok(Box::new(FleetCommandResult::accepted("w".repeat(bytes))));
        let results = vec![
            read("small", Ordinary, sized(3000)),
            read("failed", Hide, Err("no such request".into())),
            read("huge", Only, sized(9000)),
        ];
        // The newline counts: a frame of exactly the limit does not fit.
        let whole = RelayFrame::DecisionQueues {
            results: results.clone(),
        };
        let encoded = serde_json::to_vec(&whole).unwrap().len();
        assert_eq!(
            one_batch(decision_batch_frames(results.clone(), encoded + 1)).len(),
            3
        );
        assert_eq!(decision_batch_frames(results.clone(), encoded).len(), 3);

        let frames = decision_batch_frames(results, 6000);
        assert!(
            matches!(
                frames.as_slice(),
                [
                    RelayFrame::Result { request_id: small, .. },
                    RelayFrame::Error { request_id: failed, message: reason, .. },
                    RelayFrame::Error { request_id: huge, message: size, .. },
                ] if small == "small"
                    && failed == "failed"
                    && reason == "no such request"
                    && huge == "huge"
                    && size.contains("exceeds")
            ),
            "{frames:?}"
        );
        for frame in &frames {
            assert!(serde_json::to_vec(frame).unwrap().len() < 6000);
        }
    }

    /// Run a daemon IPC server over `mailbox` on `socket` until it listens.
    async fn serve_mailbox(
        socket: &std::path::Path,
        mailbox: Arc<tend::collaboration::CollaborationStore>,
    ) -> (
        tokio::sync::broadcast::Sender<()>,
        tokio::task::JoinHandle<()>,
    ) {
        let server = tend::ipc::Server::new(socket.to_path_buf(), tend::Store::shared())
            .with_collaboration(mailbox);
        let (shutdown, rx) = tokio::sync::broadcast::channel(1);
        let handle = tokio::spawn(async move { server.run(rx).await.unwrap() });
        for _ in 0..100 {
            if socket.exists() {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        (shutdown, handle)
    }

    fn queue_console_pane() -> PaneKey {
        PaneKey {
            window: WindowKey {
                session: SessionKey {
                    endpoint: BackendEndpoint {
                        host: HostKind::Tmux,
                        socket: "default".into(),
                    },
                    session_id: "console".into(),
                },
                window_id: "console".into(),
            },
            pane_id: "console".into(),
        }
    }

    #[tokio::test]
    #[allow(clippy::too_many_lines)] // one isolated relay lifecycle: read, reply, reread, and peer denial
    async fn operator_mailbox_and_reply_survive_without_any_terminal_backend() {
        use tend::collaboration::{
            CollaborationOptions, CollaborationStore, HumanAction, Participant, RequestStatus,
            RoomId,
        };
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("human-relay.sock");
        let mailbox = CollaborationStore::in_memory(CollaborationOptions::default());
        let room = RoomId {
            host: "tmux".into(),
            socket: Some("default".into()),
            window_id: "@old".into(),
        };
        let mut sender = Participant::console(room.clone());
        sender.console = false;
        sender.agent_kind = tend::AgentKind::Codex;
        sender.agent_session_id = "ended-agent".into();
        sender.pane = "%1".into();
        let request = mailbox
            .create(
                sender,
                Participant::console(room),
                tend::collaboration::NewRequest {
                    body: "Which deployment target?".into(),
                    human_action: Some(HumanAction::Choice),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        let server = tend::ipc::Server::new(socket.clone(), tend::Store::shared())
            .with_collaboration(mailbox);
        let (shutdown, rx) = tokio::sync::broadcast::channel(1);
        let handle = tokio::spawn(async move { server.run(rx).await.unwrap() });
        for _ in 0..100 {
            if socket.exists() {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        let client = Client::new(socket);
        let pane = PaneKey {
            window: WindowKey {
                session: SessionKey {
                    endpoint: BackendEndpoint {
                        host: HostKind::Tmux,
                        socket: "default".into(),
                    },
                    session_id: "console".into(),
                },
                window_id: "console".into(),
            },
            pane_id: "console".into(),
        };
        let revision = Arc::new(AtomicU64::new(0));
        let read = handle_request(
            RelayRequest::CollaborationMailbox {
                request_id: "read".into(),
                pane: pane.clone(),
                operator_only: true,
                if_unchanged: None,
            },
            client.clone(),
            vec![],
            revision.clone(),
        )
        .await
        .unwrap();
        let RelayFrame::Result { result, .. } = read else {
            panic!("expected mailbox")
        };
        assert_eq!(result.collaboration_incoming[0].id, request.id);
        assert!(result.collaboration_incoming[0].needs_human_response());
        // Closing all terminals must not prevent the human from answering.
        handle_request(
            RelayRequest::CollaborationReply {
                request_id: "reply".into(),
                pane: pane.clone(),
                collaboration_request_id: request.id.clone(),
                status: RequestStatus::Completed,
                body: "Use staging only".into(),
                report: None,
                device: false,
            },
            client.clone(),
            vec![],
            revision.clone(),
        )
        .await
        .unwrap();
        let read = handle_request(
            RelayRequest::CollaborationMailbox {
                request_id: "other-client".into(),
                pane: pane.clone(),
                operator_only: true,
                if_unchanged: None,
            },
            client.clone(),
            vec![],
            revision.clone(),
        )
        .await
        .unwrap();
        let RelayFrame::Result { result, .. } = read else {
            panic!("expected mailbox")
        };
        assert!(!result.collaboration_incoming[0].needs_human_response());
        assert_eq!(
            result.collaboration_incoming[0]
                .reply
                .as_ref()
                .unwrap()
                .body,
            "Use staging only"
        );
        assert!(handle_request(
            RelayRequest::CollaborationMailbox {
                request_id: "agent-mailbox".into(),
                pane,
                operator_only: false,
                if_unchanged: None
            },
            client,
            vec![],
            revision
        )
        .await
        .is_err());
        shutdown.send(()).unwrap();
        handle.await.unwrap();
    }

    #[test]
    fn attach_token_is_shell_safe_and_round_trips() {
        let target = GlobalPaneRef {
            node_id: tend::NodeId::generate(),
            pane: PaneKey {
                window: WindowKey {
                    session: SessionKey {
                        endpoint: BackendEndpoint {
                            host: HostKind::Tmux,
                            socket: "default".into(),
                        },
                        session_id: "$1".into(),
                    },
                    window_id: "@2".into(),
                },
                pane_id: "%3".into(),
            },
            agent_session_id: Some("agent;$(bad)".into()),
        };
        let token = encode_attach_token(&target).unwrap();
        assert!(token.chars().all(|ch| ch.is_ascii_hexdigit()));
        assert_eq!(decode_attach_token(&token).unwrap(), target);
    }

    #[test]
    fn the_ordinary_queue_read_is_relayed_only_over_a_daemon_that_reads_it() {
        let capability = tend::fleet::FLEET_DECISION_ORDINARY_CAPABILITY;
        assert!(!super::relays_over_daemon(
            capability,
            &[tend::decision_queue::DECISION_EXTERNAL_FILTER_CAPABILITY.into()]
        ));
        assert!(super::relays_over_daemon(
            capability,
            &[tend::decision_queue::DECISION_ORDINARY_CAPABILITY.into()]
        ));
    }

    #[test]
    fn attested_followups_are_relayed_only_over_a_daemon_that_verifies_them() {
        let capability = tend::owner_attestation::FLEET_FOLLOWUP_CAPABILITY;
        assert!(!super::relays_over_daemon(capability, &[]));
        assert!(super::relays_over_daemon(
            capability,
            &[tend::owner_attestation::DAEMON_FOLLOWUP_CAPABILITY.into()]
        ));
        let request: RelayRequest = serde_json::from_value(serde_json::json!({
            "kind": "collaboration_followup_attested", "request_id": "r",
            "pane": serde_json::to_value(queue_console_pane()).unwrap(),
            "input": {"session": "s", "dispatch_id": "d", "text": "t"},
            "attestation": {"v": 1, "payload": "p", "sig": "s"}
        }))
        .unwrap();
        assert_eq!(
            super::required_capabilities(&request),
            [tend::owner_attestation::DAEMON_FOLLOWUP_CAPABILITY]
        );
    }

    #[test]
    fn attested_approvals_are_relayed_only_over_a_daemon_that_verifies_them() {
        let capability = tend::owner_attestation::FLEET_APPROVAL_CAPABILITY;
        assert!(!super::relays_over_daemon(
            capability,
            &[tend::owner_attestation::DAEMON_FOLLOWUP_CAPABILITY.into()]
        ));
        assert!(super::relays_over_daemon(
            capability,
            &[tend::owner_attestation::DAEMON_APPROVAL_CAPABILITY.into()]
        ));
        let request: RelayRequest = serde_json::from_value(serde_json::json!({
            "kind": "decision_approval_attested", "request_id": "r",
            "input": {"request_id": "req", "decision": "approved", "note": "",
                "generation": 0, "submission_key": "k"},
            "attestation": {"v": 1, "payload": "p", "sig": "s"}
        }))
        .unwrap();
        assert_eq!(
            super::required_capabilities(&request),
            [tend::owner_attestation::DAEMON_APPROVAL_CAPABILITY]
        );
    }

    #[test]
    fn attested_cleanups_are_relayed_only_over_a_daemon_that_verifies_them() {
        use tend::owner_attestation::{person, DAEMON_APPROVAL_CAPABILITY};
        assert!(!super::relays_over_daemon(
            person::FLEET_CAPABILITY,
            &[DAEMON_APPROVAL_CAPABILITY.into()]
        ));
        assert!(super::relays_over_daemon(
            person::FLEET_CAPABILITY,
            &[person::DAEMON_CAPABILITY.into()]
        ));
        let request: RelayRequest = serde_json::from_value(serde_json::json!({
            "kind": "person_cleanup_attested", "request_id": "r", "action": "{}",
            "attestation": {"v": 1, "payload": "p", "sig": "s"}
        }))
        .unwrap();
        assert_eq!(
            super::required_capabilities(&request),
            [person::DAEMON_CAPABILITY]
        );
    }

    #[test]
    fn bulk_older_requires_a_daemon_that_checks_the_fleet_node() {
        let capability = tend::fleet::FLEET_DECISION_OLDER_CAPABILITY;
        assert!(!super::relays_over_daemon(
            capability,
            &["decision_older_v1".into()]
        ));
        assert_eq!(
            super::relays_over_daemon(capability, &[tend::collaboration::older::CAPABILITY.into()]),
            cfg!(unix)
        );
    }

    #[test]
    fn keep_and_close_all_are_relayed_only_as_the_daemon_offers_them() {
        use tend::collaboration::subject_check::{
            CLOSE_UNANSWERABLE_CAPABILITY, DECISION_VIA_FLEET_CAPABILITY, SUBJECT_CHECK_CAPABILITY,
        };
        use tend::fleet::{
            FLEET_CLOSE_UNANSWERABLE_CAPABILITY, FLEET_DECISION_UNANSWERABLE_CAPABILITY,
        };
        let daemon = |caps: &[&str]| caps.iter().map(|c| (*c).to_owned()).collect::<Vec<_>>();
        let older = daemon(&[]);
        // Folding and Close all, but from before Fleet provenance: an
        // updated relay over it offers neither.
        let before_fleet = daemon(&[SUBJECT_CHECK_CAPABILITY, CLOSE_UNANSWERABLE_CAPABILITY]);
        assert!(!super::relays_over_daemon(
            FLEET_DECISION_UNANSWERABLE_CAPABILITY,
            &before_fleet
        ));
        assert!(!super::relays_over_daemon(
            FLEET_CLOSE_UNANSWERABLE_CAPABILITY,
            &before_fleet
        ));
        let keep_only = daemon(&[SUBJECT_CHECK_CAPABILITY, DECISION_VIA_FLEET_CAPABILITY]);
        let both = daemon(&[
            SUBJECT_CHECK_CAPABILITY,
            CLOSE_UNANSWERABLE_CAPABILITY,
            DECISION_VIA_FLEET_CAPABILITY,
        ]);
        assert!(!super::relays_over_daemon(
            FLEET_DECISION_UNANSWERABLE_CAPABILITY,
            &older
        ));
        assert!(!super::relays_over_daemon(
            FLEET_CLOSE_UNANSWERABLE_CAPABILITY,
            &older
        ));
        assert!(super::relays_over_daemon(
            FLEET_DECISION_UNANSWERABLE_CAPABILITY,
            &keep_only
        ));
        assert!(!super::relays_over_daemon(
            FLEET_CLOSE_UNANSWERABLE_CAPABILITY,
            &keep_only
        ));
        assert!(super::relays_over_daemon(
            FLEET_DECISION_UNANSWERABLE_CAPABILITY,
            &both
        ));
        assert!(super::relays_over_daemon(
            FLEET_CLOSE_UNANSWERABLE_CAPABILITY,
            &both
        ));
        assert!(super::relays_over_daemon("snapshot_watch", &older));
        // A new relay over an older daemon does not offer keyed decisions.
        let submission = tend::fleet::FLEET_DECISION_SUBMISSION_CAPABILITY;
        assert!(!super::relays_over_daemon(submission, &older));
        assert!(!super::relays_over_daemon(submission, &both));
        assert!(super::relays_over_daemon(
            submission,
            &daemon(&[tend::decision::SUBMISSION_CAPABILITY])
        ));
        // Nor a sender's cancel, which it would apply as the operator's.
        let cancel = tend::fleet::FLEET_SENDER_CANCEL_CAPABILITY;
        assert!(!super::relays_over_daemon(cancel, &older));
        assert!(super::relays_over_daemon(
            cancel,
            &daemon(&[tend::collaboration::sender_cancel::SENDER_CANCEL_CAPABILITY])
        ));
    }

    /// A relayed cancel through the real daemon socket: only from the node
    /// that sent the notice, and only while it is unread.
    #[tokio::test]
    async fn a_relayed_cancel_ends_only_the_sending_nodes_unread_notice() {
        use tend::collaboration::sender_cancel::SenderCancel;
        use tend::collaboration::{
            CollaborationOptions, CollaborationStore, NewRequest, Participant, RequestKind,
            RequestStatus,
        };
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("relay-cancel.sock");
        let mailbox = CollaborationStore::in_memory(CollaborationOptions::default());
        let recipient: Participant = serde_json::from_value(serde_json::json!({
            "agent_kind": "codex", "agent_session_id": "peer", "pane": "%2",
            "socket": "default", "launch_purpose": "worker", "state": "idle",
            "room": {"host": "tmux", "socket": "default", "window_id": "@1"}
        }))
        .unwrap();
        let node = tend::fleet::NodeId::generate();
        let sent = mailbox
            .create(
                Participant::operator_console(),
                recipient,
                NewRequest {
                    kind: RequestKind::Notice,
                    body: "fyi".into(),
                    expects_reply: false,
                    source_node_id: Some(node.clone()),
                    ..NewRequest::default()
                },
            )
            .await
            .unwrap();
        let server = tend::ipc::Server::new(socket.clone(), tend::Store::shared())
            .with_collaboration(mailbox);
        let (shutdown, rx) = tokio::sync::broadcast::channel(1);
        let handle = tokio::spawn(async move { server.run(rx).await.unwrap() });
        for _ in 0..300 {
            if socket.exists() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let client = Client::new(socket);
        let cancel = |source_node_id| {
            handle_request(
                RelayRequest::CollaborationCancel {
                    request_id: "transport-1".into(),
                    collaboration_request_id: sent.id.clone(),
                    sender: SenderCancel {
                        source_node_id,
                        ..SenderCancel::default()
                    },
                },
                client.clone(),
                vec![],
                Arc::new(AtomicU64::new(0)),
            )
        };
        assert!(cancel(None).await.is_err());
        assert!(cancel(Some(tend::fleet::NodeId::generate())).await.is_err());
        // The second is the retry of a lost answer.
        for _ in 0..2 {
            let RelayFrame::Result { result, .. } = cancel(Some(node.clone())).await.unwrap()
            else {
                panic!("a result");
            };
            assert_eq!(
                result.collaboration_request.unwrap().status,
                RequestStatus::Cancelled
            );
        }
        let _ = shutdown.send(());
        handle.await.unwrap();
    }

    /// A relay whose hello still offers Close all, over a host that turned
    /// it off since: the holding daemon refuses, and its reason reaches the
    /// controller. Nothing is closed.
    #[tokio::test]
    async fn close_all_switched_off_since_the_hello_is_refused_with_the_hosts_reason() {
        use tend::collaboration::{CollaborationOptions, CollaborationStore};
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("relay-close-off.sock");
        let mailbox = CollaborationStore::in_memory(CollaborationOptions::default());
        mailbox.set_close_unanswerable(false);
        let server = tend::ipc::Server::new(socket.clone(), tend::Store::shared())
            .with_collaboration(mailbox);
        let (shutdown, rx) = tokio::sync::broadcast::channel(1);
        let handle = tokio::spawn(async move { server.run(rx).await.unwrap() });
        for _ in 0..300 {
            if socket.exists() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let error = handle_request(
            RelayRequest::DecisionCloseUnanswerable {
                request_id: "transport-1".into(),
                close: tend::fleet::FleetCloseUnanswerable {
                    items: Vec::new(),
                    actor: "web:owner".into(),
                    surface: "web".into(),
                    controller: "controller".into(),
                    device: false,
                },
            },
            Client::new(socket),
            Vec::new(),
            Arc::new(AtomicU64::new(0)),
        )
        .await
        .unwrap_err();
        // What `run` puts in the error frame.
        let message = error.to_string();
        shutdown.send(()).unwrap();
        handle.await.unwrap();
        assert!(message.contains("turned off"), "{message}");
    }

    /// A controller that takes deltas gets the first snapshot whole with a
    /// token, then only what changed since the one it names; a basis this
    /// connection never sent gets the whole snapshot again.
    #[tokio::test]
    async fn a_named_basis_is_answered_with_its_changes() {
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("delta.sock");
        let store = tend::Store::shared();
        let agent = |session: &str| -> tend::Agent {
            serde_json::from_value(serde_json::json!({
                "kind": "codex", "agent_session_id": session, "pane": "%1", "state": "working",
                "started_at": "2026-12-14T00:00:00Z", "last_activity_at": "2026-12-14T00:00:00Z",
                "state_entered_at": "2026-12-14T00:00:00Z",
                "last_response": "r".repeat(20_000),
            }))
            .unwrap()
        };
        store
            .hydrate(vec![agent("one"), agent("two"), agent("three")])
            .await;
        let server = tend::ipc::Server::new(socket.clone(), store.clone());
        let (shutdown, rx) = tokio::sync::broadcast::channel(1);
        let handle = tokio::spawn(async move { server.run(rx).await.unwrap() });
        for _ in 0..100 {
            if socket.exists() {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        let client = Client::new(socket);
        let sent = Mutex::new(SnapshotBases::default());
        let ask = |basis: Option<String>| {
            answer_snapshot(
                "s".into(),
                Some((&sent, basis)),
                &client,
                &[],
                Arc::new(AtomicU64::new(0)),
            )
        };

        let RelayFrame::Snapshot {
            snapshot: first,
            token: Some(first_token),
            ..
        } = ask(None).await.unwrap()
        else {
            panic!("the first snapshot travels whole, with a token");
        };
        assert!(
            store
                .update_recap_if_changed("two", "moved on".into())
                .await
        );
        let frame = ask(Some(first_token.clone())).await.unwrap();
        let encoded = serde_json::to_vec(&frame).unwrap().len();
        let RelayFrame::SnapshotDelta {
            basis,
            token,
            delta,
            trusted_hubs,
            ..
        } = frame
        else {
            panic!("a held basis gets the changes: {frame:?}");
        };
        assert_eq!(basis, first_token);
        assert!(trusted_hubs.is_some());
        let changed = delta
            .agents
            .iter()
            .filter(|item| matches!(item, tend::fleet::DeltaItem::New(_)))
            .count();
        assert_eq!(changed, 1, "only the changed agent travels");
        assert!(encoded < 30_000, "the delta took {encoded} bytes");
        let rebuilt = tend::fleet::as_received(&*delta)
            .unwrap()
            .apply(&first)
            .unwrap();
        let expected = store.snapshot().await;
        let recap = |agents: &[tend::Agent]| {
            agents
                .iter()
                .map(|agent| (agent.session_id.clone(), agent.recap.clone()))
                .collect::<std::collections::BTreeMap<_, _>>()
        };
        assert_eq!(recap(&rebuilt.agents), recap(&expected));

        // The new token is a basis too; one never sent is not.
        assert!(matches!(
            ask(Some(token)).await.unwrap(),
            RelayFrame::SnapshotDelta { .. }
        ));
        assert!(matches!(
            ask(Some("unknown".into())).await.unwrap(),
            RelayFrame::Snapshot { token: Some(_), .. }
        ));
        shutdown.send(()).unwrap();
        handle.await.unwrap();
    }

    /// Every agent record the relay sends carries, inside the record, the
    /// fields of that record a reader other than the operator never gets, as
    /// its own daemon classifies them: here a `pending_command` naming one
    /// of its external rows. A transition queued behind newer ones keeps the
    /// list of its own record, not of the row as it is by the time it is
    /// written.
    #[tokio::test]
    #[allow(clippy::too_many_lines)] // snapshot, then three queued transitions
    async fn every_agent_record_carries_its_own_public_fields() {
        use tend::collaboration::{CollaborationOptions, CollaborationStore, Participant, RoomId};
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("public-view.sock");
        let mailbox = CollaborationStore::in_memory(CollaborationOptions::default());
        let room = RoomId {
            host: "tmux".into(),
            socket: Some("default".into()),
            window_id: "@1".into(),
        };
        let external = mailbox
            .external_message(
                &Participant::external("dots", "eng-1"),
                Participant::console(room),
                "which repo?",
                ("ws".into(), "w1".into()),
                uuid::Uuid::new_v4().to_string(),
                None,
            )
            .await
            .unwrap()
            .id;
        let store = tend::Store::shared();
        let agent = |session: &str, command: String| -> tend::Agent {
            serde_json::from_value(serde_json::json!({
                "kind": "codex", "agent_session_id": session, "pane": "%1", "state": "working",
                "started_at": "2026-12-14T00:00:00Z", "last_activity_at": "2026-12-14T00:00:00Z",
                "state_entered_at": "2026-12-14T00:00:00Z", "pending_command": command,
            }))
            .unwrap()
        };
        store
            .hydrate(vec![
                agent("reading", format!("tend msg wait {external}")),
                agent("plain", "cargo test".into()),
            ])
            .await;
        let store_for_events = store.clone();
        let server =
            tend::ipc::Server::new(socket.clone(), store).with_collaboration(mailbox.clone());
        let (shutdown, rx) = tokio::sync::broadcast::channel(1);
        let handle = tokio::spawn(async move { server.run(rx).await.unwrap() });
        for _ in 0..100 {
            if socket.exists() {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        let client = Client::new(socket);
        let client_for_stream = client.clone();
        let frame = handle_request(
            RelayRequest::Snapshot {
                request_id: "s".into(),
                delta: false,
                basis: None,
            },
            client,
            Vec::new(),
            Arc::new(AtomicU64::new(0)),
        )
        .await
        .unwrap();
        let RelayFrame::Snapshot {
            snapshot,
            trusted_hubs,
            ..
        } = frame
        else {
            panic!("{frame:?}");
        };
        // Every snapshot carries the trust list, so an enrolment reaches a
        // connection opened before it.
        assert!(trusted_hubs.is_some());
        let listed = |session: &str| {
            snapshot
                .agents
                .iter()
                .find(|agent| agent.session_id == session)
                .and_then(|agent| agent.public_omit.clone())
        };
        assert_eq!(listed("reading"), Some(vec!["pending_command".to_owned()]));
        assert_eq!(listed("plain"), Some(Vec::new()));

        // Three transitions queue before any is read: the first record names
        // the external row, the last no longer does.
        let mut transitions = client_for_stream
            .subscribe_with_public_omissions()
            .await
            .unwrap();
        let event = |value: serde_json::Value| -> tend::AgentEvent {
            serde_json::from_value(value).unwrap()
        };
        let id = serde_json::json!({"kind": "codex", "session_id": "queued", "pane": "%2"});
        let at = "2026-12-14T00:00:01Z";
        for value in [
            serde_json::json!({"type": "tool_started", "id": id, "tool": "Bash",
                "command": format!("tend msg wait {external}"), "at": at}),
            serde_json::json!({"type": "turn_stopped", "id": id, "at": "2026-12-14T00:00:02Z"}),
            serde_json::json!({"type": "prompt_submitted", "id": id, "prompt": "next",
                "at": "2026-12-14T00:00:03Z"}),
        ] {
            store_for_events.apply(&event(value)).await;
        }
        let mut read = Vec::new();
        while read.len() < 3 {
            let transition = transitions.recv().await.unwrap().unwrap();
            if transition.agent.session_id == "queued" {
                read.push(transition);
            }
        }
        assert_eq!(
            read[0].agent.pending_command.as_deref(),
            Some(format!("tend msg wait {external}").as_str())
        );
        assert!(
            read[0]
                .agent
                .public_omit
                .as_ref()
                .is_some_and(|omit| omit.contains(&"pending_command".to_owned())),
            "{:?}",
            read[0].agent.public_omit
        );
        assert_eq!(read[2].agent.pending_command, None);
        assert!(
            read[2]
                .agent
                .public_omit
                .as_ref()
                .is_some_and(|omit| !omit.contains(&"pending_command".to_owned())),
            "{:?}",
            read[2].agent.public_omit
        );
        // A plain subscription's records carry no list.
        let mut plain = client_for_stream.subscribe().await.unwrap();
        store_for_events
            .apply(&event(serde_json::json!({"type": "turn_stopped", "id": id,
                "at": "2026-12-14T00:00:04Z"})))
            .await;
        let transition = plain.recv().await.unwrap().unwrap();
        assert_eq!(transition.agent.public_omit, None);
        let _ = shutdown.send(());
        handle.await.unwrap();
    }

    /// A device read is answered only over a connection whose own daemon
    /// lists the redaction capability, already redacted by that daemon in
    /// the one flagged request: a question receipt (a peeked request) whose
    /// text names an external row reads `[external]` for a device and as
    /// written for the owner; the external row itself reads as an unknown
    /// id; a capture comes as redacted text without raw bytes; no request
    /// lists the ids; a daemon on the connection without the capability gets
    /// no device read at all (nothing past its `hello`).
    #[tokio::test]
    #[allow(clippy::too_many_lines)] // the redacting daemon, then one without it
    async fn a_device_read_is_redacted_by_a_daemon_that_says_it_can_on_that_connection() {
        use tend::collaboration::{
            CollaborationOptions, CollaborationStore, HumanAction, Participant, RoomId,
        };
        use tokio::io::{AsyncBufReadExt as _, AsyncWriteExt as _};
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("redacting.sock");
        let mailbox = CollaborationStore::in_memory(CollaborationOptions::default());
        let room = RoomId {
            host: "tmux".into(),
            socket: Some("default".into()),
            window_id: "@1".into(),
        };
        let external = mailbox
            .external_message(
                &Participant::external("dots", "eng-1"),
                Participant::console(room.clone()),
                "which repo?",
                ("ws".into(), "w1".into()),
                uuid::Uuid::new_v4().to_string(),
                None,
            )
            .await
            .unwrap()
            .id;
        let mut sender = Participant::console(room.clone());
        sender.console = false;
        sender.agent_kind = tend::AgentKind::Codex;
        sender.agent_session_id = "agent".into();
        sender.pane = "%1".into();
        let ordinary = mailbox
            .create(
                sender,
                Participant::console(room),
                tend::collaboration::NewRequest {
                    body: format!("Can I proceed with {external}?"),
                    human_action: Some(HumanAction::Choice),
                    ..Default::default()
                },
            )
            .await
            .unwrap()
            .id;
        // A review decided elsewhere with a note naming the external row.
        let reviews = tend::review::ReviewStore::in_memory();
        let actor = |kind| tend::review::ReviewActor {
            kind,
            label: Some("web".into()),
        };
        let review = reviews
            .create(tend::review::NewReview {
                target: tend::review::ReviewTarget::Session {
                    provider: None,
                    session_id: "s".into(),
                },
                summary: "check the migration".into(),
                anchor: None,
                idempotency_key: None,
                requested_by: actor(tend::review::ActorKind::Agent),
                decision: None,
            })
            .await
            .unwrap();
        let theirs = tend::decision::Submission {
            key: uuid::Uuid::new_v4().to_string(),
            actor: "web:token".into(),
            by: None,
        };
        reviews
            .dispose_submitted(
                review.id.clone(),
                tend::review::DispositionKind::Accepted,
                actor(tend::review::ActorKind::User),
                Some(format!("fine once {external} lands")),
                None,
                theirs,
                true,
            )
            .await
            .unwrap();
        // A pane showing the external row's id, whole and cut at a line's
        // end, on both the daemon's and the relay's backend.
        let info: tend::tmux::PaneInfo = serde_json::from_value(serde_json::json!({
            "pane_id": "%7", "session_id": "$1", "session": "s", "window_id": "@1",
            "window_index": "0", "pane_index": "0", "tty": "", "current_command": "codex",
            "title": "", "pane_pid": 0,
        }))
        .unwrap();
        let key = PaneKey::from_pane(HostKind::Tmux, &info);
        let screen = format!("waiting on {external}\nnext line ends {}", &external[..12]);
        let backend: SharedBackend = Arc::new(ScreenBackend {
            pane: info,
            screen: screen.clone(),
        });
        let server = tend::ipc::Server::new(socket.clone(), tend::Store::shared())
            .with_collaboration(mailbox.clone())
            .with_reviews(reviews)
            .with_backends(vec![Arc::clone(&backend)]);
        let (shutdown, rx) = tokio::sync::broadcast::channel(1);
        let handle = tokio::spawn(async move { server.run(rx).await.unwrap() });
        for _ in 0..100 {
            if socket.exists() {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        let receipt = |device: bool| {
            handle_request(
                RelayRequest::ReviewSubmissionCheck {
                    request_id: "receipt".into(),
                    check: tend::decision::ReviewSubmissionCheck {
                        id: review.id.clone(),
                        submission: tend::decision::Submission {
                            key: uuid::Uuid::new_v4().to_string(),
                            actor: "device:dev_phone".into(),
                            by: None,
                        },
                        generation: None,
                    },
                    device,
                },
                Client::new(socket.clone()),
                Vec::new(),
                Arc::new(AtomicU64::new(0)),
            )
        };
        let text = serde_json::to_string(&receipt(true).await.unwrap()).unwrap();
        assert!(text.contains("fine once [external] lands"), "{text}");
        assert!(!text.contains(&external), "{text}");
        let text = serde_json::to_string(&receipt(false).await.unwrap()).unwrap();
        assert!(text.contains(&external), "{text}");
        let pane = PaneKey {
            window: WindowKey {
                session: SessionKey {
                    endpoint: BackendEndpoint {
                        host: HostKind::Tmux,
                        socket: "default".into(),
                    },
                    session_id: "console".into(),
                },
                window_id: "console".into(),
            },
            pane_id: "console".into(),
        };
        let get = |device: bool| RelayRequest::CollaborationGet {
            request_id: "get".into(),
            pane: pane.clone(),
            collaboration_request_id: ordinary.clone(),
            peek: true,
            device,
        };
        let read = |client: Client, request: RelayRequest| {
            handle_request(request, client, Vec::new(), Arc::new(AtomicU64::new(0)))
        };
        let device = read(Client::new(socket.clone()), get(true)).await.unwrap();
        let text = serde_json::to_string(&device).unwrap();
        assert!(text.contains("Can I proceed with [external]?"), "{text}");
        assert!(!text.contains(&external), "{text}");
        let owner = read(Client::new(socket.clone()), get(false)).await.unwrap();
        assert!(serde_json::to_string(&owner).unwrap().contains(&external));

        // The external row itself: the source daemon refuses a device's
        // read exactly as one of an id it never had, before anything is
        // returned; the owner still reads it.
        let refused = |id: &str| {
            let id = id.to_owned();
            let request = RelayRequest::CollaborationGet {
                request_id: "get".into(),
                pane: pane.clone(),
                collaboration_request_id: id.clone(),
                peek: true,
                device: true,
            };
            let client = Client::new(socket.clone());
            async move { format!("{:#}", read(client, request).await.unwrap_err()).replace(&id, "<id>") }
        };
        let unknown = "req_18e0000000000000_1";
        assert_eq!(refused(&external).await, refused(unknown).await);
        assert!(refused(unknown).await.contains("not found"));
        let owner = read(
            Client::new(socket.clone()),
            RelayRequest::CollaborationGet {
                request_id: "get".into(),
                pane: pane.clone(),
                collaboration_request_id: external.clone(),
                peek: true,
                device: false,
            },
        )
        .await
        .unwrap();
        assert!(serde_json::to_string(&owner).unwrap().contains(&external));

        // A device's capture: the text only (no raw bytes), redacted by
        // this daemon on the same request; the owner's keeps both.
        // The device's capture is taken by the daemon (the relay is given
        // no backend for it); the owner's by the relay, as before.
        let capture = |device: bool| {
            handle_request(
                RelayRequest::Capture {
                    request_id: "capture".into(),
                    pane: key.clone(),
                    device,
                },
                Client::new(socket.clone()),
                if device {
                    Vec::new()
                } else {
                    vec![Arc::clone(&backend)]
                },
                Arc::new(AtomicU64::new(0)),
            )
        };
        let RelayFrame::Result { result, .. } = capture(true).await.unwrap() else {
            panic!("a capture answers with a result")
        };
        assert!(result.capture_raw_base64.is_none(), "{result:?}");
        let text = result.capture.clone().unwrap();
        assert!(text.contains("waiting on [external]"), "{text}");
        assert!(!text.contains(&external[..12]), "{text}");
        let RelayFrame::Result { result, .. } = capture(false).await.unwrap() else {
            panic!("a capture answers with a result")
        };
        assert!(result.capture_raw_base64.is_some());
        assert!(result.capture.unwrap().contains(&external));

        // No IPC request takes text from the caller and answers it
        // redacted, nor hands this daemon's external row ids out.
        let probe = Client::new(socket.clone())
            .call(&serde_json::json!({
                "protocol": tend::event::PROTOCOL_VERSION, "kind": "device_capture",
                "text": format!("is {external} one?"),
            }))
            .await;
        assert!(
            probe.as_ref().map_or(true, |answer| answer["ok"] != true
                && answer.get("capture").is_none()),
            "{probe:?}"
        );
        let listed = Client::new(socket.clone())
            .call(&serde_json::json!({
                "protocol": tend::event::PROTOCOL_VERSION, "kind": "external_request_ids",
            }))
            .await;
        assert!(
            listed.as_ref().map_or(true, |answer| answer["ok"] != true
                && answer.get("external_request_ids").is_none()),
            "{listed:?}"
        );
        let _ = shutdown.send(());
        handle.await.unwrap();

        // A daemon that does not list the capability on its connection (one
        // swapped in under a relay that advertised it earlier, here one that
        // lists only the unreleased `device_redaction_v1`/`_v2`): the device read
        // fails before its request is sent; the owner's still goes.
        let old = dir.path().join("old.sock");
        let listener = tend::transport::Listener::bind(&old).unwrap();
        let asked = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
        let log = Arc::clone(&asked);
        tokio::spawn(async move {
            while let Ok(stream) = listener.accept().await {
                let log = Arc::clone(&log);
                tokio::spawn(async move {
                    let (reader, mut writer) = tokio::io::split(stream);
                    let mut lines = tokio::io::BufReader::new(reader).lines();
                    while let Ok(Some(line)) = lines.next_line().await {
                        let request: serde_json::Value = serde_json::from_str(&line).unwrap();
                        let kind = request["kind"].as_str().unwrap_or_default().to_owned();
                        let answer = if kind == "hello" {
                            // An unreleased intermediate build's name.
                            serde_json::json!({
                                "ok": true,
                                "capabilities": ["device_redaction_v1", "device_redaction_v2"],
                                "protocol": tend::event::PROTOCOL_VERSION,
                            })
                        } else {
                            log.lock().unwrap().push(kind);
                            serde_json::json!({"ok": false, "error": "no such request"})
                        };
                        let mut bytes = serde_json::to_vec(&answer).unwrap();
                        bytes.push(b'\n');
                        if writer.write_all(&bytes).await.is_err() {
                            return;
                        }
                    }
                });
            }
        });
        let error = read(Client::new(old.clone()), get(true)).await.unwrap_err();
        assert!(
            format!("{error:#}").contains(tend::collaboration::redact::DEVICE_REDACTION_CAPABILITY),
            "{error:#}"
        );
        assert!(
            asked.lock().unwrap().is_empty(),
            "{:?}",
            asked.lock().unwrap()
        );
        let _ = read(Client::new(old), get(false)).await;
        assert_eq!(asked.lock().unwrap().len(), 1);
    }

    /// A device write (Keep, Seen, Close all, an answer or a reply) goes only
    /// over a connection whose daemon lists `device_decisions_v2`, and a
    /// device read only over one listing `device_redaction_v3`: a daemon
    /// rolled back under a relay that announced them earlier, here one
    /// listing only the names unreleased intermediate builds used
    /// (`device_decisions_v1`, `device_redaction_v1`/`_v2`), gets nothing
    /// past its `hello` (it would ignore the device flag and act as the
    /// owner); the owner's writes still go.
    #[tokio::test]
    #[allow(clippy::too_many_lines)] // every device write, then the owner's
    async fn a_daemon_with_only_old_capability_names_gets_no_device_read_or_write() {
        use tend::collaboration::RequestStatus;
        use tend::fleet::{FleetCloseUnanswerable, FleetDecisionKeep, FleetDecisionSeen};
        use tokio::io::{AsyncBufReadExt as _, AsyncWriteExt as _};
        let dir = tempfile::tempdir().unwrap();
        let old = dir.path().join("rolled-back.sock");
        let listener = tend::transport::Listener::bind(&old).unwrap();
        let asked = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
        let log = Arc::clone(&asked);
        tokio::spawn(async move {
            while let Ok(stream) = listener.accept().await {
                let log = Arc::clone(&log);
                tokio::spawn(async move {
                    let (reader, mut writer) = tokio::io::split(stream);
                    let mut lines = tokio::io::BufReader::new(reader).lines();
                    while let Ok(Some(line)) = lines.next_line().await {
                        let request: serde_json::Value = serde_json::from_str(&line).unwrap();
                        let kind = request["kind"].as_str().unwrap_or_default().to_owned();
                        let answer = if kind == "hello" {
                            // Only the names unreleased intermediate builds
                            // of this change advertised before the
                            // behaviour was complete.
                            serde_json::json!({
                                "ok": true,
                                "capabilities": [
                                    "device_redaction_v1",
                                    "device_redaction_v2",
                                    "device_decisions_v1",
                                ],
                                "protocol": tend::event::PROTOCOL_VERSION,
                            })
                        } else {
                            log.lock().unwrap().push(kind);
                            serde_json::json!({"ok": false, "error": "no such request"})
                        };
                        let mut bytes = serde_json::to_vec(&answer).unwrap();
                        bytes.push(b'\n');
                        if writer.write_all(&bytes).await.is_err() {
                            return;
                        }
                    }
                });
            }
        });
        let pane = PaneKey {
            window: WindowKey {
                session: SessionKey {
                    endpoint: BackendEndpoint {
                        host: HostKind::Tmux,
                        socket: "default".into(),
                    },
                    session_id: "console".into(),
                },
                window_id: "console".into(),
            },
            pane_id: "console".into(),
        };
        let writes = |device: bool| {
            let who = || "device:dev_phone".to_owned();
            vec![
                RelayRequest::DecisionKeep {
                    request_id: "k".into(),
                    keep: FleetDecisionKeep {
                        id: "req_1".into(),
                        episode: "e".into(),
                        actor: who(),
                        surface: "ios".into(),
                        controller: "local".into(),
                        device,
                    },
                },
                RelayRequest::DecisionSeen {
                    request_id: "s".into(),
                    seen: FleetDecisionSeen {
                        id: "req_1".into(),
                        actor: who(),
                        surface: "ios".into(),
                        controller: "local".into(),
                        device,
                    },
                },
                RelayRequest::DecisionCloseUnanswerable {
                    request_id: "c".into(),
                    close: FleetCloseUnanswerable {
                        items: vec![tend::collaboration::subject_check::CloseItem {
                            request_id: "req_1".into(),
                            episode: "e".into(),
                        }],
                        actor: who(),
                        surface: "ios".into(),
                        controller: "local".into(),
                        device,
                    },
                },
                RelayRequest::DecisionAnswer {
                    request_id: "a".into(),
                    collaboration_request_id: "req_1".into(),
                    status: RequestStatus::Completed,
                    body: "yes".into(),
                    generation: None,
                    submission: tend::decision::Submission {
                        key: uuid::Uuid::new_v4().to_string(),
                        actor: who(),
                        by: None,
                    },
                    device,
                },
                RelayRequest::CollaborationReply {
                    request_id: "r".into(),
                    pane: pane.clone(),
                    collaboration_request_id: "req_1".into(),
                    status: RequestStatus::Completed,
                    body: "yes".into(),
                    report: None,
                    device,
                },
                RelayRequest::CollaborationReplyContract {
                    request_id: "rc".into(),
                    pane: pane.clone(),
                    collaboration_request_id: "req_1".into(),
                    status: RequestStatus::Completed,
                    body: "yes".into(),
                    report: None,
                    device,
                },
            ]
        };
        for request in writes(true) {
            let error = handle_request(
                request,
                Client::new(old.clone()),
                Vec::new(),
                Arc::new(AtomicU64::new(0)),
            )
            .await
            .unwrap_err();
            assert!(
                format!("{error:#}").contains(tend::decision_queue::DEVICE_DECISIONS_CAPABILITY),
                "{error:#}"
            );
        }
        // A device read there is refused the same way (old redaction names).
        let error = handle_request(
            RelayRequest::CollaborationGet {
                request_id: "g".into(),
                pane: pane.clone(),
                collaboration_request_id: "req_1".into(),
                peek: true,
                device: true,
            },
            Client::new(old.clone()),
            Vec::new(),
            Arc::new(AtomicU64::new(0)),
        )
        .await
        .unwrap_err();
        assert!(
            format!("{error:#}").contains(tend::collaboration::redact::DEVICE_REDACTION_CAPABILITY),
            "{error:#}"
        );
        assert!(
            asked.lock().unwrap().is_empty(),
            "{:?}",
            asked.lock().unwrap()
        );
        for request in writes(false) {
            let _ = handle_request(
                request,
                Client::new(old.clone()),
                Vec::new(),
                Arc::new(AtomicU64::new(0)),
            )
            .await;
        }
        assert_eq!(
            asked.lock().unwrap().len(),
            6,
            "{:?}",
            asked.lock().unwrap()
        );
    }

    /// When a tmux lists its panes.
    #[derive(Clone, Copy, PartialEq)]
    enum Answers {
        AtOnce,
        /// Only to a look that waits longer, which the relay does not do.
        Slowly,
    }

    /// A tmux that takes text without confirming it when `confirms` is off.
    struct SlowBackend {
        pane: tend::tmux::PaneInfo,
        answers: Answers,
        confirms: bool,
        typed: Mutex<Vec<String>>,
    }

    impl SlowBackend {
        fn listing(&self, answered: bool) -> tend::backend::PaneObservation {
            if answered {
                tend::backend::PaneObservation::complete(vec![self.pane.clone()])
            } else {
                tend::backend::PaneObservation::incomplete(Vec::new())
            }
        }
    }

    impl tend::backend::PaneBackend for SlowBackend {
        fn kind(&self) -> HostKind {
            HostKind::Tmux
        }
        fn list_panes(&self) -> Vec<tend::tmux::PaneInfo> {
            self.observe_panes().panes
        }
        fn observe_panes(&self) -> tend::backend::PaneObservation {
            self.listing(self.answers == Answers::AtOnce)
        }
        fn observe_panes_patiently(&self) -> tend::backend::PaneObservation {
            self.listing(true)
        }
        fn resolve_pane(&self, _: &str) -> Option<tend::tmux::PaneInfo> {
            None
        }
        fn capture_pane(&self, _: &str) -> Option<String> {
            None
        }
        fn pane_pid_map(&self) -> std::collections::HashMap<u32, String> {
            std::collections::HashMap::new()
        }
        fn current_pane(&self) -> Option<String> {
            None
        }
        fn focus_pane(&self, _: &str) -> bool {
            false
        }
        fn send_text(&self, _: &str, text: &str) -> bool {
            self.typed.lock().unwrap().push(text.into());
            self.confirms
        }
        fn caps(&self) -> tend::backend::BackendCaps {
            tend::backend::BackendCaps::default()
        }
    }

    /// Relay one prompt to a [`SlowBackend`]: the outcome, and what was typed.
    async fn relay_to_slow(
        answers: Answers,
        confirms: bool,
        gone: bool,
    ) -> (Result<RelayFrame>, Vec<String>) {
        let info: tend::tmux::PaneInfo = serde_json::from_value(serde_json::json!({
            "pane_id": "%7", "session_id": "$1", "session": "s", "window_id": "@1",
            "window_index": "0", "pane_index": "0", "tty": "", "current_command": "codex",
            "title": "", "pane_pid": 0,
        }))
        .unwrap();
        let mut pane = PaneKey::from_pane(HostKind::Tmux, &info);
        if gone {
            pane.pane_id = "%8".into();
        }
        let slow = Arc::new(SlowBackend {
            pane: info,
            answers,
            confirms,
            typed: Mutex::default(),
        });
        let dir = tempfile::tempdir().unwrap();
        let outcome = handle_request(
            RelayRequest::SendPrompt {
                request_id: "one".into(),
                pane,
                text: "hello".into(),
                submit: true,
                origin: None,
                force: None,
            },
            Client::new(dir.path().join("no-daemon.sock")),
            vec![slow.clone() as SharedBackend],
            Arc::new(AtomicU64::new(0)),
        )
        .await;
        let typed = slow.typed.lock().unwrap().clone();
        (outcome, typed)
    }

    #[tokio::test]
    async fn a_relayed_prompt_to_a_slow_tmux_is_not_told_that_its_pane_is_gone() {
        let (sent, typed) = relay_to_slow(Answers::AtOnce, true, false).await;
        sent.expect("listed at once");
        assert_eq!(typed, ["hello", "\r"]);

        let (refused, typed) = relay_to_slow(Answers::Slowly, true, false).await;
        let error = refused.unwrap_err().to_string();
        assert!(error.contains("could not check pane %7"), "{error}");
        assert!(typed.is_empty(), "{typed:?}");

        let (refused, typed) = relay_to_slow(Answers::AtOnce, true, true).await;
        let error = refused.unwrap_err().to_string();
        assert!(error.contains("no longer exists"), "{error}");
        assert!(typed.is_empty(), "{typed:?}");
    }

    #[tokio::test]
    async fn an_unconfirmed_relayed_prompt_is_not_called_refused() {
        let (unconfirmed, typed) = relay_to_slow(Answers::AtOnce, false, false).await;
        let error = unconfirmed.unwrap_err().to_string();
        assert!(error.contains("it may have been typed"), "{error}");
        assert_eq!(typed, ["hello"]);
    }

    /// A pane whose screen is fixed, for a relayed capture.
    struct ScreenBackend {
        pane: tend::tmux::PaneInfo,
        screen: String,
    }

    impl tend::backend::PaneBackend for ScreenBackend {
        fn kind(&self) -> HostKind {
            HostKind::Tmux
        }
        fn list_panes(&self) -> Vec<tend::tmux::PaneInfo> {
            vec![self.pane.clone()]
        }
        fn resolve_pane(&self, _: &str) -> Option<tend::tmux::PaneInfo> {
            Some(self.pane.clone())
        }
        fn capture_pane(&self, _: &str) -> Option<String> {
            Some(self.screen.clone())
        }
        fn capture_pane_on(&self, _: Option<&str>, _: &str) -> Option<String> {
            Some(self.screen.clone())
        }
        fn pane_pid_map(&self) -> std::collections::HashMap<u32, String> {
            std::collections::HashMap::new()
        }
        fn current_pane(&self) -> Option<String> {
            None
        }
        fn focus_pane(&self, _: &str) -> bool {
            false
        }
    }

    /// A paired device's answer, relayed, is refused by the holding daemon
    /// under its lock on an external row, in the daemon's own words (as for
    /// an unknown id), whichever reply variant carries it; an ordinary
    /// question still takes it.
    #[tokio::test]
    #[allow(clippy::too_many_lines)] // both reply variants, both rows
    async fn a_relayed_device_answer_on_an_external_row_reads_as_an_unknown_id() {
        use tend::collaboration::{
            CollaborationOptions, CollaborationStore, HumanAction, Participant, RequestStatus,
            RoomId,
        };
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("device-relay.sock");
        let mailbox = CollaborationStore::in_memory(CollaborationOptions::default());
        let room = RoomId {
            host: "tmux".into(),
            socket: Some("default".into()),
            window_id: "@1".into(),
        };
        let external = mailbox
            .external_message(
                &Participant::external("dots", "eng-1"),
                Participant::console(room.clone()),
                "which repo?",
                ("ws".into(), "w1".into()),
                uuid::Uuid::new_v4().to_string(),
                None,
            )
            .await
            .unwrap()
            .id;
        let mut sender = Participant::console(room.clone());
        sender.console = false;
        sender.agent_kind = tend::AgentKind::Codex;
        sender.agent_session_id = "agent".into();
        sender.pane = "%1".into();
        let ordinary = mailbox
            .create(
                sender,
                Participant::console(room),
                tend::collaboration::NewRequest {
                    body: "Which deployment target?".into(),
                    human_action: Some(HumanAction::Choice),
                    ..Default::default()
                },
            )
            .await
            .unwrap()
            .id;
        let server = tend::ipc::Server::new(socket.clone(), tend::Store::shared())
            .with_collaboration(mailbox.clone());
        let (shutdown, rx) = tokio::sync::broadcast::channel(1);
        let handle = tokio::spawn(async move { server.run(rx).await.unwrap() });
        for _ in 0..100 {
            if socket.exists() {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        let client = Client::new(socket);
        let pane = PaneKey {
            window: WindowKey {
                session: SessionKey {
                    endpoint: BackendEndpoint {
                        host: HostKind::Tmux,
                        socket: "default".into(),
                    },
                    session_id: "console".into(),
                },
                window_id: "console".into(),
            },
            pane_id: "console".into(),
        };
        let revision = Arc::new(AtomicU64::new(0));
        let reply = |id: &str, device: bool| RelayRequest::CollaborationReply {
            request_id: "reply".into(),
            pane: pane.clone(),
            collaboration_request_id: id.into(),
            status: RequestStatus::Completed,
            body: "main".into(),
            report: None,
            device,
        };
        let error = handle_request(
            reply(&external, true),
            client.clone(),
            vec![],
            revision.clone(),
        )
        .await
        .unwrap_err();
        let message = super::relay_error_message(&error);
        assert!(
            message.contains(&format!("request not found: {external}")),
            "{message}"
        );
        let unwritten = || async {
            mailbox
                .peek_for(
                    &Participant::console(RoomId {
                        host: "tmux".into(),
                        socket: Some("default".into()),
                        window_id: "@1".into(),
                    }),
                    &external,
                )
                .await
                .unwrap()
                .reply
                .is_none()
        };
        assert!(unwritten().await, "the device's answer was not written");
        handle_request(
            reply(&ordinary, true),
            client.clone(),
            vec![],
            revision.clone(),
        )
        .await
        .unwrap();
        let answer = RelayRequest::DecisionAnswer {
            request_id: "answer".into(),
            collaboration_request_id: external.clone(),
            status: RequestStatus::Completed,
            body: "main".into(),
            generation: None,
            submission: tend::decision::Submission {
                key: uuid::Uuid::new_v4().to_string(),
                actor: "device:phone".into(),
                by: None,
            },
            device: true,
        };
        let error = handle_request(answer, client.clone(), vec![], revision)
            .await
            .unwrap_err();
        let message = super::relay_error_message(&error);
        // Refused as no such request, or (under an agent's environment) as
        // not the person's: never written.
        assert!(
            message.contains(&format!("request not found: {external}"))
                || message.contains("only the person"),
            "{message}"
        );
        assert!(unwritten().await);
        shutdown.send(()).unwrap();
        handle.await.unwrap();
    }
}
