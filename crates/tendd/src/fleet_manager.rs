//! Persistent SSH connection manager for physical Tend Fleet hosts.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::hash::{Hash, Hasher};
use std::path::Path;
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use tend::backend::lookup::{look, look_again, still_awaited, unread_message, PaneLookup};
use tend::collaboration::CollaborationOrigin;
use tend::config::{FleetCapturePolicy, FleetConfig, FleetConnectPolicy, FleetHostConfig};
use tend::fleet::{
    load_or_create_node_id, read_bounded_line_resumable, sanitize_capture_text,
    sanitize_raw_capture_base64, sanitize_terminal_text, validate_label_value,
    FleetCapturedWindowPane, FleetCommandEnvelope, FleetCommandReceiver, FleetCommandResult,
    FleetHostSnapshot, FleetHostState, FleetOperation, FleetRuntime, FleetStore,
    FleetWindowCapture, HostAccessMode, NodeId, RelayFrame, RelayHello, RelayRequest,
    RemoteSnapshot, SnapshotBases, FLEET_BOUNDED_CLAIM_CAPABILITY, FLEET_CAPABILITIES,
    FLEET_CLOSE_UNANSWERABLE_CAPABILITY, FLEET_DECISION_HISTORY_CAPABILITY,
    FLEET_DECISION_QUEUE_CAPABILITY, FLEET_DECISION_UNANSWERABLE_CAPABILITY,
    FLEET_MAX_DIAGNOSTIC_BYTES, FLEET_MAX_FRAME_BYTES, FLEET_PROTOCOL_VERSION,
    FLEET_REVIEW_DISPOSE_CAPABILITY, FLEET_SEND_KEYS_CAPABILITY, FLEET_SERVER_INVENTORY_CAPABILITY,
    FLEET_WORKTREE_CHANGE_CAPABILITY, FLEET_WORKTREE_INVENTORY_CAPABILITY,
    FLEET_WORK_COMMAND_CAPABILITY, LOCAL_HOST_ALIAS,
};
use tend::tmux::SessionInfo;
use tend::work_control::{self, SshWorkTarget, WorkCommandLimits, WorkCommandSurface};
use tend::{HostKind, PaneKey, SharedBackend, SharedStore, WindowKey};
use time::OffsetDateTime;
use tokio::io::{AsyncWrite, AsyncWriteExt, BufReader};
use tokio::process::{ChildStdin, Command};
use tokio::sync::{broadcast, mpsc, oneshot, watch, RwLock, Semaphore};
use uuid::Uuid;

mod decision_batch;
mod relay_child;
#[cfg(test)]
mod slow_host_tests;

use relay_child::{RelayChild, StderrTail};

const MAX_BACKOFF: Duration = Duration::from_secs(30);
const MAX_PENDING_REQUESTS: usize = 64;
/// Longest one relay request may take to write. The connection loop does
/// nothing else meanwhile, its liveness check included.
const RELAY_WRITE_TIMEOUT: Duration = Duration::from_secs(30);

const HANDSHAKE_TIMED_OUT: &str = "timed out waiting for the remote relay handshake";

/// How the relay's `ssh` reaches a host.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SshRoute {
    /// As the user's OpenSSH configuration says: over a shared connection
    /// (`ControlPath`) when one is open.
    Configured,
    /// Over a connection of its own. A shared one whose network went away
    /// still accepts sessions and never answers, for as long as it is kept.
    Own,
}

impl SshRoute {
    /// The route after a failed attempt. A shared connection may also be the
    /// only one that can authenticate, so any failure of the other returns
    /// to it.
    fn after(self, error: &str) -> Self {
        match self {
            Self::Configured if error == HANDSHAKE_TIMED_OUT => Self::Own,
            _ => Self::Configured,
        }
    }

    /// Never a master for others: it would outlive the relay and hold its
    /// output open.
    fn ssh_args(self) -> &'static [&'static str] {
        match self {
            Self::Configured => &["-o", "ControlMaster=no"],
            Self::Own => &["-o", "ControlMaster=no", "-o", "ControlPath=none"],
        }
    }
}

#[allow(clippy::too_many_arguments)] // One call site; each is a distinct daemon handle.
pub(crate) async fn start(
    cfg: &FleetConfig,
    local_agents: SharedStore,
    backends: Vec<SharedBackend>,
    collaboration: Arc<tend::collaboration::CollaborationStore>,
    local_client: tend::ipc::Client,
    daemon_generation: u64,
    mailbox_changes: watch::Receiver<u64>,
    shutdown: broadcast::Receiver<()>,
) -> (FleetRuntime, tokio::task::JoinHandle<()>) {
    let store = Arc::new(FleetStore::new());
    let (runtime, receiver) = FleetRuntime::new(Arc::clone(&store));
    let local_transitions = local_agents.subscribe();
    let local_revision = Arc::new(AtomicU64::new(0));
    let (node_id, identity_error) = local_node_id();
    let local_snapshot =
        collect_local_snapshot(&local_agents, &backends, Arc::clone(&local_revision)).await;
    store
        .upsert_host(local_host(
            cfg,
            node_id.clone(),
            daemon_generation,
            local_snapshot,
            identity_error.clone(),
        ))
        .await;
    for (alias, host) in &cfg.hosts {
        store.upsert_host(base_host(alias, host, cfg.enabled)).await;
    }
    let config = cfg.clone();
    let handle = tokio::spawn(async move {
        run_manager(ManagerInput {
            cfg: config,
            store,
            commands: receiver,
            local: LocalManagerInput {
                agents: local_agents,
                backends,
                collaboration,
                client: local_client,
                mailbox_changes,
                transitions: local_transitions,
                revision: local_revision,
                identity_error,
                node_id,
            },
            shutdown,
        })
        .await;
    });
    (runtime, handle)
}

fn base_host(alias: &str, cfg: &FleetHostConfig, fleet_enabled: bool) -> FleetHostSnapshot {
    FleetHostSnapshot {
        alias: alias.into(),
        local: false,
        ssh_target: cfg.ssh.clone(),
        labels: cfg.labels.clone(),
        annotations: cfg.annotations.clone(),
        mode: cfg.mode,
        state: if fleet_enabled && cfg.enabled {
            FleetHostState::Connecting
        } else {
            FleetHostState::Disabled
        },
        node_id: None,
        hostname: None,
        os: None,
        arch: None,
        tend_version: None,
        protocol: None,
        capabilities: Vec::new(),
        daemon_generation: None,
        boot_id: None,
        latency_ms: None,
        last_seen_at: None,
        received_at: None,
        error: None,
        remote: None,
        trusted_hubs: Vec::new(),
    }
}

struct ManagerInput {
    cfg: FleetConfig,
    store: Arc<FleetStore>,
    commands: FleetCommandReceiver,
    local: LocalManagerInput,
    shutdown: broadcast::Receiver<()>,
}

struct LocalManagerInput {
    agents: SharedStore,
    backends: Vec<SharedBackend>,
    collaboration: Arc<tend::collaboration::CollaborationStore>,
    client: tend::ipc::Client,
    transitions: broadcast::Receiver<tend::Transition>,
    mailbox_changes: watch::Receiver<u64>,
    revision: Arc<AtomicU64>,
    identity_error: Option<String>,
    node_id: NodeId,
}

async fn run_manager(input: ManagerInput) {
    let ManagerInput {
        cfg,
        store,
        mut commands,
        local,
        mut shutdown,
    } = input;
    let permits = Arc::new(Semaphore::new(cfg.max_parallel_connects));
    let node_registry = Arc::new(RwLock::new(BTreeMap::from([(
        local.node_id,
        LOCAL_HOST_ALIAS.to_string(),
    )])));
    let mut routes = HashMap::new();
    let mut handles = Vec::new();

    let (local_tx, local_rx) = mpsc::channel(64);
    routes.insert(LOCAL_HOST_ALIAS.to_string(), local_tx);
    handles.push(tokio::spawn(
        LocalTask {
            fleet: cfg.clone(),
            store: Arc::clone(&store),
            agents: local.agents,
            backends: local.backends,
            collaboration: local.collaboration,
            client: local.client,
            commands: local_rx,
            transitions: local.transitions,
            mailbox_changes: local.mailbox_changes,
            revision: local.revision,
            identity_error: local.identity_error,
            shutdown: shutdown.resubscribe(),
        }
        .run(),
    ));

    for (alias, host) in &cfg.hosts {
        if !cfg.enabled || !host.enabled {
            continue;
        }
        let (tx, rx) = mpsc::channel(64);
        routes.insert(alias.clone(), tx);
        let task = HostTask {
            alias: alias.clone(),
            config: host.clone(),
            fleet: cfg.clone(),
            store: Arc::clone(&store),
            permits: Arc::clone(&permits),
            node_registry: Arc::clone(&node_registry),
            commands: rx,
            shutdown: shutdown.resubscribe(),
        };
        handles.push(tokio::spawn(task.run()));
    }

    loop {
        tokio::select! {
            _ = shutdown.recv() => break,
            command = commands.recv() => {
                let Some(command) = command else { break; };
                if let Some(route) = routes.get(&command.host) {
                    route_host_command(route, HostCommand::from(command));
                } else {
                    let _ = command.reply.send(Err(format!(
                        "fleet host '{}' is not configured or is disabled",
                        command.host
                    )));
                }
            }
        }
    }

    drop(routes);
    for handle in handles {
        let _ = tokio::time::timeout(Duration::from_secs(3), handle).await;
    }
}

// Never await one saturated host queue in the shared router: doing so
// blocks commands for every other host and delays shutdown handling.
fn route_host_command(route: &mpsc::Sender<HostCommand>, command: HostCommand) {
    if let Err(error) = route.try_send(command) {
        let message = match &error {
            mpsc::error::TrySendError::Full(_) => "fleet host command queue is full; retry later",
            mpsc::error::TrySendError::Closed(_) => "fleet host command handler is unavailable",
        };
        let _ = error.into_inner().reply.send(Err(message.into()));
    }
}

fn local_node_id() -> (NodeId, Option<String>) {
    let Some(path) = tend::paths::default_node_id_file() else {
        return (
            NodeId::generate(),
            Some("no data directory is available; local NodeId is ephemeral".into()),
        );
    };
    match load_or_create_node_id(&path) {
        Ok(node_id) => (node_id, None),
        Err(error) => (
            NodeId::generate(),
            Some(format!(
                "could not persist local NodeId at {}: {error}; identity is ephemeral",
                path.display()
            )),
        ),
    }
}

fn local_host(
    cfg: &FleetConfig,
    node_id: NodeId,
    daemon_generation: u64,
    remote: RemoteSnapshot,
    identity_error: Option<String>,
) -> FleetHostSnapshot {
    let hostname = local_hostname();
    let mut labels = cfg.local.labels.clone();
    labels.insert("tend.io/local".into(), "true".into());
    labels.insert("tend.io/transport".into(), "local".into());
    labels.insert("kubernetes.io/os".into(), std::env::consts::OS.into());
    labels.insert("kubernetes.io/arch".into(), std::env::consts::ARCH.into());
    if validate_label_value(&hostname).is_ok() {
        labels.insert("kubernetes.io/hostname".into(), hostname.clone());
    }
    let now = OffsetDateTime::now_utc();
    FleetHostSnapshot {
        alias: LOCAL_HOST_ALIAS.into(),
        local: true,
        ssh_target: "local://".into(),
        labels,
        annotations: cfg.local.annotations.clone(),
        mode: HostAccessMode::Control,
        state: if identity_error.is_some() {
            FleetHostState::Degraded
        } else {
            FleetHostState::Online
        },
        node_id: Some(node_id),
        hostname: Some(hostname),
        os: Some(std::env::consts::OS.into()),
        arch: Some(std::env::consts::ARCH.into()),
        tend_version: Some(env!("CARGO_PKG_VERSION").into()),
        protocol: Some(FLEET_PROTOCOL_VERSION),
        capabilities: FLEET_CAPABILITIES
            .iter()
            .map(|capability| (*capability).to_string())
            .collect(),
        daemon_generation: Some(daemon_generation),
        boot_id: Some(local_boot_id()),
        latency_ms: Some(0),
        last_seen_at: Some(remote.observed_at),
        received_at: Some(now),
        error: identity_error,
        remote: Some(remote),
        trusted_hubs: Vec::new(),
    }
}

type CommandReply = oneshot::Sender<Result<FleetCommandResult, String>>;

/// A `decision_queue` read of this host's own whole queue (external cards
/// included, the operator's). A read without or with only external cards
/// runs alone: it is never answered with, nor answers, another's queue.
fn is_local_decision_read(command: &HostCommand) -> bool {
    command.expected_node.is_none()
        && matches!(
            command.operation,
            FleetOperation::DecisionQueue { external, .. } if external.is_include()
        )
}

/// `first` and the local decision queue reads queued right behind it,
/// with the first other command, which must run after them. Every read
/// taken here arrived before any of their reads starts, so sharing one
/// read among them answers each with the queue as of after it asked.
fn take_local_decision_reads(
    first: HostCommand,
    commands: &mut mpsc::Receiver<HostCommand>,
) -> (Vec<(usize, CommandReply)>, Option<HostCommand>) {
    let mut reads = Vec::new();
    let mut next = Some(first);
    while let Some(command) = next.take() {
        if !is_local_decision_read(&command) {
            return (reads, Some(command));
        }
        let FleetOperation::DecisionQueue { limit, .. } = command.operation else {
            unreachable!("checked above");
        };
        reads.push((limit, command.reply));
        next = commands.try_recv().ok();
    }
    (reads, None)
}

/// Answer local decision queue reads that waited together with as few
/// reads of the daemon as answer each exactly: one per page, largest
/// first, and none for a page a whole queue already read answers
/// (`PendingQueue::answers_limit`). Returns how many reads it made.
async fn serve_local_decision_reads<F, Fut>(reads: Vec<(usize, CommandReply)>, mut read: F) -> usize
where
    F: FnMut(usize) -> Fut,
    Fut: std::future::Future<Output = Result<tend::decision_queue::PendingQueue, String>>,
{
    let page = |limit: usize| limit.clamp(1, tend::decision_queue::MAX_QUEUE_LIMIT);
    let mut pages: Vec<usize> = reads.iter().map(|(limit, _)| page(*limit)).collect();
    pages.sort_unstable_by(|a, b| b.cmp(a));
    pages.dedup();
    let mut answers: Vec<(usize, Result<tend::decision_queue::PendingQueue, String>)> = Vec::new();
    let mut made = 0;
    for limit in pages {
        let shared = answers.iter().find_map(|(_, answer)| match answer {
            Ok(queue) if queue.answers_limit(limit) => Some(queue.clone()),
            Ok(queue) => queue.smaller_page(limit),
            _ => None,
        });
        let answer = if let Some(queue) = shared {
            Ok(queue)
        } else {
            made += 1;
            read(limit).await
        };
        answers.push((limit, answer));
    }
    for (limit, reply) in reads {
        audit_operation(LOCAL_HOST_ALIAS, "decision_queue", 0);
        let answer = answers
            .iter()
            .find(|(page_limit, _)| *page_limit == page(limit))
            .map(|(_, answer)| answer.clone())
            .expect("every page was answered");
        let _ = reply.send(answer.map(FleetCommandResult::decision_queue));
    }
    made
}

struct LocalTask {
    fleet: FleetConfig,
    store: Arc<FleetStore>,
    agents: SharedStore,
    backends: Vec<SharedBackend>,
    /// The daemon's store, for the pane input guard and drain check every
    /// prompt delivery goes through.
    collaboration: Arc<tend::collaboration::CollaborationStore>,
    client: tend::ipc::Client,
    commands: mpsc::Receiver<HostCommand>,
    transitions: broadcast::Receiver<tend::Transition>,
    mailbox_changes: watch::Receiver<u64>,
    revision: Arc<AtomicU64>,
    identity_error: Option<String>,
    shutdown: broadcast::Receiver<()>,
}

impl LocalTask {
    async fn run(mut self) {
        let mut refresh = tokio::time::interval(Duration::from_secs(self.fleet.refresh_secs));
        refresh.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let mut mailbox_open = true;
        // Reconcile replies persisted before this local observer started.
        self.mailbox_changes.mark_changed();
        // The initial snapshot was collected before the manager was exposed.
        refresh.tick().await;
        loop {
            tokio::select! {
                _ = self.shutdown.recv() => break,
                _ = refresh.tick() => self.refresh().await,
                mailbox = self.mailbox_changes.changed(), if mailbox_open => {
                    if mailbox.is_ok() {
                        let revision = *self.mailbox_changes.borrow_and_update();
                        self.store.notify_mailbox(LOCAL_HOST_ALIAS, revision).await;
                    } else {
                        mailbox_open = false;
                    }
                }
                transition = self.transitions.recv() => {
                    match transition {
                        Ok(transition) => {
                            let revision = self.revision.fetch_add(1, Ordering::SeqCst) + 1;
                            self.store.apply_transition(LOCAL_HOST_ALIAS, revision, transition).await;
                        }
                        Err(broadcast::error::RecvError::Lagged(skipped)) => {
                            self.revision.fetch_add(skipped, Ordering::SeqCst);
                            self.refresh().await;
                        }
                        Err(broadcast::error::RecvError::Closed) => {
                            self.store.mutate_host(LOCAL_HOST_ALIAS, |host| {
                                host.state = FleetHostState::Degraded;
                                host.error = Some("local agent transition stream closed".into());
                            }).await;
                            break;
                        }
                    }
                }
                command = next_command(&mut self.commands) => {
                    let Some(command) = command else { break; };
                    if is_local_decision_read(&command) {
                        // Reads already waiting behind it share its reads;
                        // the first other command waits its turn, in order.
                        let (reads, held) = take_local_decision_reads(command, &mut self.commands);
                        let client = &self.client;
                        serve_local_decision_reads(reads, |limit| async move {
                            client
                                .decision_queue(&tend::decision_queue::operator_origin(), limit)
                                .await
                                .map_err(|error| error.to_string())
                        })
                        .await;
                        if let Some(command) = held {
                            self.run_command(command).await;
                        }
                    } else {
                        self.run_command(command).await;
                    }
                }
            }
        }
    }

    async fn run_command(&self, command: HostCommand) {
        // It may have waited behind decision queue reads.
        if command.reply.is_closed() {
            return;
        }
        if command.expected_node.is_some() {
            let _ = command
                .reply
                .send(Err("this Fleet command requires a remote relay".into()));
            return;
        }
        // A `work` child may run for its whole budget; never let
        // it stall local refreshes and transition handling.
        let Some(command) = self.spawn_work_command(command) else {
            return;
        };
        let Some(command) = spawn_worktree_inventory(command) else {
            return;
        };
        let Some(command) = spawn_worktree_change(command) else {
            return;
        };
        let Some(command) = spawn_server_inventory(command, &self.agents) else {
            return;
        };
        let result = self.execute(command.operation, command.answer_by).await;
        let _ = command.reply.send(result);
    }

    /// Run a `work_command` on this host in its own task, or hand any other
    /// command back to the caller.
    fn spawn_work_command(&self, command: HostCommand) -> Option<HostCommand> {
        let FleetOperation::WorkCommand { args, stdin } = command.operation else {
            return Some(command);
        };
        let socket = self.client.socket().to_path_buf();
        let reply = command.reply;
        tokio::spawn(async move {
            let _ = reply.send(run_local_work_command(args, stdin, &socket).await);
        });
        None
    }

    async fn refresh(&self) {
        let snapshot =
            collect_local_snapshot(&self.agents, &self.backends, Arc::clone(&self.revision)).await;
        let observed = snapshot.observed_at;
        let identity_error = self.identity_error.clone();
        let current = self.store.host_snapshot(LOCAL_HOST_ALIAS).await;
        let changed = current
            .as_ref()
            .and_then(|host| host.remote.as_ref())
            .is_none_or(|remote| remote_payload_changed(remote, &snapshot));
        let update = |host: &mut FleetHostSnapshot| {
            host.remote = Some(merge_remote_snapshot(host.remote.take(), snapshot));
            host.state = if identity_error.is_some() {
                FleetHostState::Degraded
            } else {
                FleetHostState::Online
            };
            host.last_seen_at = Some(observed);
            host.received_at = Some(OffsetDateTime::now_utc());
            host.error = identity_error;
        };
        if changed {
            self.store.mutate_host(LOCAL_HOST_ALIAS, update).await;
        } else {
            self.store
                .mutate_host_silent(LOCAL_HOST_ALIAS, update)
                .await;
        }
    }

    #[allow(clippy::too_many_lines)] // one exhaustive local Fleet operation table
    async fn execute(
        &self,
        operation: FleetOperation,
        answer_by: Instant,
    ) -> Result<FleetCommandResult, String> {
        match operation {
            FleetOperation::Connect => Ok(FleetCommandResult::accepted(
                "local host is always connected",
            )),
            FleetOperation::Disconnect => {
                Err("local host cannot be disconnected from its own tendd".into())
            }
            FleetOperation::Refresh => {
                self.refresh().await;
                let revision = self.revision.load(Ordering::SeqCst);
                Ok(FleetCommandResult::accepted(format!(
                    "refreshed local revision {revision}"
                )))
            }
            FleetOperation::Capture { pane, device } => {
                if self.fleet.capture_policy == FleetCapturePolicy::Never {
                    return Err("fleet capture policy is 'never'".into());
                }
                audit_operation(LOCAL_HOST_ALIAS, "capture", 0);
                if device {
                    // The daemon captures the pane itself and redacts it; a
                    // device gets the text only, never the raw bytes.
                    return self
                        .client
                        .device_capture(&pane)
                        .await
                        .map(FleetCommandResult::capture)
                        .map_err(|error| error.to_string());
                }
                local_capture(&self.backends, pane).await
            }
            FleetOperation::CaptureWindow { window } => {
                if self.fleet.capture_policy == FleetCapturePolicy::Never {
                    return Err("fleet capture policy is 'never'".into());
                }
                audit_operation(LOCAL_HOST_ALIAS, "capture_window", 0);
                local_capture_window(&self.backends, window).await
            }
            FleetOperation::SendPrompt {
                pane,
                text,
                submit,
                origin,
                force,
            } => {
                if text.len() > FLEET_MAX_FRAME_BYTES {
                    return Err(format!(
                        "local prompt exceeds {FLEET_MAX_FRAME_BYTES} bytes"
                    ));
                }
                audit_operation(LOCAL_HOST_ALIAS, "send_prompt", text.len());
                local_send_prompt(
                    &self.backends,
                    &self.agents,
                    &self.collaboration,
                    pane,
                    text,
                    submit,
                    origin,
                    force,
                    answer_by,
                )
                .await
            }
            FleetOperation::SendKeys { pane, keys } => {
                if keys.is_empty() || keys.len() > tend::fleet::FLEET_MAX_KEYS {
                    return Err(format!(
                        "send_keys takes 1 to {} keys",
                        tend::fleet::FLEET_MAX_KEYS
                    ));
                }
                audit_operation(LOCAL_HOST_ALIAS, "send_keys", keys.len());
                local_send_keys(&self.backends, pane, keys).await
            }
            FleetOperation::DecisionQueue { limit, external } => {
                audit_operation(LOCAL_HOST_ALIAS, "decision_queue", 0);
                self.client
                    .decision_queue_filtered(
                        &tend::decision_queue::operator_origin(),
                        limit,
                        external,
                    )
                    .await
                    .map(FleetCommandResult::decision_queue)
                    .map_err(|error| error.to_string())
            }
            FleetOperation::DecisionHistory {
                limit,
                include_closures,
                hide_external,
            } => {
                audit_operation(LOCAL_HOST_ALIAS, "decision_history", 0);
                self.client
                    .decision_history_filtered(
                        &tend::decision_queue::operator_origin(),
                        limit,
                        include_closures,
                        hide_external,
                    )
                    .await
                    .map(FleetCommandResult::decision_history)
                    .map_err(|error| error.to_string())
            }
            FleetOperation::ReviewEvidenceDiff { review_id } => {
                audit_operation(LOCAL_HOST_ALIAS, "review_evidence_diff", 0);
                self.client
                    .review_evidence_diff(&review_id)
                    .await
                    .map(FleetCommandResult::review_evidence_diff)
                    .map_err(|error| error.to_string())
            }
            FleetOperation::ReviewSubmissionCheck { check, device } => self
                .client
                .review_submission_check(&check, device)
                .await
                .map(FleetCommandResult::review_submission_check)
                .map_err(|error| error.to_string()),
            FleetOperation::StartRecovery { .. } => {
                Err("start recovery needs a remote owner".into())
            }
            FleetOperation::TaskFinish { request, target } => {
                audit_operation(LOCAL_HOST_ALIAS, "task_finish", 0);
                self.client
                    .task_finish(&request, Some(&target))
                    .await
                    .map(FleetCommandResult::task_finish)
                    .map_err(|error| error.to_string())
            }
            FleetOperation::ReviewDispose { dispose } => {
                audit_operation(LOCAL_HOST_ALIAS, "review_dispose", 0);
                self.client
                    .review_dispose_exactly(&dispose)
                    .await
                    .map(FleetCommandResult::review_dispose)
                    .map_err(|error| error.to_string())
            }
            FleetOperation::DecisionKeep { keep } => {
                audit_operation(LOCAL_HOST_ALIAS, "decision_keep", 0);
                self.client
                    .decision_keep_from_fleet(&keep)
                    .await
                    .map(FleetCommandResult::decision_keep)
                    .map_err(|error| error.to_string())
            }
            FleetOperation::DecisionSeen { seen } => {
                audit_operation(LOCAL_HOST_ALIAS, "decision_seen", 0);
                self.client
                    .decision_seen_from_fleet(&seen)
                    .await
                    .map(FleetCommandResult::decision_seen)
                    .map_err(|error| error.to_string())
            }
            FleetOperation::DecisionOutside { action } => {
                audit_operation(LOCAL_HOST_ALIAS, "decision_outside", 0);
                self.client
                    .decision_outside(&action)
                    .await
                    .map(|()| FleetCommandResult::accepted("waiting status recorded"))
                    .map_err(|error| error.to_string())
            }
            FleetOperation::DecisionOlder { action } => {
                audit_operation(LOCAL_HOST_ALIAS, "decision_older", action.items.len());
                self.client
                    .decision_older(&action)
                    .await
                    .map(FleetCommandResult::decision_older)
                    .map_err(|error| error.to_string())
            }
            FleetOperation::DecisionCloseUnanswerable { close } => {
                audit_operation(
                    LOCAL_HOST_ALIAS,
                    "decision_close_unanswerable",
                    close.items.len(),
                );
                self.client
                    .decision_close_unanswerable_from_fleet(&close)
                    .await
                    .map(FleetCommandResult::decision_close_unanswerable)
                    .map_err(|error| error.to_string())
            }
            // Runs in its own task; see `spawn_worktree_inventory`.
            FleetOperation::WorktreeInventory
            | FleetOperation::WorktreeChange { .. }
            | FleetOperation::ServerInventory => {
                Err("worktree operations run in their own task".into())
            }
            FleetOperation::CollaborationSend {
                pane,
                request,
                session,
            } => {
                exact_local_backend(&self.backends, &pane).await?;
                audit_operation(LOCAL_HOST_ALIAS, "collaboration_send", request.body.len());
                let origin = fleet_collaboration_origin(&pane, true);
                let target = collaboration_send_target(&pane, session.as_deref());
                match self
                    .client
                    .collaboration_send_or_refusal(&origin, &target, &request)
                    .await
                {
                    Ok(Ok(request)) => Ok(FleetCommandResult::collaboration_request(request)),
                    Ok(Err((refusal, message))) => {
                        Err(refusal.fleet_error(&refusal.fleet_message(&message)))
                    }
                    Err(error) => Err(error.to_string()),
                }
            }
            FleetOperation::CollaborationFollowupAttested {
                pane,
                input,
                attestation,
            } => {
                exact_local_backend(&self.backends, &pane).await?;
                audit_operation(
                    LOCAL_HOST_ALIAS,
                    "collaboration_followup_attested",
                    input.text.len(),
                );
                let origin = fleet_collaboration_origin(&pane, true);
                match self
                    .client
                    .collaboration_followup_attested_or_refusal(&origin, &input, &attestation)
                    .await
                {
                    Ok(Ok(request)) => Ok(FleetCommandResult::collaboration_request(request)),
                    Ok(Err((refusal, message))) => {
                        Err(refusal.fleet_error(&refusal.fleet_message(&message)))
                    }
                    Err(error) => Err(error.to_string()),
                }
            }
            FleetOperation::DecisionApprovalAttested { input, attestation } => {
                audit_operation(
                    LOCAL_HOST_ALIAS,
                    "decision_approval_attested",
                    input.note.len(),
                );
                self.client
                    .collaboration_approval_attested(
                        &tend::decision_queue::operator_origin(),
                        &input,
                        &attestation,
                    )
                    .await
                    .map(FleetCommandResult::collaboration_request)
                    .map_err(|error| error.to_string())
            }
            FleetOperation::PersonCleanupAttested {
                action,
                attestation,
            } => {
                audit_operation(LOCAL_HOST_ALIAS, "person_cleanup_attested", action.len());
                let origin = tend::decision_queue::operator_origin();
                self.client
                    .person_cleanup_attested(&origin, &action, &attestation)
                    .await
                    .map(FleetCommandResult::person_cleanup)
                    .map_err(|error| error.to_string())
            }
            FleetOperation::CollaborationMailbox {
                pane,
                operator_only,
                if_unchanged,
            } => {
                if !operator_only {
                    exact_local_backend(&self.backends, &pane).await?;
                }
                audit_operation(LOCAL_HOST_ALIAS, "collaboration_mailbox", 0);
                self.client
                    .collaboration_mailbox_snapshot(
                        &fleet_collaboration_origin(&pane, true),
                        operator_only,
                        if_unchanged.as_deref(),
                    )
                    .await
                    .map(FleetCommandResult::collaboration_snapshot)
                    .map_err(|error| error.to_string())
            }
            FleetOperation::CollaborationGet {
                pane,
                request_id,
                peek,
                ..
            } => {
                audit_operation(LOCAL_HOST_ALIAS, "collaboration_get", 0);
                let origin = fleet_collaboration_origin(&pane, true);
                if peek {
                    self.client.collaboration_peek(&origin, &request_id).await
                } else {
                    self.client.collaboration_get(&origin, &request_id).await
                }
                .map(FleetCommandResult::collaboration_request)
                .map_err(|error| error.to_string())
            }
            FleetOperation::CollaborationClaim { pane } => {
                exact_local_backend(&self.backends, &pane).await?;
                audit_operation(LOCAL_HOST_ALIAS, "collaboration_claim", 0);
                self.client
                    .collaboration_claim_recent_mailbox(&fleet_collaboration_origin(&pane, false))
                    .await
                    .map(|incoming| FleetCommandResult::collaboration_mailbox(incoming, Vec::new()))
                    .map_err(|error| error.to_string())
            }
            FleetOperation::CollaborationUpdate {
                pane,
                request_id,
                body,
            } => {
                audit_operation(LOCAL_HOST_ALIAS, "collaboration_update", body.len());
                self.client
                    .collaboration_update(
                        &fleet_collaboration_origin(&pane, true),
                        &request_id,
                        &body,
                    )
                    .await
                    .map(FleetCommandResult::collaboration_request)
                    .map_err(|error| error.to_string())
            }
            FleetOperation::CollaborationCancel { .. } => {
                Err("cancel a request on this host with `tend msg cancel`, not over Fleet".into())
            }
            FleetOperation::CollaborationReply {
                pane,
                request_id,
                status,
                body,
                report,
                device,
            } => {
                audit_operation(LOCAL_HOST_ALIAS, "collaboration_reply", body.len());
                let request = self
                    .client
                    .collaboration_get(&fleet_collaboration_origin(&pane, true), &request_id)
                    .await
                    .map_err(|error| error.to_string())?;
                if !request.to.console {
                    exact_local_backend(&self.backends, &pane).await?;
                }
                self.client
                    .collaboration_reply_report_view_as(
                        &fleet_collaboration_origin(&pane, request.to.console),
                        &request_id,
                        status,
                        &body,
                        &[],
                        report.as_ref(),
                        tend::collaboration::CollaborationReadView::Full,
                        device,
                    )
                    .await
                    .map(FleetCommandResult::collaboration_request)
                    .map_err(|error| error.to_string())
            }
            FleetOperation::DecisionAnswer {
                request_id,
                status,
                body,
                generation,
                submission,
                device,
            } => {
                audit_operation(LOCAL_HOST_ALIAS, "decision_answer", body.len());
                self.client
                    .collaboration_reply_as_operator(
                        &tend::decision_queue::operator_origin(),
                        &request_id,
                        status,
                        &body,
                        generation,
                        &submission,
                        device,
                    )
                    .await
                    .map(FleetCommandResult::collaboration_request)
                    .map_err(|error| error.to_string())
            }
            FleetOperation::WorkCommand { .. } => {
                Err("work commands run in their own task; see spawn_work_command".into())
            }
        }
    }
}

/// Run an allowlisted `tend work …` argv next to this daemon: in-process
/// for `work up` and `agent start` (`relay_in_process`), else with the
/// sibling `tend` binary, pinned to the daemon's own socket.
async fn run_local_work_command(
    args: Vec<String>,
    stdin: Option<String>,
    socket: &Path,
) -> Result<FleetCommandResult, String> {
    work_control::validate_work_command(&args, stdin.as_deref(), WorkCommandSurface::Relay)
        .map_err(|error| error.to_string())?;
    audit_operation(
        LOCAL_HOST_ALIAS,
        "work_command",
        stdin.as_ref().map_or(0, String::len),
    );
    if let Some(output) = crate::relay_in_process::run(&args, stdin.as_deref(), socket).await {
        return Ok(FleetCommandResult::command(output));
    }
    let limits = WorkCommandLimits::for_args(&args);
    work_control::execute_work_command(
        &work_control::resolve_tend_binary(),
        &args,
        stdin.as_deref(),
        Some(socket),
        limits,
    )
    .await
    .map(FleetCommandResult::command)
    .map_err(|error| error.to_string())
}

/// One worktree scan at a time on this host.
static WORKTREE_SCAN: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(1);

/// Runs the local worktree inventory in its own task, so a slow disk never
/// stalls refreshes, transitions or other commands, or hands any other
/// command back. A second request while one runs is refused.
fn spawn_worktree_inventory(command: HostCommand) -> Option<HostCommand> {
    if !matches!(command.operation, FleetOperation::WorktreeInventory) {
        return Some(command);
    }
    let reply = command.reply;
    let Ok(permit) = WORKTREE_SCAN.try_acquire() else {
        let _ = reply.send(Err(
            "a worktree check is already running on this host".into()
        ));
        return None;
    };
    audit_operation(LOCAL_HOST_ALIAS, "worktree_inventory", 0);
    tokio::spawn(async move {
        let result = tokio::task::spawn_blocking(|| {
            tend::worktree_inventory::inventory(
                false,
                Some(tend::worktree_inventory::FLEET_MAX_ROWS),
            )
        })
        .await
        .map(FleetCommandResult::worktrees)
        .map_err(|error| format!("worktree inventory failed: {error}"));
        drop(permit);
        let _ = reply.send(result);
    });
    None
}

/// Applies a worktree change on this host in its own task. The change takes
/// the host-wide lock itself (see `tend::worktree_change`), shared with the
/// CLI and relays, so nothing here serializes it further.
fn spawn_worktree_change(command: HostCommand) -> Option<HostCommand> {
    let FleetOperation::WorktreeChange { change } = command.operation else {
        return Some(command);
    };
    let reply = command.reply;
    audit_operation(LOCAL_HOST_ALIAS, "worktree_change", change.items.len());
    tokio::spawn(async move {
        let result = tokio::task::spawn_blocking(move || tend::worktree_change::change(&change))
            .await
            .map_err(|error| format!("worktree change failed: {error}"))
            .and_then(|result| result.map(FleetCommandResult::worktree_changes));
        let _ = reply.send(result);
    });
    None
}

static SERVER_SCAN: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(1);

/// Lists this host's listeners associated with tend in its own task, with
/// the agents the daemon tracks; one scan at a time.
fn spawn_server_inventory(command: HostCommand, agents: &SharedStore) -> Option<HostCommand> {
    if !matches!(command.operation, FleetOperation::ServerInventory) {
        return Some(command);
    }
    let reply = command.reply;
    let Ok(permit) = SERVER_SCAN.try_acquire() else {
        let _ = reply.send(Err("a server check is already running on this host".into()));
        return None;
    };
    audit_operation(LOCAL_HOST_ALIAS, "server_inventory", 0);
    let agents = agents.clone();
    tokio::spawn(async move {
        let snapshot = agents.snapshot().await;
        let result = tokio::task::spawn_blocking(move || {
            tend::listener_inventory::inventory(
                &Ok(snapshot),
                Some(tend::worktree_inventory::FLEET_MAX_ROWS),
            )
        })
        .await
        .map(FleetCommandResult::servers)
        .map_err(|error| format!("server inventory failed: {error}"));
        drop(permit);
        let _ = reply.send(result);
    });
    None
}

/// The decision queue and history go only to a relay that says it answers
/// them.
fn decision_queue_refusal(
    alias: &str,
    hello: &RelayHello,
    operation: &FleetOperation,
) -> Option<String> {
    let (capability, what) = match operation {
        FleetOperation::TaskFinish { .. } => (tend::task_control::FINISH_CAPABILITY, "task finish"),
        FleetOperation::ReviewSubmissionCheck { .. } => (
            tend::decision::SUBMISSION_CHECK_CAPABILITY,
            "submission receipt",
        ),
        FleetOperation::StartRecovery { .. } => (
            tend::collaboration::start_failed::START_RECOVERY_CAPABILITY,
            "start recovery",
        ),
        // The operator's ordinary read needs a relay (and daemon) that
        // knows it; an older one would refuse or misread it.
        FleetOperation::DecisionQueue {
            external: tend::collaboration::ExternalCards::Ordinary,
            ..
        } => (
            tend::fleet::FLEET_DECISION_ORDINARY_CAPABILITY,
            "queue of ordinary cards",
        ),
        // A filtered read needs a relay that applies the filter; an older
        // one would answer the whole queue, which is not what was asked for.
        FleetOperation::DecisionQueue { external, .. } if !external.is_include() => (
            tend::fleet::FLEET_DECISION_EXTERNAL_FILTER_CAPABILITY,
            "queue without external cards",
        ),
        FleetOperation::DecisionHistory {
            hide_external: true,
            ..
        } => (
            tend::fleet::FLEET_DECISION_EXTERNAL_FILTER_CAPABILITY,
            "history without external cards",
        ),
        FleetOperation::DecisionQueue { .. } => (FLEET_DECISION_QUEUE_CAPABILITY, "queue"),
        FleetOperation::ReviewEvidenceDiff { .. } => {
            (tend::review_evidence::CAPABILITY, "review evidence diff")
        }
        // Asking for tend's own closures needs a relay that passes the
        // flag on; an older one would answer the plain history, which is
        // not what was asked for.
        FleetOperation::DecisionHistory {
            include_closures: true,
            ..
        } => (
            tend::fleet::FLEET_DECISION_HISTORY_CLOSURES_CAPABILITY,
            "history with tend's closures",
        ),
        FleetOperation::DecisionHistory { .. } => (FLEET_DECISION_HISTORY_CAPABILITY, "history"),
        _ => return None,
    };
    if hello.capabilities.iter().any(|c| c == capability) {
        return None;
    }
    Some(format!(
        "host '{alias}' cannot send its decision {what}; upgrade tend on that host"
    ))
}

/// A paired device's decision goes only to a relay that advertises
/// [`tend::fleet::FLEET_DEVICE_DECISIONS_CAPABILITY`] now, at dispatch, so
/// a relay that reconnected older since the controller last looked never
/// gets one. The refusal starts with
/// [`tend::fleet::DEVICE_DECISION_REFUSED`], which a controller answers as
/// for an unknown id.
fn device_decision_refusal(
    alias: &str,
    hello: &RelayHello,
    operation: &FleetOperation,
) -> Option<String> {
    let device = match operation {
        FleetOperation::DecisionSeen { seen } => seen.device,
        FleetOperation::DecisionKeep { keep } => keep.device,
        FleetOperation::DecisionCloseUnanswerable { close } => close.device,
        FleetOperation::DecisionAnswer { device, .. }
        | FleetOperation::CollaborationReply { device, .. } => *device,
        // A device's read, and any non-acknowledging read: an older relay
        // would mark a reply read.
        FleetOperation::CollaborationGet { peek, device, .. } => *peek || *device,
        _ => false,
    };
    if !device
        || hello
            .capabilities
            .iter()
            .any(|c| c == tend::fleet::FLEET_DEVICE_DECISIONS_CAPABILITY)
    {
        return None;
    }
    Some(format!(
        "{}: host '{alias}' does not take a paired device's decisions",
        tend::fleet::DEVICE_DECISION_REFUSED
    ))
}

/// A paired device's exact review receipt check goes only to a relay that
/// leaves external cards out of its decision reads at the source, as every
/// other device read of that host: the controller's snapshot can be older
/// than the relay connected now. Refused like a device's decision on an older
/// host, which the device reads as not known.
fn device_filter_refusal(
    alias: &str,
    hello: &RelayHello,
    operation: &FleetOperation,
) -> Option<String> {
    let device = match operation {
        FleetOperation::ReviewSubmissionCheck { device, .. }
        | FleetOperation::Capture { device, .. }
        | FleetOperation::CollaborationGet { device, .. } => *device,
        FleetOperation::DecisionQueue { external, .. } => {
            *external == tend::collaboration::ExternalCards::Hide
        }
        FleetOperation::DecisionHistory { hide_external, .. } => *hide_external,
        FleetOperation::DecisionOlder { action } => {
            action.surface == tend::collaboration_audit::DEVICE_SURFACE
        }
        _ => false,
    };
    if !device {
        return None;
    }
    let has = |capability: &str| hello.capabilities.iter().any(|c| c == capability);
    if has(tend::fleet::FLEET_DECISION_EXTERNAL_FILTER_CAPABILITY)
        && has(tend::fleet::FLEET_DECISION_QUEUE_CAPABILITY)
        && has(tend::fleet::FLEET_DEVICE_REDACTION_CAPABILITY)
    {
        return None;
    }
    Some(format!(
        "{}: host '{alias}' does not leave external cards out for a paired device",
        tend::fleet::DEVICE_DECISION_REFUSED
    ))
}

/// A keyed decision (`decision_submission_v1`) goes only to a relay that
/// checks and records it in its host's own transaction: an older one would
/// drop the key and generation, or refuse the unknown fields.
fn decision_submission_refusal(
    alias: &str,
    hello: &RelayHello,
    operation: &FleetOperation,
) -> Option<String> {
    let keyed = match operation {
        FleetOperation::DecisionAnswer { .. } => true,
        FleetOperation::ReviewDispose { dispose } => {
            dispose.submission.is_some() || dispose.generation.is_some()
        }
        _ => false,
    };
    if !keyed
        || hello
            .capabilities
            .iter()
            .any(|c| c == tend::fleet::FLEET_DECISION_SUBMISSION_CAPABILITY)
    {
        return None;
    }
    Some(format!(
        "host '{alias}' cannot check a decision's submission; upgrade tend on that host"
    ))
}

/// A review decision goes only to a relay that applies it exactly: an older
/// relay has no such request and would answer with an error, never with a
/// decision taken another way.
fn review_dispose_refusal(
    alias: &str,
    hello: &RelayHello,
    operation: &FleetOperation,
) -> Option<String> {
    if !matches!(operation, FleetOperation::ReviewDispose { .. }) {
        return None;
    }
    if hello
        .capabilities
        .iter()
        .any(|capability| capability == FLEET_REVIEW_DISPOSE_CAPABILITY)
    {
        return None;
    }
    Some(format!(
        "host '{alias}' cannot decide review items over Fleet; upgrade tend on that host"
    ))
}

/// A sender's cancel goes only to a relay whose daemon checks who sent the
/// request: an older one has no such request and would never answer it.
fn sender_cancel_refusal(
    alias: &str,
    hello: &RelayHello,
    operation: &FleetOperation,
) -> Option<String> {
    if !matches!(operation, FleetOperation::CollaborationCancel { .. })
        || hello
            .capabilities
            .iter()
            .any(|c| c == tend::fleet::FLEET_SENDER_CANCEL_CAPABILITY)
    {
        return None;
    }
    Some(format!(
        "host '{alias}' cannot cancel a request for its sender on another host; upgrade tend and restart tendd there. Nothing was cancelled"
    ))
}

/// Keep and Close all go only to a relay that applies them on its host.
/// Close all also needs that host's `[review] close_unanswerable` on, which
/// its relay reports as a capability of its own: a host with it off still
/// takes Keep, and is refused Close all with that reason, not an upgrade.
fn unanswerable_refusal(
    alias: &str,
    hello: &RelayHello,
    operation: &FleetOperation,
) -> Option<String> {
    let has = |capability: &str| hello.capabilities.iter().any(|c| c == capability);
    match operation {
        FleetOperation::DecisionOutside { .. } if !has(tend::collaboration::outside::CAPABILITY) => Some(format!("host '{alias}' does not support waiting outside Tend")),
        FleetOperation::DecisionOutside { action } => action.verify_node(Some(hello.node_id.as_str())).err().map(str::to_owned),
        FleetOperation::DecisionOlder { .. } if !has(tend::fleet::FLEET_DECISION_OLDER_CAPABILITY) => {
            Some(format!("host '{alias}' cannot use Bulk Older over Fleet; upgrade tend on that host"))
        }
        FleetOperation::DecisionOlder { action } => action
            .verify_fleet_node(Some(hello.node_id.as_str()))
            .err()
            .map(str::to_owned),
        FleetOperation::DecisionKeep { .. } | FleetOperation::DecisionCloseUnanswerable { .. }
            if !has(FLEET_DECISION_UNANSWERABLE_CAPABILITY) =>
        {
            Some(format!(
                "host '{alias}' cannot keep or close unanswerable questions over Fleet; upgrade tend on that host"
            ))
        }
        FleetOperation::DecisionSeen { .. }
            if !has(tend::fleet::FLEET_DECISION_SEEN_CAPABILITY) =>
        {
            Some(format!(
                "host '{alias}' cannot record Seen over Fleet (an older tend, or a Windows host); mark it seen on that host's own dashboard"
            ))
        }
        FleetOperation::DecisionCloseUnanswerable { .. }
            if !has(FLEET_CLOSE_UNANSWERABLE_CAPABILITY) =>
        {
            Some(format!(
                "Close all is turned off on host '{alias}' ([review] close_unanswerable)"
            ))
        }
        _ => None,
    }
}

/// The server inventory goes only to a relay that says it answers it.
fn server_inventory_refusal(
    alias: &str,
    hello: &RelayHello,
    operation: &FleetOperation,
) -> Option<String> {
    if !matches!(operation, FleetOperation::ServerInventory) {
        return None;
    }
    if hello
        .capabilities
        .iter()
        .any(|capability| capability == FLEET_SERVER_INVENTORY_CAPABILITY)
    {
        return None;
    }
    Some(format!(
        "host '{alias}' cannot list its servers; upgrade tend on that host"
    ))
}

/// How long the controller waits for a relay's answer to `operation`:
/// the configured command timeout, or longer for the worktree operations,
/// which bound themselves and must not be cut off before they answer.
fn relay_timeout(configured: Duration, operation: &FleetOperation) -> Duration {
    let slack = Duration::from_secs(10);
    match operation {
        FleetOperation::WorktreeInventory | FleetOperation::ServerInventory => {
            configured.max(tend::worktree_inventory::SCAN_BUDGET + slack)
        }
        FleetOperation::TaskFinish { .. } => {
            configured.max(tend::task_control::FINISH_LIMITS.timeout + slack)
        }
        FleetOperation::WorktreeChange { .. } => {
            configured.max(tend::worktree_change::CHANGE_BUDGET + slack)
        }
        _ => configured,
    }
}

/// A worktree change goes only to a relay that says it applies it.
fn worktree_change_refusal(
    alias: &str,
    hello: &RelayHello,
    operation: &FleetOperation,
) -> Option<String> {
    if !matches!(operation, FleetOperation::WorktreeChange { .. }) {
        return None;
    }
    if hello
        .capabilities
        .iter()
        .any(|capability| capability == FLEET_WORKTREE_CHANGE_CAPABILITY)
    {
        return None;
    }
    Some(format!(
        "host '{alias}' cannot change its worktrees; upgrade tend on that host"
    ))
}

/// The worktree inventory goes only to a relay that says it answers it; an
/// older one would drop the request and leave the caller waiting.
fn worktree_inventory_refusal(
    alias: &str,
    hello: &RelayHello,
    operation: &FleetOperation,
) -> Option<String> {
    if !matches!(operation, FleetOperation::WorktreeInventory) {
        return None;
    }
    if hello
        .capabilities
        .iter()
        .any(|capability| capability == FLEET_WORKTREE_INVENTORY_CAPABILITY)
    {
        return None;
    }
    Some(format!(
        "host '{alias}' cannot list its worktrees; upgrade tend on that host"
    ))
}

/// Navigation keys reach only a relay that says it takes them; an older one
/// would drop the request and leave the caller waiting.
fn send_keys_refusal(
    alias: &str,
    hello: &RelayHello,
    operation: &FleetOperation,
) -> Option<String> {
    if !matches!(operation, FleetOperation::SendKeys { .. }) {
        return None;
    }
    if matches!(operation, FleetOperation::SendKeys { keys, .. } if keys.contains(&tend::fleet::FleetKey::Space))
        && !hello
            .capabilities
            .iter()
            .any(|capability| capability == tend::fleet::FLEET_MULTISELECT_CAPABILITY)
    {
        return Some(format!(
            "host '{alias}' cannot answer multi-select choices; upgrade tend on that host"
        ));
    }
    if hello
        .capabilities
        .iter()
        .any(|capability| capability == FLEET_SEND_KEYS_CAPABILITY)
    {
        return None;
    }
    Some(format!(
        "host '{alias}' cannot take navigation keys; upgrade tend on that host"
    ))
}

fn relay_supports_work_command(capabilities: &[String]) -> bool {
    capabilities
        .iter()
        .any(|capability| capability == FLEET_WORK_COMMAND_CAPABILITY)
}

/// Ignore observation timestamps/revision churn when deciding whether a
/// periodic authoritative scan needs to invalidate native clients.
fn remote_payload_changed(left: &RemoteSnapshot, right: &RemoteSnapshot) -> bool {
    // Who owns which Work (Runs, accepted tasks) is part of the payload: a
    // scan that changes only that still has to reach clients.
    let left = serde_json::to_vec(&(
        &left.agents,
        &left.panes,
        &left.sessions,
        &left.backends,
        &left.pipeline_runs,
        &left.owned_tasks,
        &left.projects,
    ));
    let right = serde_json::to_vec(&(
        &right.agents,
        &right.panes,
        &right.sessions,
        &right.backends,
        &right.pipeline_runs,
        &right.owned_tasks,
        &right.projects,
    ));
    match (left, right) {
        (Ok(left), Ok(right)) => left != right,
        _ => true,
    }
}

/// Who a Fleet collaboration send addresses: the exact agent session when
/// the caller pinned one, else whoever holds the pane.
fn collaboration_send_target(pane: &PaneKey, session: Option<&str>) -> String {
    match session {
        Some(session) => format!("session:{session}"),
        None => format!("pane:{}", pane.pane_id),
    }
}

fn fleet_collaboration_origin(pane: &PaneKey, console: bool) -> CollaborationOrigin {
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

async fn collect_local_snapshot(
    agents: &SharedStore,
    backends: &[SharedBackend],
    revision: Arc<AtomicU64>,
) -> RemoteSnapshot {
    // Pin before scans so transitions received while a backend is enumerating
    // have a newer revision and are overlaid by `merge_remote_snapshot`.
    let snapshot_revision = revision.load(Ordering::SeqCst);
    let pane_tasks = backends
        .iter()
        .map(|backend| {
            let backend = backend.clone();
            tokio::task::spawn_blocking(move || backend.list_panes())
        })
        .collect::<Vec<_>>();
    let session_tasks = backends
        .iter()
        .map(|backend| {
            let kind = backend.kind();
            tokio::task::spawn_blocking(move || local_sessions_for_backend(kind))
        })
        .collect::<Vec<_>>();
    let agents = agents.snapshot().await;
    let mut panes = Vec::new();
    for task in pane_tasks {
        match task.await {
            Ok(observed) => panes.extend(observed),
            Err(error) => tracing::warn!(%error, "local Fleet pane scan panicked"),
        }
    }
    let mut sessions = Vec::new();
    for task in session_tasks {
        match task.await {
            Ok(observed) => sessions.extend(observed),
            Err(error) => tracing::warn!(%error, "local Fleet session scan panicked"),
        }
    }
    RemoteSnapshot {
        revision: snapshot_revision,
        observed_at: OffsetDateTime::now_utc(),
        agents,
        panes,
        sessions,
        backends: local_backend_info(backends),
        pipeline_runs: Vec::new(),
        owned_tasks: Vec::new(),
        projects: tend::home_board::ProjectObservation::default(),
    }
}

fn local_sessions_for_backend(kind: HostKind) -> Vec<SessionInfo> {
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

fn local_backend_info(backends: &[SharedBackend]) -> Vec<tend::fleet::FleetBackendInfo> {
    backends
        .iter()
        .map(|backend| tend::fleet::FleetBackendInfo::new(backend.kind(), backend.caps()))
        .collect()
}

/// Looks once. Something that acts must not go ahead later than its caller
/// expects; see [`exact_local_backend_patiently`].
async fn exact_local_backend(
    backends: &[SharedBackend],
    key: &PaneKey,
) -> Result<SharedBackend, String> {
    find_local_backend(backends, key, false).await
}

/// Looks again when the server did not answer, for an operation that only
/// reads, or that checks its caller's deadline before it acts.
async fn exact_local_backend_patiently(
    backends: &[SharedBackend],
    key: &PaneKey,
) -> Result<SharedBackend, String> {
    find_local_backend(backends, key, true).await
}

async fn find_local_backend(
    backends: &[SharedBackend],
    key: &PaneKey,
    patiently: bool,
) -> Result<SharedBackend, String> {
    let backend = backends
        .iter()
        .find(|backend| backend.kind() == key.window.session.endpoint.host)
        .cloned()
        .ok_or_else(|| {
            format!(
                "{} backend is unavailable",
                key.window.session.endpoint.host
            )
        })?;
    let (scanner, wanted) = (backend.clone(), key.clone());
    let found = tokio::task::spawn_blocking(move || {
        let (pane_id, socket) = (&wanted.pane_id, &wanted.window.session.endpoint.socket);
        let is_it =
            |pane: &tend::tmux::PaneInfo| PaneKey::from_pane(scanner.kind(), pane) == wanted;
        if patiently {
            look_again(&scanner, pane_id, socket, is_it)
        } else {
            look(&scanner, pane_id, socket, is_it)
        }
    })
    .await
    .map_err(|error| format!("local pane scan panicked: {error}"))?;
    match found {
        PaneLookup::Present => Ok(backend),
        PaneLookup::Gone => Err("exact local pane target is stale or no longer exists".into()),
        PaneLookup::Unread => Err(unread_message(&format!("pane {}", key.pane_id))),
    }
}

async fn local_capture(
    backends: &[SharedBackend],
    pane: PaneKey,
) -> Result<FleetCommandResult, String> {
    let backend = exact_local_backend_patiently(backends, &pane).await?;
    if !backend.caps().capture_pane {
        return Err(format!(
            "{} backend does not support pane capture",
            backend.kind()
        ));
    }
    let socket = pane.window.session.endpoint.socket;
    let pane_id = pane.pane_id;
    let capture =
        tokio::task::spawn_blocking(move || backend.capture_pane_on(Some(&socket), &pane_id))
            .await
            .map_err(|error| format!("local capture task panicked: {error}"))?;
    Ok(FleetCommandResult::capture_with_raw(capture))
}

async fn local_capture_window(
    backends: &[SharedBackend],
    window: WindowKey,
) -> Result<FleetCommandResult, String> {
    if window.session.endpoint.host != HostKind::Tmux {
        return Err("window geometry is currently available only for tmux backends".into());
    }
    let backend = backends
        .iter()
        .find(|backend| backend.kind() == HostKind::Tmux)
        .cloned()
        .ok_or_else(|| "tmux backend is unavailable".to_string())?;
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
    .map_err(|error| format!("local window verification panicked: {error}"))?;
    match found {
        PaneLookup::Present => {}
        PaneLookup::Gone => {
            return Err("exact local window target is stale or no longer exists".into())
        }
        PaneLookup::Unread => return Err(unread_message("the window")),
    }
    let capture = tokio::task::spawn_blocking(move || {
        let socket = window.session.endpoint.socket.clone();
        let (geometries, zoomed) =
            tend::tmux::layout::window_panes_on(Some(&socket), &window.window_id);
        let visible = geometries
            .into_iter()
            .filter(|geometry| !zoomed || geometry.active)
            .collect::<Vec<_>>();
        let mut panes = Vec::with_capacity(visible.len());
        for batch in visible.chunks(8) {
            panes.extend(std::thread::scope(|scope| {
                batch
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
                    .collect::<Vec<_>>()
                    .into_iter()
                    .filter_map(|handle| handle.join().ok())
                    .collect::<Vec<_>>()
            }));
        }
        FleetWindowCapture {
            window,
            panes,
            zoomed,
            observed_at: OffsetDateTime::now_utc(),
        }
    })
    .await
    .map_err(|error| format!("local window capture panicked: {error}"))?;
    let result = FleetCommandResult::window_capture(capture);
    let encoded = serde_json::to_vec(&result)
        .map_err(|error| format!("encoding local window capture: {error}"))?;
    if encoded.len() > FLEET_MAX_FRAME_BYTES {
        return Err(format!(
            "local window capture exceeds {FLEET_MAX_FRAME_BYTES} bytes"
        ));
    }
    Ok(result)
}

#[allow(clippy::too_many_arguments)] // the FleetOperation::SendPrompt fields, unpacked
async fn local_send_prompt(
    backends: &[SharedBackend],
    store: &SharedStore,
    collaboration: &tend::collaboration::CollaborationStore,
    pane: PaneKey,
    text: String,
    submit: bool,
    origin: Option<tend::PromptOrigin>,
    force: Option<bool>,
    answer_by: Instant,
) -> Result<FleetCommandResult, String> {
    /// Typing and submitting take a few tmux calls of up to a second each.
    const TYPING: Duration = Duration::from_secs(5);
    let type_by = answer_by.checked_sub(TYPING).unwrap_or(answer_by);
    let backend = exact_local_backend_patiently(backends, &pane).await?;
    if !backend.caps().send_text {
        return Err(format!(
            "{} backend does not support text injection",
            backend.kind()
        ));
    }
    let mut socket = Some(pane.window.session.endpoint.socket);
    // The same guarded path as IPC `send_prompt`: a fleet prompt waits out a
    // collaboration wake on this pane and is refused while it drains. A gated
    // prompt is judged under that guard, before anything is typed.
    let guard = tend::prompt_delivery::lock_pane(collaboration, &pane.pane_id).await;
    let agents = store.by_pane(&pane.pane_id).await;
    if force == Some(false) {
        // It may narrow the endpoint to the server it judged.
        socket = tend::prompt_delivery::prompt_gate(
            store,
            &backend,
            &pane.pane_id,
            &agents,
            socket.as_deref(),
            None,
        )
        .await?;
    }
    let delivered = tend::prompt_delivery::deliver_prompt_by(
        Some(type_by),
        guard,
        collaboration,
        store,
        &agents,
        backend,
        tend::prompt_delivery::PromptDelivery {
            pane: &pane.pane_id,
            socket: socket.as_deref(),
            text: &text,
            submit,
            origin: Some(tend::PromptOrigin::declared(origin)),
        },
    )
    .await;
    match delivered {
        Ok(delivered) => Ok(FleetCommandResult::sent(tend::ipc::SendPromptOutcome {
            sent: true,
            submitted: delivered.submitted,
            submission_confirmed: None,
        })),
        Err(tend::prompt_delivery::DeliveryRefused::WorkerDraining) => {
            Err(tend::prompt_delivery::WORKER_DRAINING.to_string())
        }
        Err(tend::prompt_delivery::DeliveryRefused::NotSent) => {
            still_awaited(type_by, &pane.pane_id)?;
            Err("backend refused text injection".to_string())
        }
        Err(tend::prompt_delivery::DeliveryRefused::Unknown) => {
            Err("backend did not confirm text injection; it may have been typed".to_string())
        }
    }
}

async fn local_send_keys(
    backends: &[SharedBackend],
    pane: PaneKey,
    keys: Vec<tend::fleet::FleetKey>,
) -> Result<FleetCommandResult, String> {
    let backend = exact_local_backend(backends, &pane).await?;
    if !backend.caps().send_text {
        return Err(format!(
            "{} backend does not support key input",
            backend.kind()
        ));
    }
    let socket = pane.window.session.endpoint.socket;
    let pane_id = pane.pane_id;
    let pressed = tokio::task::spawn_blocking(move || {
        tend::fleet::press_keys(backend.as_ref(), Some(&socket), &pane_id, &keys)
    })
    .await
    .map_err(|error| format!("local key task panicked: {error}"))?;
    if !pressed {
        return Err("backend refused key input".to_string());
    }
    Ok(FleetCommandResult::sent(tend::ipc::SendPromptOutcome {
        sent: true,
        submitted: false,
        submission_confirmed: None,
    }))
}

fn local_hostname() -> String {
    tend::fleet::local_hostname().unwrap_or_else(|| "unknown".into())
}

fn local_boot_id() -> String {
    tend::fleet::local_boot_id().unwrap_or_else(|| format!("process-{}", std::process::id()))
}

struct HostCommand {
    expected_node: Option<NodeId>,
    operation: FleetOperation,
    answer_by: Instant,
    reply: oneshot::Sender<Result<FleetCommandResult, String>>,
}

impl From<FleetCommandEnvelope> for HostCommand {
    fn from(value: FleetCommandEnvelope) -> Self {
        Self {
            expected_node: value.expected_node,
            operation: value.operation,
            answer_by: value.answer_by,
            reply: value.reply,
        }
    }
}

/// The next command someone still waits for. A caller that gave up was told
/// the command timed out: a host that comes back later must not run it then.
async fn next_command(commands: &mut mpsc::Receiver<HostCommand>) -> Option<HostCommand> {
    loop {
        let command = commands.recv().await?;
        if !command.reply.is_closed() {
            return Some(command);
        }
    }
}

struct HostTask {
    alias: String,
    config: FleetHostConfig,
    fleet: FleetConfig,
    store: Arc<FleetStore>,
    permits: Arc<Semaphore>,
    node_registry: Arc<RwLock<BTreeMap<NodeId, String>>>,
    commands: mpsc::Receiver<HostCommand>,
    shutdown: broadcast::Receiver<()>,
}

enum PendingReply {
    Command(oneshot::Sender<Result<FleetCommandResult, String>>),
    Refresh(oneshot::Sender<Result<FleetCommandResult, String>>),
}

struct PendingRequest {
    reply: PendingReply,
    deadline: Instant,
    /// A `decision_queue` read: its reply goes through the connection's
    /// queue cache (`if_unchanged`).
    decision_queue: Option<DecisionQueueRead>,
    /// Callers that asked for the same `decision_queue` page while this read
    /// was in flight and nothing had changed since it left: they get its
    /// answer instead of a read of their own.
    followers: Vec<oneshot::Sender<Result<FleetCommandResult, String>>>,
    /// Whether it may change the host's decision queue
    /// ([`may_change_decision_queue`]): a queue read before its reply may
    /// predate the change.
    changes_queue: bool,
}

impl PendingRequest {
    fn new(reply: PendingReply, timeout: Duration) -> Self {
        Self {
            reply,
            deadline: Instant::now() + timeout,
            decision_queue: None,
            followers: Vec::new(),
            changes_queue: false,
        }
    }

    /// Answers the caller and every follower.
    fn finish(self, result: Result<FleetCommandResult, String>) {
        for follower in self.followers {
            let _ = follower.send(result.clone());
        }
        match self.reply {
            PendingReply::Command(reply) | PendingReply::Refresh(reply) => {
                let _ = reply.send(result);
            }
        }
    }

    fn fail(self, error: String) {
        self.finish(Err(error));
    }
}

/// How long a background snapshot may stay unanswered before another may
/// replace it (a longer configured command timeout wins). The relay cannot
/// cancel a scan, so replacing one early would only stack a second on top.
const AUTO_SNAPSHOT_TIMEOUT: Duration = Duration::from_secs(30);

/// How long the next scan waits after one failed, timed out, or came back
/// behind the revision outstanding. It doubles with each scan in a row that
/// did not do its job, up to [`AUTO_SNAPSHOT_RETRY_MAX`].
const AUTO_SNAPSHOT_RETRY: Duration = Duration::from_secs(5);
const AUTO_SNAPSHOT_RETRY_MAX: Duration = Duration::from_secs(60);

/// Shown while the host has reported a revision newer than the one held.
const REMOTE_AHEAD: &str = "remote revision is ahead; resynchronizing";

/// Coalesces the snapshots the manager asks for on its own over one
/// connection (initial, timer, resync): one is awaited at a time, and newer
/// revisions reported meanwhile share a single trailing scan. An operator's
/// `Refresh` never goes through here: it always sends its own request.
struct AutoSnapshot {
    timeout: Duration,
    inflight: Option<AutoScan>,
    /// The newest revision reported ahead that no scan in flight was sent for.
    wanted: Option<u64>,
    /// When a scan that did not do its job is made up for, whether or not a
    /// revision is outstanding. Holds back resync scans until then; the
    /// refresh timer paces itself.
    retry_at: Option<Instant>,
    /// Scans in a row that failed, timed out, or came back behind their target.
    failures: u32,
}

struct AutoScan {
    id: String,
    deadline: Instant,
    /// The outstanding revision it was sent for, if any.
    target: Option<u64>,
    /// Sent on the completion of another scan, so its own completion must
    /// not send one more at once.
    trailing: bool,
}

impl AutoSnapshot {
    fn new(command_timeout: Duration) -> Self {
        Self {
            timeout: command_timeout.max(AUTO_SNAPSHOT_TIMEOUT),
            inflight: None,
            wanted: None,
            retry_at: None,
            failures: 0,
        }
    }

    fn start(&mut self, trailing: bool, now: Instant) -> String {
        let id = request_id();
        self.retry_at = None;
        self.inflight = Some(AutoScan {
            id: id.clone(),
            deadline: now + self.timeout,
            target: self.wanted.take(),
            trailing,
        });
        id
    }

    /// The initial or a timer scan: skipped while one is in flight.
    fn periodic(&mut self, now: Instant) -> Option<String> {
        self.expire(now);
        self.inflight.is_none().then(|| self.start(false, now))
    }

    /// The host reported `revision`, newer than the one held.
    fn ahead(&mut self, revision: u64, now: Instant) -> Option<String> {
        self.expire(now);
        if self
            .inflight
            .as_ref()
            .is_none_or(|scan| scan.target < Some(revision))
        {
            self.wanted = self.wanted.max(Some(revision));
        }
        self.due(now)
    }

    /// A retry whose pause is over, or a scan for an outstanding revision
    /// that nothing holds back.
    fn due(&mut self, now: Instant) -> Option<String> {
        self.expire(now);
        let due = match self.retry_at {
            Some(at) => at <= now,
            None => self.wanted.is_some(),
        };
        (due && self.inflight.is_none()).then(|| self.start(false, now))
    }

    /// Whether the host has reported a revision newer than `held`.
    fn behind(&self, held: u64) -> bool {
        let target = self.inflight.as_ref().and_then(|scan| scan.target);
        self.wanted.max(target) > Some(held)
    }

    /// Any snapshot was applied and the store now holds revision `held`.
    /// Returns the trailing scan to send, if this one leaves a need for it.
    fn applied(&mut self, id: &str, held: u64, now: Instant) -> Option<String> {
        self.wanted = self.wanted.filter(|wanted| *wanted > held);
        if !self.behind(held) {
            // Whichever request brought it, there is nothing to make up for.
            self.retry_at = None;
            self.failures = 0;
        }
        let scan = self.inflight.take_if(|scan| scan.id == id)?;
        let newer = self.wanted.is_some();
        if scan.target > Some(held) {
            self.wanted = self.wanted.max(scan.target);
            self.failures = self.failures.saturating_add(1);
        } else {
            self.failures = 0;
        }
        if newer && !scan.trailing {
            return Some(self.start(true, now));
        }
        if self.wanted.is_some() {
            self.pause(now);
        }
        None
    }

    /// The host refused request `id`; false when it is not the background scan.
    fn failed(&mut self, id: &str, now: Instant) -> bool {
        let Some(scan) = self.inflight.take_if(|scan| scan.id == id) else {
            return false;
        };
        self.abandon(&scan, now);
        true
    }

    fn expire(&mut self, now: Instant) {
        if let Some(scan) = self.inflight.take_if(|scan| scan.deadline <= now) {
            self.abandon(&scan, now);
        }
    }

    /// Its revision, if any, is outstanding again; it is retried after a
    /// pause either way.
    fn abandon(&mut self, scan: &AutoScan, now: Instant) {
        self.wanted = self.wanted.max(scan.target);
        self.failures = self.failures.saturating_add(1);
        self.pause(now);
    }

    fn pause(&mut self, now: Instant) {
        let doublings = self.failures.saturating_sub(1).min(8);
        let pause = (AUTO_SNAPSHOT_RETRY * 2_u32.pow(doublings)).min(AUTO_SNAPSHOT_RETRY_MAX);
        self.retry_at = Some(now + pause);
    }
}

/// How long a host's decision queue page read over this connection answers
/// further reads of the same page without asking the host again. Any sign
/// the queue may have changed ends it at once: a mailbox revision, an agent
/// transition, a changed snapshot, or a command that writes on that host.
/// Without [`DECISION_EVENTS_CAPABILITY`], review items carry no change
/// signal of their own over the relay, so this bounds how late one can show
/// up.
const DECISION_QUEUE_REUSE: Duration = Duration::from_secs(10);

/// The longest a page is reused once repeated reads found it unchanged, on a
/// host that signals every change to it. Still a bound: the host is asked
/// again even if a signal was lost.
const DECISION_QUEUE_REUSE_MAX: Duration = Duration::from_secs(30);

/// Relay capability: review changes arrive as mailbox revisions too, so
/// together with `mailbox_watch` every stored change to the queue is
/// signalled.
const DECISION_EVENTS_CAPABILITY: &str = "fleet_decision_events_v1";

/// A relay sends a keepalive every 10s. Quiet for longer than this, its
/// signals may be stuck too, and a page is reused no longer than
/// [`DECISION_QUEUE_REUSE`].
const DECISION_SIGNAL_SILENCE: Duration = Duration::from_secs(15);

/// How long a page with an agent's question must be found unchanged, its
/// asker live at every read, before it is reused longer. The host looks at
/// each asker every 30s, and only a look that finds it live restarts the 15
/// minutes after which the question is unanswerable without a signal. Two
/// looks fit in here.
const QUESTION_SETTLE: Duration = Duration::from_secs(60);

/// How long a snapshot shows that an asker is live: well within the 15
/// minutes a gone one's question stays answerable.
const LIVE_EVIDENCE: Duration = Duration::from_secs(5 * 60);

/// One page of a host's decision queue: its limit and which external
/// participants' cards it holds. A paired device's read (`hide`, `only`) is
/// never answered with the operator's (`include`), or the other way round.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct DecisionPage {
    limit: usize,
    external: tend::collaboration::ExternalCards,
}

impl From<usize> for DecisionPage {
    fn from(limit: usize) -> Self {
        Self {
            limit,
            external: tend::collaboration::ExternalCards::Include,
        }
    }
}

/// A page of a host's decision queue read over this connection, kept to
/// answer reads within `window`.
struct FreshDecisionQueue {
    at: Instant,
    /// [`DECISION_QUEUE_REUSE`], or longer once found stable.
    window: Duration,
    /// Since when every read found this queue, and at each of them all its
    /// changes were signalled. None when they were not at the last one.
    settled_since: Option<Instant>,
    epoch: u64,
    queue: Arc<tend::decision_queue::PendingQueue>,
}

/// The host's sessions that had not stopped, from its latest snapshot.
struct LiveSessions {
    at: Instant,
    ids: HashSet<String>,
}

/// How a `decision_queue` read is served.
enum DecisionQueueServe {
    /// From the page read within the reuse window, nothing changed since.
    Fresh(Arc<tend::decision_queue::PendingQueue>),
    /// By the read of the same page already in flight (its request id).
    Join(String),
    /// By a new read from the host.
    Read,
}

/// Rate control for a host's decision queue reads over one connection:
/// every caller (Home, `/api/decisions`, push, the app) asks the host's
/// queue through here, and they poll on their own clocks. Within the reuse
/// window, and while nothing changed, they share one read.
#[derive(Default)]
struct DecisionQueueReuse {
    /// Bumped by every sign the host's queue may have changed.
    epoch: u64,
    fresh: HashMap<DecisionPage, FreshDecisionQueue>,
    /// The read of each page in flight: its request id and the epoch it
    /// left at.
    inflight: HashMap<DecisionPage, (String, u64)>,
    /// Whether the relay signals every stored change to the queue.
    signalled: bool,
    /// When the relay last sent any frame.
    heard: Option<Instant>,
    /// None until a snapshot that is not behind the relay is applied.
    live: Option<LiveSessions>,
}

/// Whether nothing about `entry` changes by the host's clock alone, given
/// whether its asker is `live`. An FYI never becomes unanswerable; a
/// question does some time after its asker is gone. tendd's own items are
/// about a participant the entry does not name, and an older host does not
/// say which kind an entry is: unknown, so no.
fn entry_changes_are_signalled(
    entry: &tend::decision_queue::HumanRequestEntry,
    live: impl FnOnce(&str) -> bool,
) -> bool {
    let timed = entry.waiting_on_you.is_some()
        || entry
            .decision
            .as_ref()
            .is_some_and(|decision| decision.deadline.is_some());
    if timed || entry.unanswerable.is_some() {
        return false;
    }
    entry.attention.is_some_and(|attention| {
        attention.is_fyi() || (!entry.system && !entry.external && live(&entry.from_session_id))
    })
}

impl DecisionQueueReuse {
    fn for_relay(capabilities: &[String]) -> Self {
        let has = |needed: &str| capabilities.iter().any(|capability| capability == needed);
        Self {
            signalled: has(DECISION_EVENTS_CAPABILITY)
                && has(tend::fleet::FLEET_MAILBOX_WATCH_CAPABILITY),
            ..Self::default()
        }
    }

    /// How long `fresh` may answer reads.
    fn window(&self, fresh: &FreshDecisionQueue, now: Instant) -> Duration {
        let hearing = self
            .heard
            .is_some_and(|at| now.saturating_duration_since(at) <= DECISION_SIGNAL_SILENCE);
        if hearing {
            fresh.window
        } else {
            DECISION_QUEUE_REUSE
        }
    }

    /// Whether the latest snapshot, if recent, has `session` not stopped.
    fn is_live(&self, session: &str, now: Instant) -> bool {
        self.live.as_ref().is_some_and(|live| {
            now.saturating_duration_since(live.at) <= LIVE_EVIDENCE && live.ids.contains(session)
        })
    }

    /// Whether every change to `queue` comes with a signal while it is
    /// reused. A page cut short or missing a source does not show what
    /// changed. A waiting agent's approval cards come and expire on their
    /// own, and assignments (`turn_people`) are not part of the mailbox:
    /// neither sends one. For questions, see [`entry_changes_are_signalled`].
    fn changes_are_signalled(
        &self,
        queue: &tend::decision_queue::PendingQueue,
        now: Instant,
    ) -> bool {
        use tend::decision_queue::PendingItem;
        self.signalled
            && !queue.truncated
            && queue.unavailable.is_empty()
            && queue.unanswerable_count == 0
            && queue.turn_people.is_empty()
            && queue.items.iter().all(|item| match item {
                PendingItem::Review(_) => true,
                PendingItem::HumanRequest(entry) => {
                    entry_changes_are_signalled(entry, |session| self.is_live(session, now))
                }
                PendingItem::AgentWaiting(_) => false,
            })
    }

    /// The window of `queue`, just read for `page`, and since when it is
    /// settled ([`FreshDecisionQueue::settled_since`]). The window is one
    /// step longer than the last read's when that one, a full
    /// [`DECISION_QUEUE_REUSE`] ago or more, found the same queue; with an
    /// agent's question, only once settled for [`QUESTION_SETTLE`]. Any
    /// signal in between dropped that read.
    fn next_window(
        &self,
        page: DecisionPage,
        queue: &tend::decision_queue::PendingQueue,
        now: Instant,
    ) -> (Duration, Option<Instant>) {
        use tend::decision_queue::PendingItem;
        if !self.changes_are_signalled(queue, now) {
            return (DECISION_QUEUE_REUSE, None);
        }
        let last = self
            .fresh
            .iter()
            .filter(|(kept, fresh)| {
                kept.external == page.external
                    && (kept.limit == page.limit || fresh.queue.answers_limit(page.limit))
            })
            .map(|(_, fresh)| fresh)
            .max_by_key(|fresh| fresh.at)
            .filter(|fresh| *fresh.queue == *queue);
        let Some((last, since)) = last.and_then(|last| Some((last, last.settled_since?))) else {
            return (DECISION_QUEUE_REUSE, Some(now));
        };
        let asks = queue.items.iter().any(|item| {
            matches!(item, PendingItem::HumanRequest(entry)
                if !entry.attention.is_some_and(tend::collaboration::fyi::Attention::is_fyi))
        });
        let grows = now.saturating_duration_since(last.at) >= DECISION_QUEUE_REUSE
            && (!asks || now.saturating_duration_since(since) >= QUESTION_SETTLE);
        let window = if grows {
            (last.window + DECISION_QUEUE_REUSE).min(DECISION_QUEUE_REUSE_MAX)
        } else {
            DECISION_QUEUE_REUSE
        };
        (window, Some(since))
    }

    /// The agents of a snapshot just applied; None when it is behind what
    /// the relay has already announced.
    fn observed(&mut self, live: Option<HashSet<String>>, now: Instant) {
        self.live = live.map(|ids| LiveSessions { at: now, ids });
    }

    /// `session` stopped. It counts as live again only by a snapshot.
    fn stopped(&mut self, session: &str) {
        if let Some(live) = &mut self.live {
            live.ids.remove(session);
        }
    }

    fn invalidate(&mut self) {
        self.epoch = self.epoch.wrapping_add(1);
        self.fresh.clear();
    }

    fn serve(
        &self,
        page: impl Into<DecisionPage>,
        pending: &HashMap<String, PendingRequest>,
        now: Instant,
    ) -> DecisionQueueServe {
        let limit = page.into();
        let current = |fresh: &FreshDecisionQueue| {
            fresh.epoch == self.epoch
                && now.saturating_duration_since(fresh.at) < self.window(fresh, now)
        };
        if let Some(fresh) = self.fresh.get(&limit).filter(|fresh| current(fresh)) {
            return DecisionQueueServe::Fresh(Arc::clone(&fresh.queue));
        }
        // Another page under the same rules (the same external cards: a
        // paired device's page is never the operator's), when it holds the
        // whole queue and fits this limit: exactly what this page's read
        // would return (`PendingQueue::answers_limit`). Home's limit-100 and
        // push's limit-500 polls of a short queue share one read.
        if let Some(fresh) = self
            .fresh
            .iter()
            .filter(|(page, _)| page.external == limit.external)
            .map(|(_, fresh)| fresh)
            .find(|fresh| current(fresh) && fresh.queue.answers_limit(limit.limit))
        {
            return DecisionQueueServe::Fresh(Arc::clone(&fresh.queue));
        }
        // Home can also use a larger push page when the combined queue
        // crosses its limit but each individual source still fits.
        if let Some(queue) = self
            .fresh
            .iter()
            .filter(|(page, fresh)| page.external == limit.external && current(fresh))
            .find_map(|(_, fresh)| fresh.queue.smaller_page(limit.limit))
        {
            return DecisionQueueServe::Fresh(Arc::new(queue));
        }
        if let Some((id, epoch)) = self.inflight.get(&limit) {
            if *epoch == self.epoch && pending.contains_key(id) {
                return DecisionQueueServe::Join(id.clone());
            }
        }
        DecisionQueueServe::Read
    }

    fn sent(&mut self, page: impl Into<DecisionPage>, request_id: String) {
        self.inflight.insert(page.into(), (request_id, self.epoch));
    }

    /// The answer to read `request_id` of page `limit`, which left at
    /// `epoch`: kept only when nothing changed since it left.
    fn answered(
        &mut self,
        page: impl Into<DecisionPage>,
        request_id: &str,
        epoch: u64,
        queue: Option<&tend::decision_queue::PendingQueue>,
        now: Instant,
    ) {
        let limit = page.into();
        if self
            .inflight
            .get(&limit)
            .is_some_and(|(id, _)| id == request_id)
        {
            self.inflight.remove(&limit);
        }
        let Some(queue) = queue.filter(|_| epoch == self.epoch) else {
            return;
        };
        let (window, settled_since) = self.next_window(limit, queue, now);
        if self.fresh.len() >= DECISION_QUEUE_CACHE_PAGES && !self.fresh.contains_key(&limit) {
            self.fresh.clear();
        }
        self.fresh.insert(
            limit,
            FreshDecisionQueue {
                at: now,
                window,
                settled_since,
                epoch,
                queue: Arc::new(queue.clone()),
            },
        );
    }
}

/// Whether a command may change the host's decision queue: everything but
/// the reads.
fn may_change_decision_queue(operation: &FleetOperation) -> bool {
    !matches!(
        operation,
        FleetOperation::Refresh
            | FleetOperation::Capture { .. }
            | FleetOperation::CaptureWindow { .. }
            | FleetOperation::WorktreeInventory
            | FleetOperation::ServerInventory
            | FleetOperation::DecisionQueue { .. }
            | FleetOperation::DecisionHistory { .. }
            | FleetOperation::ReviewEvidenceDiff { .. }
            | FleetOperation::ReviewSubmissionCheck { .. }
            | FleetOperation::CollaborationMailbox { .. }
            | FleetOperation::CollaborationGet { .. }
    )
}

/// The last queue each page of a host's decision queue read over this
/// connection, by limit, with the token the relay gave it.
const DECISION_QUEUE_CACHE_PAGES: usize = 8;

/// A kept queue and the token the relay gave it.
type KeptDecisionQueue = (String, Arc<tend::decision_queue::PendingQueue>);

type DecisionQueueCache = HashMap<DecisionPage, KeptDecisionQueue>;

/// One `decision_queue` read in flight: its page and the queue it sent the
/// token of as `if_unchanged`. The read holds that queue itself, so a reply
/// that it is unchanged is answered with exactly the queue it named even
/// when a concurrent read of the same page replaced the cache meanwhile
/// (the relay serves requests concurrently and replies arrive in any order).
struct DecisionQueueRead {
    limit: DecisionPage,
    sent: Option<KeptDecisionQueue>,
    /// [`DecisionQueueReuse::epoch`] when the read left.
    epoch: u64,
}

impl DecisionQueueRead {
    /// The page's own kept queue, else another page's under the same
    /// external cards (a paired device's page never offers the operator's,
    /// nor the reverse) that holds the whole queue and fits `limit`
    /// (`PendingQueue::answers_limit`): a read at `limit` of the same state
    /// sends exactly those bytes, so their token is the one this page would
    /// carry. That only names a candidate; the relay still compares it with
    /// the queue it reads now, and anything changed comes back whole. Home's
    /// limit-100 and push's limit-500 polls of a short queue then share a
    /// token after an invalidation instead of each reading the whole queue
    /// once more.
    fn of(cache: &DecisionQueueCache, limit: impl Into<DecisionPage>) -> Self {
        let limit = limit.into();
        let sent = cache.get(&limit).cloned().or_else(|| {
            cache
                .iter()
                .filter(|(page, (_, queue))| {
                    page.external == limit.external && queue.answers_limit(limit.limit)
                })
                // Deterministic pick; each match is only a candidate the
                // relay checks, so which one is sent never affects freshness.
                .min_by_key(|(page, _)| page.limit)
                .map(|(_, kept)| kept.clone())
        });
        Self {
            limit,
            sent,
            epoch: 0,
        }
    }

    fn if_unchanged(&self) -> Option<String> {
        self.sent.as_ref().map(|(token, _)| token.clone())
    }
}

/// A `decision_queue` reply through the connection's cache: a whole queue
/// with a token is kept for the next read's `if_unchanged`; an unchanged
/// reply is answered with the queue the read sent the token of, so callers
/// always get one. A reply without a token (an older relay) forgets the page.
fn resolve_decision_queue_reply(
    cache: &mut DecisionQueueCache,
    read: DecisionQueueRead,
    mut result: FleetCommandResult,
) -> Result<FleetCommandResult, String> {
    let limit = read.limit;
    if !result.accepted {
        cache.remove(&limit);
        return Ok(result);
    }
    if result.decision_queue_unchanged {
        let token = result.decision_queue_token.as_deref();
        return match read.sent {
            Some((sent, queue)) if Some(sent.as_str()) == token => {
                // The relay matched the token against its read at this
                // limit, so the queue is this page's too (it may have come
                // from another page). Kept only when the page holds nothing
                // yet: a concurrent read may have kept a newer one.
                if !cache.contains_key(&limit) {
                    if cache.len() >= DECISION_QUEUE_CACHE_PAGES {
                        cache.clear();
                    }
                    cache.insert(limit, (sent, Arc::clone(&queue)));
                }
                result.decision_queue = Some(Box::new(
                    Arc::try_unwrap(queue).unwrap_or_else(|queue| (*queue).clone()),
                ));
                result.decision_queue_unchanged = false;
                Ok(result)
            }
            _ => {
                cache.remove(&limit);
                Err("decision queue: the host answered unchanged for a queue this host does not hold; read again".into())
            }
        };
    }
    match (
        result.decision_queue_token.clone(),
        result.decision_queue.as_ref(),
    ) {
        (Some(token), Some(queue)) => {
            // Callers read a handful of pages; a stray limit never grows it.
            if cache.len() >= DECISION_QUEUE_CACHE_PAGES && !cache.contains_key(&limit) {
                cache.clear();
            }
            cache.insert(limit, (token, Arc::new((**queue).clone())));
        }
        _ => {
            cache.remove(&limit);
        }
    }
    Ok(result)
}

impl HostTask {
    async fn run(mut self) {
        let mut desired = self.config.connect == FleetConnectPolicy::Auto;
        let mut backoff = Duration::from_secs(1);
        let mut route = SshRoute::Configured;
        loop {
            if !desired {
                self.store
                    .mutate_host(&self.alias, |host| {
                        host.state = FleetHostState::Offline;
                        host.error = Some("connection is on demand".into());
                    })
                    .await;
                tokio::select! {
                    _ = self.shutdown.recv() => break,
                    command = next_command(&mut self.commands) => {
                        let Some(command) = command else { break; };
                        // No relay is up; a `work` argv still reaches the host
                        // over a one-shot OpenSSH command.
                        let Some(command) = self.intercept_work_command(command, None) else { continue; };
                        match command.operation {
                            FleetOperation::Connect => {
                                desired = true;
                                let _ = command.reply.send(Ok(FleetCommandResult::accepted("connecting")));
                            }
                            FleetOperation::TaskFinish { request, .. } => {
                                let answer = tend::task_control::finish_offline(&request, &self.alias);
                                let _ = command.reply.send(Ok(FleetCommandResult::task_finish(answer)));
                            }
                            _ => {
                                let _ = command.reply.send(Err(format!(
                                    "host '{}' is disconnected; run `tend fleet connect {}` first",
                                    self.alias, self.alias
                                )));
                            }
                        }
                    }
                }
                continue;
            }

            self.store
                .mutate_host(&self.alias, |host| {
                    host.state = FleetHostState::Connecting;
                    host.error = None;
                })
                .await;

            let permit = tokio::select! {
                _ = self.shutdown.recv() => break,
                permit = Arc::clone(&self.permits).acquire_owned() => match permit {
                    Ok(permit) => permit,
                    Err(_) => break,
                },
            };
            let connection = self.connect(route).await;
            drop(permit);

            match connection {
                Ok(connected) => {
                    backoff = Duration::from_secs(1);
                    let result = self.serve_connection(connected, &mut desired).await;
                    // The shared connection may have come back meanwhile.
                    route = SshRoute::Configured;
                    if let Err(error) = result {
                        self.record_disconnect(&error).await;
                    }
                }
                Err(error) => {
                    route = route.after(&error);
                    self.record_disconnect(&error).await;
                }
            }

            if !desired {
                continue;
            }
            let delay = backoff + deterministic_jitter(&self.alias, backoff);
            tokio::select! {
                _ = self.shutdown.recv() => break,
                () = tokio::time::sleep(delay) => {},
                command = next_command(&mut self.commands) => {
                    let Some(command) = command else { break; };
                    let Some(command) = self.intercept_work_command(command, None) else { continue; };
                    match command.operation {
                        FleetOperation::Disconnect => {
                            desired = false;
                            let _ = command.reply.send(Ok(FleetCommandResult::accepted("disconnected")));
                        }
                        FleetOperation::Connect | FleetOperation::Refresh => {
                            let _ = command.reply.send(Ok(FleetCommandResult::accepted("reconnecting")));
                        }
                        FleetOperation::TaskFinish { request, .. } => {
                            let answer = tend::task_control::finish_offline(&request, &self.alias);
                            let _ = command.reply.send(Ok(FleetCommandResult::task_finish(answer)));
                        }
                        _ => {
                            let _ = command.reply.send(Err("host is offline; command was not sent".into()));
                        }
                    }
                }
            }
            backoff = (backoff * 2).min(MAX_BACKOFF);
        }
    }

    async fn connect(&self, route: SshRoute) -> Result<Connected, String> {
        let started = Instant::now();
        let mut command = Command::new("ssh");
        command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .args(route.ssh_args())
            .args([
                "-T",
                "-o",
                "BatchMode=yes",
                "-o",
                "ClearAllForwardings=yes",
                "-o",
                &format!("ConnectTimeout={}", self.fleet.connect_timeout_secs),
                "--",
                &self.config.ssh,
                &self.config.tend_path,
            ]);
        if let Some(socket) = &self.config.remote_socket {
            command.arg("--socket").arg(socket);
        }
        command.args(["relay", "--stdio"]);

        let mut child = RelayChild::spawn(&mut command)
            .map_err(|error| format!("could not start OpenSSH: {error}"))?;
        let (stdin, stdout, stderr) = child
            .take_pipes()
            .ok_or("OpenSSH's pipes are unavailable")?;
        let stderr = StderrTail::read(stderr);
        let mut reader = BufReader::new(stdout);
        let mut line = String::new();
        let read = tokio::time::timeout(
            Duration::from_secs(self.fleet.connect_timeout_secs),
            read_relay_line(&mut reader, &mut Vec::new(), &mut line),
        )
        .await
        .map_err(|_| HANDSHAKE_TIMED_OUT.to_string())?
        .map_err(|error| error.to_string())?;
        if read == 0 {
            child.exited().await;
            let stderr = sanitize_remote_error(&stderr.finish().await);
            return Err(if stderr.is_empty() {
                "remote relay exited before its handshake".into()
            } else {
                stderr
            });
        }
        let frame: RelayFrame = serde_json::from_str(line.trim())
            .map_err(|error| format!("invalid remote relay handshake: {error}"))?;
        let RelayFrame::Hello { hello } = frame else {
            return Err("remote relay did not send hello first".into());
        };
        if hello.fleet_protocol < FLEET_PROTOCOL_VERSION
            || hello.min_fleet_protocol > FLEET_PROTOCOL_VERSION
        {
            return Err(format!(
                "fleet protocol mismatch: local={FLEET_PROTOCOL_VERSION}, remote=[{},{}]",
                hello.min_fleet_protocol, hello.fleet_protocol
            ));
        }
        {
            let mut registry = self.node_registry.write().await;
            if let Some(other) = registry.get(&hello.node_id) {
                if other != &self.alias {
                    return Err(format!(
                        "node id {} is already connected as host '{other}'",
                        hello.node_id
                    ));
                }
            }
            registry.insert(hello.node_id.clone(), self.alias.clone());
        }
        let latency_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
        self.apply_hello(&hello, latency_ms).await;
        let decision_reuse = DecisionQueueReuse::for_relay(&hello.capabilities);
        Ok(Connected {
            child,
            stdin,
            reader,
            stderr,
            hello,
            last_frame: Instant::now(),
            decision_queues: HashMap::new(),
            decision_reuse,
            decision_batch: decision_batch::DecisionBatcher::default(),
            auto_snapshot: AutoSnapshot::new(Duration::from_secs(self.fleet.command_timeout_secs)),
            snapshots: SnapshotBases::default(),
        })
    }

    /// Handle a `work_command` before the relay sees it: refuse it for an
    /// observe-only host, let a relay that advertises the operation carry it,
    /// or run it over a one-shot OpenSSH command when the relay predates the
    /// operation or is not connected. Returns the command to the caller when
    /// it is any other operation, or when the relay should carry it.
    fn intercept_work_command(
        &self,
        command: HostCommand,
        relay_capabilities: Option<&[String]>,
    ) -> Option<HostCommand> {
        if relay_capabilities.is_none() && command.expected_node.is_some() {
            let _ = command
                .reply
                .send(Err("host is offline; command was not sent".into()));
            return None;
        }
        let FleetOperation::WorkCommand { args, stdin } = command.operation else {
            return Some(command);
        };
        let answer_by = command.answer_by;
        let reply = command.reply;
        if let Err(error) = self.authorize_work_command(&args, stdin.as_deref()) {
            let _ = reply.send(Err(error));
            return None;
        }
        if relay_capabilities.is_some_and(relay_supports_work_command) {
            return Some(HostCommand {
                expected_node: command.expected_node,
                operation: FleetOperation::WorkCommand { args, stdin },
                answer_by,
                reply,
            });
        }
        self.spawn_ssh_work_command(args, stdin, reply);
        None
    }

    fn authorize_work_command(&self, args: &[String], stdin: Option<&str>) -> Result<(), String> {
        work_control::validate_work_command(args, stdin, WorkCommandSurface::Relay)
            .map_err(|error| error.to_string())?;
        work_control::authorize_work_command(&self.alias, self.config.mode, args)
            .map_err(|error| error.to_string())
    }

    /// Fallback transport: `ssh … <tend_path> [--socket …] 'work' …` with
    /// stdin forwarded, for a host whose `tend` predates the relay operation.
    fn spawn_ssh_work_command(
        &self,
        args: Vec<String>,
        stdin: Option<String>,
        reply: oneshot::Sender<Result<FleetCommandResult, String>>,
    ) {
        audit_operation(
            &self.alias,
            "work_command_ssh",
            stdin.as_ref().map_or(0, String::len),
        );
        let target = SshWorkTarget {
            ssh: self.config.ssh.clone(),
            tend_path: self.config.tend_path.clone(),
            remote_socket: self.config.remote_socket.clone(),
            connect_timeout: Some(Duration::from_secs(self.fleet.connect_timeout_secs)),
        };
        let limits = WorkCommandLimits::for_args(&args);
        tokio::spawn(async move {
            let result =
                work_control::execute_ssh_work_command(&target, &args, stdin.as_deref(), limits)
                    .await
                    .map(|output| sanitize_command_result(FleetCommandResult::command(output)))
                    .map_err(|error| sanitize_remote_error(&error.to_string()));
            let _ = reply.send(result);
        });
    }

    async fn apply_hello(&self, hello: &RelayHello, latency_ms: u64) {
        self.store
            .mutate_host(&self.alias, |host| {
                host.node_id = Some(hello.node_id.clone());
                host.hostname = Some(hello.hostname.clone());
                host.os = Some(hello.os.clone());
                host.arch = Some(hello.arch.clone());
                host.tend_version = Some(hello.tend_version.clone());
                host.protocol = Some(hello.fleet_protocol);
                host.capabilities.clone_from(&hello.capabilities);
                host.trusted_hubs.clone_from(&hello.trusted_hubs);
                host.daemon_generation = hello.daemon_generation;
                host.boot_id = Some(hello.boot_id.clone());
                host.latency_ms = Some(latency_ms);
                host.last_seen_at = Some(hello.server_time);
                host.received_at = Some(OffsetDateTime::now_utc());
                host.error = None;
                // Relay revisions are scoped to one SSH/relay stream and
                // restart from zero after reconnect. Drop the stale revision
                // here so a new revision 1 cannot be mistaken for an old
                // duplicate. Offline state retained the snapshot until this
                // authenticated hello completed.
                host.remote = Some(tend::fleet::RemoteSnapshot {
                    revision: 0,
                    observed_at: hello.server_time,
                    agents: Vec::new(),
                    panes: Vec::new(),
                    sessions: Vec::new(),
                    backends: hello.backends.clone(),
                    pipeline_runs: Vec::new(),
                    owned_tasks: Vec::new(),
                    projects: tend::home_board::ProjectObservation::default(),
                });
            })
            .await;
    }

    #[allow(clippy::too_many_lines)] // connection loop owns ordering, deadlines, and pending replies
    async fn serve_connection(
        &mut self,
        mut connected: Connected,
        desired: &mut bool,
    ) -> Result<(), String> {
        let mut pending = HashMap::<String, PendingRequest>::new();
        let initial = connected.auto_snapshot.periodic(Instant::now());
        if let Err(error) = send_auto_snapshot(&mut connected, initial).await {
            let mut registry = self.node_registry.write().await;
            if registry.get(&connected.hello.node_id) == Some(&self.alias) {
                registry.remove(&connected.hello.node_id);
            }
            drop(registry);
            connected.child.end().await;
            let stderr = sanitize_remote_error(&connected.stderr.finish().await);
            return Err(if stderr.is_empty() {
                error
            } else {
                format!("{error}: {stderr}")
            });
        }
        let mut refresh = tokio::time::interval(Duration::from_secs(self.fleet.refresh_secs));
        refresh.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        refresh.tick().await;
        let mut keepalive = tokio::time::interval(Duration::from_secs(self.fleet.keepalive_secs));
        keepalive.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        keepalive.tick().await;
        let mut health = tokio::time::interval(Duration::from_secs(1));
        health.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let mut line = String::new();
        // Outlives each `select!`, which drops the read when another arm wins.
        let mut partial = Vec::new();

        let outcome: Result<(), String> = loop {
            line.clear();
            let batch_due = connected.decision_batch.due();
            tokio::select! {
                _ = self.shutdown.recv() => {
                    *desired = false;
                    break Ok(());
                }
                () = tokio::time::sleep_until(batch_due.unwrap_or_else(Instant::now).into()),
                    if batch_due.is_some() =>
                {
                    if let Err(error) = connected.flush_decision_batch().await {
                        break Err(error);
                    }
                }
                command = next_command(&mut self.commands) => {
                    let Some(command) = command else {
                        *desired = false;
                        break Ok(());
                    };
                    if command.expected_node.as_ref().is_some_and(|node| node != &connected.hello.node_id) {
                        let _ = command.reply.send(Err("fleet host is connected to a different node".into()));
                        continue;
                    }
                    let Some(command) = self.intercept_work_command(
                        command,
                        Some(&connected.hello.capabilities),
                    ) else {
                        continue;
                    };
                    if let FleetOperation::Disconnect = command.operation {
                        *desired = false;
                        let _ = command.reply.send(Ok(FleetCommandResult::accepted("disconnected")));
                        break Ok(());
                    }
                    if let FleetOperation::Connect = command.operation {
                        let _ = command.reply.send(Ok(FleetCommandResult::accepted("already connected")));
                        continue;
                    }
                    if command.operation.is_control()
                        && self.config.mode != HostAccessMode::Control
                    {
                        let _ = command.reply.send(Err(format!(
                            "host '{}' is observe-only; set mode = 'control' to perform control actions",
                            self.alias
                        )));
                        continue;
                    }
                    // A gated prompt reaches only a relay that enforces it;
                    // an older relay would ignore the field and type.
                    if matches!(
                        command.operation,
                        FleetOperation::SendPrompt { force: Some(false), .. }
                    ) && !connected.hello.capabilities.iter().any(|capability| {
                        capability == tend::fleet::FLEET_SEND_PROMPT_GATE_CAPABILITY
                    }) {
                        let _ = command.reply.send(Err(format!(
                            "{}: host '{}' cannot check that the target is idle (no {}); nothing was sent",
                            tend::prompt_delivery::TARGET_NOT_IDLE,
                            self.alias,
                            tend::fleet::FLEET_SEND_PROMPT_GATE_CAPABILITY,
                        )));
                        continue;
                    }
                    // A send pinned to one session must reach a relay that
                    // honours the pin: an older one would hand it to
                    // whoever holds the pane now.
                    if matches!(
                        command.operation,
                        FleetOperation::CollaborationSend { session: Some(_), .. }
                    ) && !connected.hello.capabilities.iter().any(|capability| {
                        capability == tend::fleet::FLEET_COLLABORATION_SESSION_CAPABILITY
                    }) {
                        let _ = command.reply.send(Err(format!(
                            "host '{}' cannot address one agent session (no {}); upgrade tend on that host; nothing was sent",
                            self.alias,
                            tend::fleet::FLEET_COLLABORATION_SESSION_CAPABILITY,
                        )));
                        continue;
                    }
                    // An attested operation goes only to a relay
                    // that hands it to a daemon that verifies it.
                    let attested = match command.operation {
                        FleetOperation::CollaborationFollowupAttested { .. } => {
                            Some(tend::owner_attestation::FLEET_FOLLOWUP_CAPABILITY)
                        }
                        FleetOperation::DecisionApprovalAttested { .. } => {
                            Some(tend::owner_attestation::FLEET_APPROVAL_CAPABILITY)
                        }
                        FleetOperation::PersonCleanupAttested { .. } => {
                            Some(tend::owner_attestation::person::FLEET_CAPABILITY)
                        }
                        _ => None,
                    };
                    if let Some(needed) = attested.filter(|needed| {
                        !connected.hello.capabilities.iter().any(|capability| capability == needed)
                    }) {
                        let _ = command.reply.send(Err(format!(
                            "host '{}' cannot verify an owner attestation (no {needed}); nothing was sent",
                            self.alias,
                        )));
                        continue;
                    }
                    if matches!(
                        command.operation,
                        FleetOperation::CollaborationSend { .. }
                            | FleetOperation::CollaborationMailbox { .. }
                            | FleetOperation::CollaborationGet { .. }
                            | FleetOperation::CollaborationClaim { .. }
                            | FleetOperation::CollaborationReply { .. }
                            | FleetOperation::CollaborationUpdate { .. }
                            | FleetOperation::CollaborationCancel { .. }
                    ) && !connected.hello.capabilities.iter().any(|capability| capability == "collaboration")
                    {
                        let _ = command.reply.send(Err(format!(
                            "host '{}' does not support Fleet collaboration; upgrade tend on that host",
                            self.alias
                        )));
                        continue;
                    }
                    if let Some(refusal) =
                        send_keys_refusal(&self.alias, &connected.hello, &command.operation)
                            .or_else(|| {
                                worktree_inventory_refusal(
                                    &self.alias,
                                    &connected.hello,
                                    &command.operation,
                                )
                            })
                            .or_else(|| {
                                worktree_change_refusal(
                                    &self.alias,
                                    &connected.hello,
                                    &command.operation,
                                )
                            })
                            .or_else(|| {
                                server_inventory_refusal(
                                    &self.alias,
                                    &connected.hello,
                                    &command.operation,
                                )
                            })
                            .or_else(|| {
                                decision_queue_refusal(
                                    &self.alias,
                                    &connected.hello,
                                    &command.operation,
                                )
                            })
                            .or_else(|| {
                                device_decision_refusal(
                                    &self.alias,
                                    &connected.hello,
                                    &command.operation,
                                )
                            })
                            .or_else(|| {
                                device_filter_refusal(
                                    &self.alias,
                                    &connected.hello,
                                    &command.operation,
                                )
                            })
                            .or_else(|| {
                                review_dispose_refusal(
                                    &self.alias,
                                    &connected.hello,
                                    &command.operation,
                                )
                            })
                            .or_else(|| {
                                decision_submission_refusal(
                                    &self.alias,
                                    &connected.hello,
                                    &command.operation,
                                )
                            })
                            .or_else(|| {
                                sender_cancel_refusal(
                                    &self.alias,
                                    &connected.hello,
                                    &command.operation,
                                )
                            })
                            .or_else(|| {
                                unanswerable_refusal(
                                    &self.alias,
                                    &connected.hello,
                                    &command.operation,
                                )
                            })
                    {
                        let _ = command.reply.send(Err(refusal));
                        continue;
                    }
                    if let Some(refusal) =
                        unbounded_claim_refusal(&self.alias, &connected.hello, &command.operation)
                    {
                        let _ = command.reply.send(Err(refusal));
                        continue;
                    }
                    if command.operation.requires_task_contract() && !connected.hello.capabilities.iter().any(|c|c==tend::collaboration::TASK_CONTRACT_CAPABILITY) {
                        let _=command.reply.send(Err(format!("host '{}' does not support task contracts; upgrade tend",self.alias)));
                        continue;
                    }
                    if matches!(command.operation, FleetOperation::CollaborationUpdate { .. })
                        && !connected.hello.capabilities.iter().any(|c| c == "collaboration_update") {
                        let _ = command.reply.send(Err(format!("host '{}' does not support request updates; upgrade tend", self.alias)));
                        continue;
                    }
                    if matches!(command.operation, FleetOperation::CollaborationGet { .. })
                        && !connected
                            .hello
                            .capabilities
                            .iter()
                            .any(|capability| capability == "collaboration_get")
                    {
                        let _ = command.reply.send(Err(format!(
                            "host '{}' does not support exact Fleet collaboration replies; upgrade tend on that host",
                            self.alias
                        )));
                        continue;
                    }
                    if matches!(
                        command.operation,
                        FleetOperation::Capture { .. } | FleetOperation::CaptureWindow { .. }
                    )
                        && self.fleet.capture_policy == FleetCapturePolicy::Never
                    {
                        let _ = command.reply.send(Err("fleet capture_policy is 'never'".into()));
                        continue;
                    }
                    let changes_queue = may_change_decision_queue(&command.operation);
                    if let FleetOperation::DecisionQueue { limit, external } = &command.operation {
                        let page = DecisionPage { limit: *limit, external: *external };
                        match connected.decision_reuse.serve(page, &pending, Instant::now()) {
                            DecisionQueueServe::Fresh(queue) => {
                                let queue = Arc::try_unwrap(queue).unwrap_or_else(|queue| (*queue).clone());
                                let _ = command.reply.send(Ok(FleetCommandResult::decision_queue(queue)));
                                continue;
                            }
                            DecisionQueueServe::Join(id) => {
                                if let Some(request) = pending.get_mut(&id) {
                                    request.followers.push(command.reply);
                                    continue;
                                }
                            }
                            DecisionQueueServe::Read => {}
                        }
                    } else if changes_queue {
                        connected.decision_reuse.invalidate();
                    }
                    if pending.len() >= MAX_PENDING_REQUESTS {
                        let _ = command.reply.send(Err(format!(
                            "host '{}' already has {MAX_PENDING_REQUESTS} commands awaiting acknowledgement",
                            self.alias
                        )));
                        continue;
                    }
                    let id = request_id();
                    let command_timeout = relay_timeout(
                        Duration::from_secs(self.fleet.command_timeout_secs),
                        &command.operation,
                    );
                    let request = match command.operation {
                        FleetOperation::Refresh => {
                            pending.insert(
                                id.clone(),
                                PendingRequest::new(PendingReply::Refresh(command.reply), command_timeout),
                            );
                            connected.snapshot_request(id)
                        }
                        FleetOperation::Capture { pane, device } => {
                            audit_operation(&self.alias, "capture", 0);
                            pending.insert(
                                id.clone(),
                                PendingRequest::new(PendingReply::Command(command.reply), command_timeout),
                            );
                            RelayRequest::Capture { request_id: id, pane, device }
                        }
                        FleetOperation::CaptureWindow { window } => {
                            audit_operation(&self.alias, "capture_window", 0);
                            pending.insert(
                                id.clone(),
                                PendingRequest::new(PendingReply::Command(command.reply), command_timeout),
                            );
                            RelayRequest::CaptureWindow { request_id: id, window }
                        }
                        FleetOperation::SendPrompt { pane, text, submit, origin, force } => {
                            audit_operation(&self.alias, "send_prompt", text.len());
                            pending.insert(
                                id.clone(),
                                PendingRequest::new(PendingReply::Command(command.reply), command_timeout),
                            );
                            RelayRequest::SendPrompt { request_id: id, pane, text, submit, origin, force }
                        }
                        FleetOperation::SendKeys { pane, keys } => {
                            audit_operation(&self.alias, "send_keys", keys.len());
                            pending.insert(
                                id.clone(),
                                PendingRequest::new(PendingReply::Command(command.reply), command_timeout),
                            );
                            RelayRequest::SendKeys { request_id: id, pane, keys }
                        }
                        FleetOperation::WorktreeInventory => {
                            audit_operation(&self.alias, "worktree_inventory", 0);
                            pending.insert(
                                id.clone(),
                                PendingRequest::new(PendingReply::Command(command.reply), command_timeout),
                            );
                            RelayRequest::WorktreeInventory { request_id: id }
                        }
                        FleetOperation::WorktreeChange { change } => {
                            audit_operation(&self.alias, "worktree_change", change.items.len());
                            pending.insert(
                                id.clone(),
                                PendingRequest::new(PendingReply::Command(command.reply), command_timeout),
                            );
                            RelayRequest::WorktreeChange { request_id: id, change }
                        }
                        FleetOperation::DecisionQueue { limit, external } => {
                            audit_operation(&self.alias, "decision_queue", 0);
                            let mut request = PendingRequest::new(PendingReply::Command(command.reply), command_timeout);
                            let page = DecisionPage { limit, external };
                            // The queue this connection last read for the
                            // page: an unchanged one comes back as a token.
                            let mut read = DecisionQueueRead::of(&connected.decision_queues, page);
                            read.epoch = connected.decision_reuse.epoch;
                            let if_unchanged = read.if_unchanged();
                            request.decision_queue = Some(read);
                            pending.insert(id.clone(), request);
                            connected.decision_reuse.sent(page, id.clone());
                            RelayRequest::DecisionQueue { request_id: id, limit, if_unchanged, external }
                        }
                        FleetOperation::DecisionHistory {
                            limit,
                            include_closures,
                            hide_external,
                        } => {
                            audit_operation(&self.alias, "decision_history", 0);
                            pending.insert(
                                id.clone(),
                                PendingRequest::new(PendingReply::Command(command.reply), command_timeout),
                            );
                            RelayRequest::DecisionHistory {
                                request_id: id,
                                limit,
                                include_closures,
                                hide_external,
                            }
                        }
                        FleetOperation::ReviewEvidenceDiff { review_id } => {
                            audit_operation(&self.alias, "review_evidence_diff", 0);
                            pending.insert(
                                id.clone(),
                                PendingRequest::new(PendingReply::Command(command.reply), command_timeout),
                            );
                            RelayRequest::ReviewEvidenceDiff { request_id: id, review_id }
                        }
                        FleetOperation::ReviewSubmissionCheck { check, device } => {
                            audit_operation(&self.alias, "review_submission_check", 0);
                            pending.insert(id.clone(), PendingRequest::new(PendingReply::Command(command.reply), command_timeout));
                            RelayRequest::ReviewSubmissionCheck { request_id: id, check, device }
                        }
                        FleetOperation::StartRecovery { recovery, target } => {
                            if target != connected.hello.node_id {
                                let _ = command.reply.send(Err("start recovery target is not this daemon".into()));
                                continue;
                            }
                            audit_operation(&self.alias, "start_recovery", 0);
                            pending.insert(id.clone(), PendingRequest::new(PendingReply::Command(command.reply), command_timeout));
                            RelayRequest::StartRecovery { request_id: id, recovery, target }
                        }
                        FleetOperation::TaskFinish { request, target } => {
                            if target != connected.hello.node_id {
                                let result = tend::task_control::finish_failure(
                                    &request, &self.alias, "refused", "This is not the task's owning host.",
                                );
                                let _ = command.reply.send(Ok(FleetCommandResult::task_finish(result)));
                                continue;
                            }
                            audit_operation(&self.alias, "task_finish", 0);
                            pending.insert(
                                id.clone(),
                                PendingRequest::new(PendingReply::Command(command.reply), command_timeout),
                            );
                            RelayRequest::TaskFinish { request_id: id, request, target }
                        }
                        FleetOperation::ReviewDispose { dispose } => {
                            audit_operation(&self.alias, "review_dispose", 0);
                            pending.insert(
                                id.clone(),
                                PendingRequest::new(PendingReply::Command(command.reply), command_timeout),
                            );
                            RelayRequest::ReviewDispose { request_id: id, dispose }
                        }
                        FleetOperation::DecisionKeep { keep } => {
                            audit_operation(&self.alias, "decision_keep", 0);
                            pending.insert(
                                id.clone(),
                                PendingRequest::new(PendingReply::Command(command.reply), command_timeout),
                            );
                            RelayRequest::DecisionKeep { request_id: id, keep }
                        }
                        FleetOperation::DecisionSeen { seen } => {
                            audit_operation(&self.alias, "decision_seen", 0);
                            pending.insert(
                                id.clone(),
                                PendingRequest::new(PendingReply::Command(command.reply), command_timeout),
                            );
                            RelayRequest::DecisionSeen { request_id: id, seen }
                        }
                        FleetOperation::DecisionOutside { action } => {
                            audit_operation(&self.alias, "decision_outside", 0);
                            pending.insert(id.clone(), PendingRequest::new(PendingReply::Command(command.reply), command_timeout));
                            RelayRequest::DecisionOutside { request_id: id, action }
                        }
                        FleetOperation::DecisionOlder { action } => {
                            audit_operation(&self.alias, "decision_older", action.items.len());
                            pending.insert(
                                id.clone(),
                                PendingRequest::new(PendingReply::Command(command.reply), command_timeout),
                            );
                            RelayRequest::DecisionOlder { request_id: id, action }
                        }
                        FleetOperation::DecisionCloseUnanswerable { close } => {
                            audit_operation(
                                &self.alias,
                                "decision_close_unanswerable",
                                close.items.len(),
                            );
                            pending.insert(
                                id.clone(),
                                PendingRequest::new(PendingReply::Command(command.reply), command_timeout),
                            );
                            RelayRequest::DecisionCloseUnanswerable { request_id: id, close }
                        }
                        FleetOperation::ServerInventory => {
                            audit_operation(&self.alias, "server_inventory", 0);
                            pending.insert(
                                id.clone(),
                                PendingRequest::new(PendingReply::Command(command.reply), command_timeout),
                            );
                            RelayRequest::ServerInventory { request_id: id }
                        }
                        FleetOperation::CollaborationSend { pane, request, session } => {
                            audit_operation(&self.alias, "collaboration_send", request.body.len());
                            pending.insert(
                                id.clone(),
                                PendingRequest::new(PendingReply::Command(command.reply), command_timeout),
                            );
                            if request.task_contract.is_some() || request.supersedes_request_id.is_some() { RelayRequest::CollaborationSendContract {request_id:id,pane,request,session} } else { RelayRequest::CollaborationSend { request_id: id, pane, request, session } }
                        }
                        FleetOperation::CollaborationFollowupAttested { pane, input, attestation } => {
                            audit_operation(&self.alias, "collaboration_followup_attested", input.text.len());
                            pending.insert(
                                id.clone(),
                                PendingRequest::new(PendingReply::Command(command.reply), command_timeout),
                            );
                            RelayRequest::CollaborationFollowupAttested { request_id: id, pane, input, attestation }
                        }
                        FleetOperation::DecisionApprovalAttested { input, attestation } => {
                            audit_operation(&self.alias, "decision_approval_attested", input.note.len());
                            pending.insert(
                                id.clone(),
                                PendingRequest::new(PendingReply::Command(command.reply), command_timeout),
                            );
                            RelayRequest::DecisionApprovalAttested { request_id: id, input, attestation }
                        }
                        FleetOperation::PersonCleanupAttested { action, attestation } => {
                            audit_operation(&self.alias, "person_cleanup_attested", action.len());
                            pending.insert(
                                id.clone(),
                                PendingRequest::new(PendingReply::Command(command.reply), command_timeout),
                            );
                            RelayRequest::PersonCleanupAttested { request_id: id, action, attestation }
                        }
                        FleetOperation::CollaborationMailbox { pane, operator_only, if_unchanged } => {
                            audit_operation(&self.alias, "collaboration_mailbox", 0);
                            pending.insert(
                                id.clone(),
                                PendingRequest::new(PendingReply::Command(command.reply), command_timeout),
                            );
                            RelayRequest::CollaborationMailbox { request_id: id, pane, operator_only, if_unchanged }
                        }
                        FleetOperation::CollaborationGet { pane, request_id, peek, device } => {
                            audit_operation(&self.alias, "collaboration_get", 0);
                            pending.insert(
                                id.clone(),
                                PendingRequest::new(PendingReply::Command(command.reply), command_timeout),
                            );
                            RelayRequest::CollaborationGet {
                                request_id: id,
                                pane,
                                collaboration_request_id: request_id,
                                peek,
                                device,
                            }
                        }
                        FleetOperation::CollaborationClaim { pane } => {
                            audit_operation(&self.alias, "collaboration_claim", 0);
                            pending.insert(
                                id.clone(),
                                PendingRequest::new(PendingReply::Command(command.reply), command_timeout),
                            );
                            RelayRequest::CollaborationClaim { request_id: id, pane }
                        }
                        FleetOperation::CollaborationUpdate { pane, request_id, body } => {
                            audit_operation(&self.alias, "collaboration_update", body.len());
                            pending.insert(id.clone(), PendingRequest::new(PendingReply::Command(command.reply), command_timeout));
                            RelayRequest::CollaborationUpdate { request_id: id, pane, collaboration_request_id: request_id, body }
                        }
                        FleetOperation::CollaborationCancel { request_id, sender } => {
                            audit_operation(&self.alias, "collaboration_cancel", 0);
                            pending.insert(id.clone(), PendingRequest::new(PendingReply::Command(command.reply), command_timeout));
                            RelayRequest::CollaborationCancel { request_id: id, collaboration_request_id: request_id, sender }
                        }
                        FleetOperation::CollaborationReply { pane, request_id, status, body, report, device } => {
                            audit_operation(&self.alias, "collaboration_reply", body.len());
                            pending.insert(
                                id.clone(),
                                PendingRequest::new(PendingReply::Command(command.reply), command_timeout),
                            );
                            if report.is_some() {
                                RelayRequest::CollaborationReplyContract {request_id:id,pane,collaboration_request_id:request_id,status,body,report,device}
                            } else {
                                RelayRequest::CollaborationReply {request_id:id,pane,collaboration_request_id:request_id,status,body,report,device}
                            }
                        }
                        FleetOperation::DecisionAnswer { request_id, status, body, generation, submission, device } => {
                            audit_operation(&self.alias, "decision_answer", body.len());
                            pending.insert(
                                id.clone(),
                                PendingRequest::new(PendingReply::Command(command.reply), command_timeout),
                            );
                            RelayRequest::DecisionAnswer { request_id: id, collaboration_request_id: request_id, status, body, generation, submission, device }
                        }
                        FleetOperation::WorkCommand { args, stdin } => {
                            audit_operation(&self.alias, "work_command", stdin.as_ref().map_or(0, String::len));
                            // The remote child owns its own budget; the relay
                            // round trip only adds the usual command slack.
                            let deadline = WorkCommandLimits::for_args(&args).timeout + command_timeout;
                            pending.insert(
                                id.clone(),
                                PendingRequest::new(PendingReply::Command(command.reply), deadline),
                            );
                            RelayRequest::WorkCommand { request_id: id, args, stdin }
                        }
                        FleetOperation::Connect | FleetOperation::Disconnect => unreachable!(),
                    };
                    let id = request.request_id().to_owned();
                    if let Some(request) = pending.get_mut(&id) {
                        request.changes_queue = changes_queue;
                    }
                    if let Err(error) = connected.dispatch(request).await {
                        if let Some(reply) = pending.remove(&id) {
                            reply.fail(error.clone());
                        }
                        break Err(error);
                    }
                }
                _ = refresh.tick() => {
                    let scan = connected.auto_snapshot.periodic(Instant::now());
                    if let Err(error) = send_auto_snapshot(&mut connected, scan).await {
                        break Err(error);
                    }
                }
                _ = keepalive.tick() => {
                    if let Err(error) = connected.send(
                        &RelayRequest::Ping { request_id: request_id() },
                    ).await {
                        break Err(error);
                    }
                }
                _ = health.tick() => {
                    expire_pending(
                        &mut pending,
                        Instant::now(),
                        self.fleet.command_timeout_secs,
                    );
                    connected.decision_batch.retain_pending(&pending);
                    if connected.last_frame.elapsed() > Duration::from_secs(self.fleet.offline_after_secs) {
                        break Err(format!(
                            "no relay frame received for {} seconds",
                            self.fleet.offline_after_secs
                        ));
                    }
                    match connected.child.try_wait() {
                        Ok(Some(status)) => break Err(format!("OpenSSH exited with {status}")),
                        Ok(None) => {}
                        Err(error) => break Err(error.to_string()),
                    }
                    let retry = connected.auto_snapshot.due(Instant::now());
                    if let Err(error) = send_auto_snapshot(&mut connected, retry).await {
                        break Err(error);
                    }
                }
                read = read_relay_line(&mut connected.reader, &mut partial, &mut line) => {
                    let read = match read {
                        Ok(read) => read,
                        Err(error) => break Err(error.to_string()),
                    };
                    if read == 0 {
                        break Err("SSH relay closed its output".into());
                    }
                    connected.last_frame = Instant::now();
                    let frame: RelayFrame = match serde_json::from_str(line.trim()) {
                        Ok(frame) => frame,
                        Err(error) => break Err(format!("invalid relay frame: {error}")),
                    };
                    if let Err(error) = self.handle_frame(frame, &mut connected, &mut pending).await {
                        break Err(error);
                    }
                }
            }
        };

        for (_, request) in pending {
            request.fail("SSH connection closed before command acknowledgement".into());
        }
        let mut registry = self.node_registry.write().await;
        if registry.get(&connected.hello.node_id) == Some(&self.alias) {
            registry.remove(&connected.hello.node_id);
        }
        drop(registry);
        connected.child.end().await;
        let stderr = sanitize_remote_error(&connected.stderr.finish().await);
        if !*desired {
            self.store
                .mutate_host(&self.alias, |host| {
                    host.state = FleetHostState::Offline;
                    host.error = Some("disconnected by operator".into());
                })
                .await;
            return Ok(());
        }
        match outcome {
            Ok(()) if stderr.is_empty() => Err("SSH relay disconnected".into()),
            Ok(()) => Err(stderr),
            Err(error) if stderr.is_empty() => Err(error),
            Err(error) => Err(format!("{error}: {stderr}")),
        }
    }

    #[allow(clippy::too_many_lines)] // exhaustive wire-frame state transition table
    async fn handle_frame(
        &self,
        frame: RelayFrame,
        connected: &mut Connected,
        pending: &mut HashMap<String, PendingRequest>,
    ) -> Result<(), String> {
        connected.decision_reuse.heard = Some(Instant::now());
        match frame {
            RelayFrame::Snapshot {
                request_id,
                snapshot,
                trusted_hubs,
                token,
            } => {
                if let Some(token) = token {
                    connected.snapshots.insert(token, snapshot.clone());
                }
                self.apply_snapshot(request_id, snapshot, trusted_hubs, connected, pending)
                    .await?;
            }
            RelayFrame::SnapshotDelta {
                request_id,
                basis,
                token,
                delta,
                trusted_hubs,
            } => {
                let rebuilt = connected
                    .snapshots
                    .get(&basis)
                    .ok_or_else(|| "snapshot delta on a basis no longer held".to_string())
                    .and_then(|held| delta.apply(held));
                match rebuilt {
                    Ok(snapshot) => {
                        connected.snapshots.insert(token, snapshot.clone());
                        self.apply_snapshot(request_id, snapshot, trusted_hubs, connected, pending)
                            .await?;
                    }
                    Err(error) => {
                        // The next request asks for the whole snapshot.
                        connected.snapshots.clear();
                        tracing::warn!(host = %self.alias, %error, "snapshot delta not applied");
                        if let Some(request) = pending.remove(&request_id) {
                            request.fail(error);
                        } else {
                            connected.auto_snapshot.failed(&request_id, Instant::now());
                        }
                    }
                }
            }
            RelayFrame::Transition {
                revision,
                transition,
            } => {
                connected.decision_reuse.invalidate();
                if transition.to == tend::AgentState::Stopped {
                    connected
                        .decision_reuse
                        .stopped(&transition.agent.session_id);
                }
                self.store
                    .apply_transition(&self.alias, revision, transition)
                    .await;
            }
            RelayFrame::Keepalive {
                revision,
                observed_at,
                mailbox_revision,
            } => {
                let mut needs_resync = false;
                self.store
                    .mutate_host_silent(&self.alias, |host| {
                        host.last_seen_at = Some(observed_at);
                        host.received_at = Some(OffsetDateTime::now_utc());
                        if host
                            .remote
                            .as_ref()
                            .is_some_and(|remote| remote.revision < revision)
                        {
                            host.state = FleetHostState::Degraded;
                            host.error = Some(REMOTE_AHEAD.into());
                            needs_resync = true;
                        }
                    })
                    .await;
                // A revision ahead of the one held means a missed transition.
                if mailbox_revision.is_some() || needs_resync {
                    connected.decision_reuse.invalidate();
                }
                if let Some(mailbox_revision) = mailbox_revision {
                    self.store
                        .notify_mailbox(&self.alias, mailbox_revision)
                        .await;
                }
                if needs_resync {
                    // The one missed may be an asker's end.
                    connected.decision_reuse.observed(None, Instant::now());
                    self.store.mutate_host(&self.alias, |_| {}).await;
                    let scan = connected.auto_snapshot.ahead(revision, Instant::now());
                    send_auto_snapshot(connected, scan).await?;
                }
            }
            RelayFrame::Result { request_id, result } => {
                complete_result(&request_id, *result, connected, pending);
            }
            RelayFrame::DecisionQueues { results } => {
                decision_batch::complete_batch(&self.alias, results, connected, pending);
            }
            RelayFrame::Error {
                request_id,
                code,
                message,
            } => {
                complete_error(
                    &self.alias,
                    &request_id,
                    &code,
                    &message,
                    connected,
                    pending,
                );
            }
            RelayFrame::ResyncRequired { reason } => {
                let reason = sanitize_remote_error(&reason);
                let display_reason = reason.clone();
                self.store
                    .mutate_host(&self.alias, |host| {
                        host.state = FleetHostState::Degraded;
                        host.error = Some(reason);
                    })
                    .await;
                // The relay's local transition subscription is gone. A full
                // snapshot can repair current state but cannot restore future
                // push events; reconnect the relay process instead.
                return Err(format!("relay stream requires reconnect: {display_reason}"));
            }
            RelayFrame::Hello { .. } => return Err("relay sent a duplicate hello frame".into()),
        }
        Ok(())
    }

    /// A whole snapshot from the relay, as sent or rebuilt from a delta.
    async fn apply_snapshot(
        &self,
        request_id: String,
        snapshot: RemoteSnapshot,
        trusted_hubs: Option<Vec<NodeId>>,
        connected: &mut Connected,
        pending: &mut HashMap<String, PendingRequest>,
    ) -> Result<(), String> {
        let observed = snapshot.observed_at;
        let revision = snapshot.revision;
        let current = self.store.host_snapshot(&self.alias).await;
        let changed = current
            .as_ref()
            .and_then(|host| host.remote.as_ref())
            .is_none_or(|remote| remote_payload_changed(remote, &snapshot));
        let held = current
            .as_ref()
            .and_then(|host| host.remote.as_ref())
            .map_or(revision, |remote| remote.revision.max(revision));
        let behind = connected.auto_snapshot.behind(held);
        let mut live = None;
        let update = |host: &mut FleetHostSnapshot| {
            // Never regress a newer transition that raced a slow
            // full scan. Pane/session inventories are still fresh,
            // but agent state and revision remain monotonic.
            let snapshot = merge_remote_snapshot(host.remote.take(), snapshot);
            live = (!behind).then(|| {
                let agents = snapshot.agents.iter();
                agents
                    .filter(|agent| agent.state != tend::AgentState::Stopped)
                    .map(|agent| agent.session_id.clone())
                    .collect::<HashSet<_>>()
            });
            host.remote = Some(snapshot);
            (host.state, host.error) = if behind {
                (FleetHostState::Degraded, Some(REMOTE_AHEAD.into()))
            } else {
                (FleetHostState::Online, None)
            };
            host.last_seen_at = Some(observed);
            host.received_at = Some(OffsetDateTime::now_utc());
            if let Some(hubs) = trusted_hubs {
                host.trusted_hubs = hubs;
            }
        };
        if changed {
            connected.decision_reuse.invalidate();
            self.store.mutate_host(&self.alias, update).await;
        } else {
            self.store.mutate_host_silent(&self.alias, update).await;
        }
        connected.decision_reuse.observed(live, Instant::now());
        if let Some(request) = pending.remove(&request_id) {
            match request.reply {
                PendingReply::Refresh(reply) | PendingReply::Command(reply) => {
                    let _ = reply.send(Ok(FleetCommandResult::accepted(format!(
                        "refreshed revision {revision}"
                    ))));
                }
            }
        }
        let trailing = connected
            .auto_snapshot
            .applied(&request_id, held, Instant::now());
        send_auto_snapshot(connected, trailing).await?;
        Ok(())
    }

    async fn record_disconnect(&self, error: &str) {
        let error = sanitize_remote_error(error);
        let state = classify_error(&error);
        self.store
            .mutate_host(&self.alias, |host| {
                host.state = state;
                host.error = Some(error);
                // Deliberately retain `remote`: callers see the last-known
                // snapshot with stale/offline metadata instead of a false
                // empty fleet.
            })
            .await;
    }
}

struct Connected {
    child: RelayChild,
    stdin: ChildStdin,
    reader: BufReader<tokio::process::ChildStdout>,
    stderr: StderrTail,
    hello: RelayHello,
    last_frame: Instant,
    /// The decision queue pages read over this connection (`if_unchanged`).
    decision_queues: DecisionQueueCache,
    /// Shares one decision queue read among callers polling the same page.
    decision_reuse: DecisionQueueReuse,
    /// Filtered decision queue reads about to leave as one request.
    decision_batch: decision_batch::DecisionBatcher,
    /// Coalesces the snapshots the manager asks for on its own.
    auto_snapshot: AutoSnapshot,
    /// The snapshots this connection sent lately, as sent, for the relay to
    /// answer the next with only its changes.
    snapshots: SnapshotBases,
}

impl Connected {
    /// A `snapshot` request: one that takes the changes from the newest
    /// snapshot held when the relay offers them.
    fn snapshot_request(&self, request_id: String) -> RelayRequest {
        let delta = self
            .hello
            .capabilities
            .iter()
            .any(|capability| capability == tend::fleet::FLEET_SNAPSHOT_DELTA_CAPABILITY);
        RelayRequest::Snapshot {
            request_id,
            delta,
            basis: delta
                .then(|| self.snapshots.latest().map(str::to_owned))
                .flatten(),
        }
    }
}

/// The relay's result for one request; a decision queue read's goes through
/// the connection's caches.
fn complete_result(
    request_id: &str,
    result: FleetCommandResult,
    connected: &mut Connected,
    pending: &mut HashMap<String, PendingRequest>,
) {
    let result = sanitize_command_result(result);
    let Some(mut request) = pending.remove(request_id) else {
        // It may be a write that timed out here and landed only now.
        connected.decision_reuse.invalidate();
        return;
    };
    if request.changes_queue {
        connected.decision_reuse.invalidate();
    }
    let result = match request.decision_queue.take() {
        Some(read) => {
            let (limit, epoch) = (read.limit, read.epoch);
            let result = resolve_decision_queue_reply(&mut connected.decision_queues, read, result);
            connected.decision_reuse.answered(
                limit,
                request_id,
                epoch,
                result
                    .as_ref()
                    .ok()
                    .filter(|result| result.accepted)
                    .and_then(|result| result.decision_queue.as_deref()),
                Instant::now(),
            );
            result
        }
        None => Ok(result),
    };
    request.finish(result);
}

/// The relay's error for one request, or for the background snapshot.
fn complete_error(
    alias: &str,
    request_id: &str,
    code: &str,
    message: &str,
    connected: &mut Connected,
    pending: &mut HashMap<String, PendingRequest>,
) {
    let code = sanitize_remote_error(code);
    let message = sanitize_remote_error(message);
    if let Some(request) = pending.remove(request_id) {
        // A write that failed may still have changed something.
        if request.changes_queue {
            connected.decision_reuse.invalidate();
        }
        // A send's definite refusal keeps its type: the code leads the
        // error, where a dashboard reads it.
        request.fail(
            match tend::collaboration::refusal::SendRefusal::from_relay_code(&code) {
                Some(refusal) => refusal.fleet_error(&message),
                None => format!("remote {code}: {message}"),
            },
        );
    } else if connected.auto_snapshot.failed(request_id, Instant::now()) {
        tracing::warn!(host = %alias, %code, %message, "background snapshot failed");
    } else {
        connected.decision_reuse.invalidate();
        tracing::warn!(host = %alias, %code, %message, "unmatched relay error");
    }
}

/// Cancel safe: `partial` keeps an unfinished frame for the next call.
async fn read_relay_line(
    reader: &mut BufReader<tokio::process::ChildStdout>,
    partial: &mut Vec<u8>,
    line: &mut String,
) -> std::io::Result<usize> {
    read_bounded_line_resumable(reader, partial, line, FLEET_MAX_FRAME_BYTES).await
}

/// After an error the stream may end inside a frame, so the caller must drop
/// the connection.
async fn send_request(stdin: &mut ChildStdin, request: &RelayRequest) -> Result<(), String> {
    let mut bytes = serde_json::to_vec(request).map_err(|error| error.to_string())?;
    if bytes.len() > FLEET_MAX_FRAME_BYTES {
        return Err(format!(
            "relay request exceeds {FLEET_MAX_FRAME_BYTES} bytes"
        ));
    }
    bytes.push(b'\n');
    write_relay_frame(stdin, &bytes, RELAY_WRITE_TIMEOUT).await
}

async fn write_relay_frame<W>(writer: &mut W, frame: &[u8], timeout: Duration) -> Result<(), String>
where
    W: AsyncWrite + Unpin,
{
    tokio::time::timeout(timeout, async {
        writer.write_all(frame).await?;
        writer.flush().await
    })
    .await
    .map_err(|_| format!("relay request write timed out after {timeout:?}"))?
    .map_err(|error| error.to_string())
}

/// Send the background snapshot [`AutoSnapshot`] asked for, if any.
async fn send_auto_snapshot(connected: &mut Connected, id: Option<String>) -> Result<(), String> {
    match id {
        Some(request_id) => {
            let request = connected.snapshot_request(request_id);
            connected.send(&request).await
        }
        None => Ok(()),
    }
}

fn request_id() -> String {
    Uuid::new_v4().to_string()
}

fn expire_pending(pending: &mut HashMap<String, PendingRequest>, now: Instant, timeout_secs: u64) {
    let expired = pending
        .iter()
        .filter_map(|(id, request)| (request.deadline <= now).then_some(id.clone()))
        .collect::<Vec<_>>();
    for id in expired {
        if let Some(request) = pending.remove(&id) {
            request.fail(format!(
                "remote command timed out after {timeout_secs} seconds"
            ));
        }
    }
}

fn classify_error(error: &str) -> FleetHostState {
    let lower = error.to_ascii_lowercase();
    if lower.contains("permission denied")
        || lower.contains("host key verification failed")
        || lower.contains("remote host identification has changed")
    {
        FleetHostState::AuthFailed
    } else if lower.contains("protocol mismatch") {
        FleetHostState::VersionSkew
    } else {
        FleetHostState::Offline
    }
}

fn sanitize_remote_error(error: &str) -> String {
    let mut clean = sanitize_terminal_text(error);
    if clean.len() > FLEET_MAX_DIAGNOSTIC_BYTES {
        let mut boundary = FLEET_MAX_DIAGNOSTIC_BYTES;
        while !clean.is_char_boundary(boundary) {
            boundary -= 1;
        }
        clean.truncate(boundary);
        clean.push('…');
    }
    clean.trim().to_string()
}

fn sanitize_command_result(mut result: FleetCommandResult) -> FleetCommandResult {
    result.message = result
        .message
        .map(|message| sanitize_remote_error(&message));
    result.capture = result.capture.map(sanitize_capture_text);
    result.capture_raw_base64 = result
        .capture_raw_base64
        .and_then(sanitize_raw_capture_base64);
    if let Some(window) = &mut result.window_capture {
        for pane in &mut window.panes {
            pane.text = pane.text.take().map(sanitize_capture_text);
        }
    }
    // Command streams keep their full (already bounded) length: `--json`
    // output must stay parseable, so only terminal controls are removed.
    result.command_stdout = result
        .command_stdout
        .map(|text| sanitize_terminal_text(&text));
    result.command_stderr = result
        .command_stderr
        .map(|text| sanitize_terminal_text(&text));
    result
}

fn merge_remote_snapshot(
    current: Option<tend::fleet::RemoteSnapshot>,
    mut snapshot: tend::fleet::RemoteSnapshot,
) -> tend::fleet::RemoteSnapshot {
    let Some(current) = current.filter(|current| current.revision > snapshot.revision) else {
        return snapshot;
    };
    for current_agent in current.agents {
        if let Some(agent) = snapshot.agents.iter_mut().find(|agent| {
            agent.kind == current_agent.kind && agent.session_id == current_agent.session_id
        }) {
            *agent = current_agent;
        } else {
            snapshot.agents.push(current_agent);
        }
    }
    snapshot.revision = current.revision;
    snapshot.observed_at = snapshot.observed_at.max(current.observed_at);
    snapshot
}

fn deterministic_jitter(alias: &str, base: Duration) -> Duration {
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    alias.hash(&mut hasher);
    let max_ms = u64::try_from(base.as_millis()).unwrap_or(u64::MAX) / 4 + 1;
    Duration::from_millis(hasher.finish() % max_ms)
}

fn audit_operation(host: &str, operation: &str, body_bytes: usize) {
    tracing::info!(
        fleet_host = host,
        fleet_operation = operation,
        body_bytes,
        "fleet control request"
    );
}

/// Refuse a Fleet inbox claim before any frame reaches a relay that does not
/// bound it: such a relay claims the whole remote inbox and then returns only
/// part of it, leaving the rest claimed but never shown. Read-only mailbox
/// listing is unaffected.
fn unbounded_claim_refusal(
    alias: &str,
    hello: &RelayHello,
    operation: &FleetOperation,
) -> Option<String> {
    (matches!(operation, FleetOperation::CollaborationClaim { .. })
        && !hello
            .capabilities
            .iter()
            .any(|capability| capability == FLEET_BOUNDED_CLAIM_CAPABILITY))
    .then(|| {
        format!(
            "host '{alias}' runs a tend relay that claims its whole inbox but returns only part of it; upgrade tend on that host before claiming over Fleet"
        )
    })
}

#[cfg(test)]
mod relay_io_tests {
    use super::*;
    use tokio::io::AsyncBufReadExt;

    const RELAY_HEAD: &str = "TENDD_TEST_RELAY_HEAD";
    const RELAY_TAIL: &str = "TENDD_TEST_RELAY_TAIL";
    /// The line after which the child's output is its own, not the harness's.
    const RELAY_READY: &str = "tendd-test-relay-ready";

    /// Not a test of its own: the relay
    /// `a_relay_frame_split_around_a_command_is_still_applied` runs. This
    /// binary rather than a shell, which on Windows would re-parse the JSON.
    #[test]
    fn split_frame_relay_child() {
        use std::io::{BufRead, Write};

        let (Ok(head), Ok(tail)) = (std::env::var(RELAY_HEAD), std::env::var(RELAY_TAIL)) else {
            return;
        };
        let mut stdin = std::io::stdin().lock();
        let mut stdout = std::io::stdout().lock();
        // The harness leaves its `test … ` line unfinished.
        write!(stdout, "\n{RELAY_READY}\n{head}").unwrap();
        stdout.flush().unwrap();
        // The tail follows the second request: the initial scan is the first,
        // the test's command the second.
        for _ in 0..2 {
            assert_ne!(stdin.read_line(&mut String::new()).unwrap(), 0);
        }
        writeln!(stdout, "{tail}").unwrap();
        stdout.flush().unwrap();
        // Stay connected until the parent goes away.
        std::io::copy(&mut stdin, &mut std::io::sink()).unwrap();
    }

    /// Runs `split_frame_relay_child` until its `head` is buffered, unread, in
    /// the returned reader.
    async fn spawn_split_frame_relay(
        head: &str,
        tail: &str,
    ) -> (
        tokio::process::Child,
        BufReader<tokio::process::ChildStdout>,
    ) {
        // One test thread: the harness then prints nothing while the child runs.
        let mut child = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "fleet_manager::relay_io_tests::split_frame_relay_child",
                "--nocapture",
                "--test-threads=1",
            ])
            .env(RELAY_HEAD, head)
            .env(RELAY_TAIL, tail)
            .kill_on_drop(true)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut reader = BufReader::new(child.stdout.take().unwrap());
        tokio::time::timeout(Duration::from_secs(30), async {
            let mut line = String::new();
            while line.trim_end() != RELAY_READY {
                line.clear();
                let read = reader.read_line(&mut line).await.unwrap();
                assert_ne!(read, 0, "the relay child ended before it was ready");
            }
            // Buffered, not consumed: the connection reads the head itself.
            let buffered = reader.fill_buf().await.unwrap();
            assert_eq!(std::str::from_utf8(buffered).unwrap(), head);
        })
        .await
        .expect("the relay child sends the head");
        (child, reader)
    }

    #[test]
    fn an_unanswered_shared_connection_is_passed_by_once() {
        let own = SshRoute::Configured.after(HANDSHAKE_TIMED_OUT);
        assert_eq!(own, SshRoute::Own);
        assert!(own.ssh_args().contains(&"ControlPath=none"));
        assert_eq!(own.after(HANDSHAKE_TIMED_OUT), SshRoute::Configured);
        assert_eq!(own.after("Permission denied"), SshRoute::Configured);
        assert_eq!(
            SshRoute::Configured.after("Permission denied"),
            SshRoute::Configured
        );
    }

    #[tokio::test]
    async fn a_command_whose_caller_gave_up_is_not_run_later() {
        let (commands, mut receiver) = mpsc::channel(4);
        let command = |operation| {
            let (reply, answer) = oneshot::channel();
            let command = HostCommand {
                expected_node: None,
                operation,
                answer_by: Instant::now() + Duration::from_secs(60),
                reply,
            };
            (command, answer)
        };
        let (abandoned, answer) = command(FleetOperation::Refresh);
        drop(answer);
        let (waiting, _answer) = command(FleetOperation::Connect);
        commands.try_send(abandoned).ok().unwrap();
        commands.try_send(waiting).ok().unwrap();
        let next = next_command(&mut receiver).await.unwrap();
        assert!(matches!(next.operation, FleetOperation::Connect));
    }

    #[tokio::test]
    async fn a_blocked_relay_write_times_out() {
        // The peer stays open but never reads.
        let (mut writer, _peer) = tokio::io::duplex(4);
        let write = write_relay_frame(&mut writer, b"12345678\n", Duration::from_millis(20));
        let error = tokio::time::timeout(Duration::from_secs(5), write)
            .await
            .expect("the write is bounded")
            .unwrap_err();
        assert!(error.contains("write timed out"), "{error}");
    }

    #[tokio::test]
    async fn a_relay_frame_split_around_a_command_is_still_applied() {
        let (commands, receiver) = mpsc::channel(1);
        let (_stop, shutdown) = broadcast::channel(1);
        let mut task = HostTask {
            alias: "dev".into(),
            config: FleetHostConfig::default(),
            fleet: FleetConfig {
                refresh_secs: 3600,
                keepalive_secs: 3600,
                ..FleetConfig::default()
            },
            store: Arc::new(FleetStore::new()),
            permits: Arc::new(Semaphore::new(1)),
            node_registry: Arc::default(),
            commands: receiver,
            shutdown,
        };
        task.store
            .upsert_host(base_host("dev", &task.config, true))
            .await;
        let mut updates = task.store.subscribe();

        let frame = serde_json::to_string(&RelayFrame::Keepalive {
            revision: 0,
            observed_at: OffsetDateTime::now_utc(),
            mailbox_revision: Some(7),
        })
        .unwrap();
        let (head, tail) = frame.split_at(frame.len() / 2);
        let (mut child, reader) = spawn_split_frame_relay(head, tail).await;
        let connected = Connected {
            stdin: child.stdin.take().unwrap(),
            reader,
            child: child.into(),
            stderr: StderrTail::read(tokio::io::empty()),
            hello: RelayHello {
                fleet_protocol: FLEET_PROTOCOL_VERSION,
                min_fleet_protocol: FLEET_PROTOCOL_VERSION,
                node_id: NodeId::generate(),
                hostname: "remote".into(),
                os: "linux".into(),
                arch: "x86_64".into(),
                tend_version: "0.0.0".into(),
                capabilities: Vec::new(),
                daemon_generation: None,
                boot_id: "boot".into(),
                backends: Vec::new(),
                server_time: OffsetDateTime::now_utc(),
                trusted_hubs: Vec::new(),
            },
            last_frame: Instant::now(),
            decision_queues: HashMap::new(),
            decision_reuse: DecisionQueueReuse::default(),
            decision_batch: decision_batch::DecisionBatcher::default(),
            auto_snapshot: AutoSnapshot::new(Duration::from_secs(10)),
            snapshots: SnapshotBases::default(),
        };
        let mut served = tokio::spawn(async move {
            let mut desired = true;
            task.serve_connection(connected, &mut desired).await
        });

        // Let the loop consume the head, then cancel that read.
        tokio::time::sleep(Duration::from_millis(200)).await;
        let (reply, _refreshed) = oneshot::channel();
        let command = HostCommand {
            expected_node: None,
            operation: FleetOperation::Refresh,
            answer_by: Instant::now() + Duration::from_secs(60),
            reply,
        };
        assert!(commands.send(command).await.is_ok());

        let mailbox = tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                let update = tokio::select! {
                    // First, so a dropped connection reports its own error.
                    biased;
                    ended = &mut served => panic!("the connection ended: {ended:?}"),
                    update = updates.recv() => update.unwrap(),
                };
                if let Some(revision) = update.mailbox_revision {
                    break revision;
                }
            }
        })
        .await
        .expect("the split frame is applied");
        assert_eq!(mailbox, 7);
        assert!(!served.is_finished());
        served.abort();
        // Drops the connection, which kills the child.
        assert!(served.await.unwrap_err().is_cancelled());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn queue_reply(
        queue: &tend::decision_queue::PendingQueue,
        if_unchanged: Option<&str>,
    ) -> FleetCommandResult {
        // As a relay sends it: through the wire.
        let result = FleetCommandResult::decision_queue_since(queue.clone(), if_unchanged);
        serde_json::from_value(serde_json::to_value(result).unwrap()).unwrap()
    }

    /// A read of `limit` sent and answered at once.
    fn resolve_page(
        cache: &mut DecisionQueueCache,
        limit: impl Into<DecisionPage>,
        result: FleetCommandResult,
    ) -> Result<FleetCommandResult, String> {
        let read = DecisionQueueRead::of(cache, limit);
        resolve_decision_queue_reply(cache, read, result)
    }

    fn pending_read(
        epoch: u64,
    ) -> (
        PendingRequest,
        oneshot::Receiver<Result<FleetCommandResult, String>>,
    ) {
        let (reply, response) = oneshot::channel();
        let mut request = PendingRequest::new(PendingReply::Command(reply), Duration::from_secs(5));
        request.decision_queue = Some(DecisionQueueRead {
            limit: 100.into(),
            sent: None,
            epoch,
        });
        (request, response)
    }

    /// One read answered: sent, then the host's queue arrives.
    fn read_and_answer(
        reuse: &mut DecisionQueueReuse,
        pending: &mut HashMap<String, PendingRequest>,
        id: &str,
        queue: &tend::decision_queue::PendingQueue,
        now: Instant,
    ) {
        let epoch = reuse.epoch;
        let (request, _response) = pending_read(epoch);
        pending.insert(id.into(), request);
        reuse.sent(100, id.into());
        pending.remove(id);
        reuse.answered(100, id, epoch, Some(queue), now);
    }

    #[test]
    fn a_page_read_within_the_reuse_window_answers_the_next_reads() {
        let mut reuse = DecisionQueueReuse::default();
        let mut pending = HashMap::new();
        let queue = tend::decision_queue::assemble_queue(&[], &[], Vec::new(), 100);
        let now = Instant::now();
        assert!(matches!(
            reuse.serve(100, &pending, now),
            DecisionQueueServe::Read
        ));
        read_and_answer(&mut reuse, &mut pending, "r1", &queue, now);
        assert!(matches!(
            reuse.serve(100, &pending, now + Duration::from_secs(9)),
            DecisionQueueServe::Fresh(kept) if *kept == queue
        ));
        // The whole (empty) queue answers any other page too.
        assert!(matches!(
            reuse.serve(500, &pending, now),
            DecisionQueueServe::Fresh(kept) if *kept == queue
        ));
        // But a read without (a paired device's) or with only external
        // cards, of this limit or another, is its own: never answered with
        // the operator's page, whole or not.
        for external in [
            tend::collaboration::ExternalCards::Hide,
            tend::collaboration::ExternalCards::Only,
        ] {
            for limit in [100, 500] {
                let page = DecisionPage { limit, external };
                assert!(matches!(
                    reuse.serve(page, &pending, now),
                    DecisionQueueServe::Read
                ));
            }
        }
        // Past the window the host is asked again.
        assert!(matches!(
            reuse.serve(100, &pending, now + DECISION_QUEUE_REUSE),
            DecisionQueueServe::Read
        ));
    }

    #[test]
    fn a_change_on_the_host_ends_reuse_at_once() {
        let mut reuse = DecisionQueueReuse::default();
        let mut pending = HashMap::new();
        let queue = tend::decision_queue::assemble_queue(&[], &[], Vec::new(), 100);
        let now = Instant::now();
        read_and_answer(&mut reuse, &mut pending, "r1", &queue, now);
        reuse.invalidate();
        assert!(matches!(
            reuse.serve(100, &pending, now),
            DecisionQueueServe::Read
        ));

        // A read that left before a change is answered but not kept: it
        // may predate the change.
        let epoch = reuse.epoch;
        let (request, _response) = pending_read(epoch);
        pending.insert("r2".into(), request);
        reuse.sent(100, "r2".into());
        reuse.invalidate();
        assert!(
            matches!(reuse.serve(100, &pending, now), DecisionQueueServe::Read),
            "a read that left before the change is not joined"
        );
        pending.remove("r2");
        reuse.answered(100, "r2", epoch, Some(&queue), now);
        assert!(
            reuse.fresh.is_empty(),
            "an answer older than the change is not kept"
        );
        assert!(matches!(
            reuse.serve(100, &pending, now),
            DecisionQueueServe::Read
        ));
    }

    #[test]
    fn reads_of_a_page_in_flight_join_it_and_get_its_answer() {
        let mut reuse = DecisionQueueReuse::default();
        let mut pending = HashMap::new();
        let (request, first) = pending_read(reuse.epoch);
        pending.insert("r1".into(), request);
        reuse.sent(100, "r1".into());
        let DecisionQueueServe::Join(id) = reuse.serve(100, &pending, Instant::now()) else {
            panic!("a read of the same page in flight is joined");
        };
        let (reply, follower) = oneshot::channel();
        pending.get_mut(&id).unwrap().followers.push(reply);
        let queue = tend::decision_queue::assemble_queue(&[], &[], Vec::new(), 100);
        pending
            .remove(&id)
            .unwrap()
            .finish(Ok(FleetCommandResult::decision_queue(queue.clone())));
        for mut response in [first, follower] {
            let result = response.try_recv().unwrap().unwrap();
            assert_eq!(result.decision_queue.as_deref(), Some(&queue));
        }
        // A read that is gone (timed out, failed) is never joined.
        reuse.sent(100, "gone".into());
        assert!(matches!(
            reuse.serve(100, &pending, Instant::now()),
            DecisionQueueServe::Read
        ));
    }

    #[test]
    fn a_failed_read_fails_its_followers_too() {
        let (request, mut first) = pending_read(0);
        let (reply, mut follower) = oneshot::channel();
        let mut request = request;
        request.followers.push(reply);
        request.fail("remote command timed out after 7 seconds".into());
        for response in [&mut first, &mut follower] {
            assert_eq!(
                response.try_recv().unwrap().unwrap_err(),
                "remote command timed out after 7 seconds"
            );
        }
    }

    #[test]
    fn only_reads_leave_the_kept_queue_standing() {
        assert!(!may_change_decision_queue(&FleetOperation::DecisionQueue {
            limit: 100,
            external: tend::collaboration::ExternalCards::Include,
        }));
        assert!(!may_change_decision_queue(&FleetOperation::Refresh));
        assert!(!may_change_decision_queue(
            &FleetOperation::DecisionHistory {
                limit: 10,
                include_closures: false,
                hide_external: false,
            }
        ));
        assert!(may_change_decision_queue(&FleetOperation::WorkCommand {
            args: vec!["done".into()],
            stdin: None,
        }));
    }

    /// The caller mix seen live, over five quiet minutes: Home rebuilds
    /// (2s reuse) and `/api/decisions` polls from a few clients, about one
    /// limit-100 read every 2.3s, plus push's limit-500 read every 15s
    /// (its busiest pace; an idle push sender reads up to 60s apart, see
    /// `tend::dashboard::push::pace`).
    /// `queue(limit)` is the host's answer to a read of that page. Returns
    /// (asks, host reads by page).
    fn observed_caller_mix(
        mut reuse: DecisionQueueReuse,
        queue: impl Fn(usize) -> tend::decision_queue::PendingQueue,
    ) -> (usize, HashMap<usize, usize>) {
        let mut pending = HashMap::new();
        let start = Instant::now();
        let mut reads: HashMap<usize, usize> = HashMap::new();
        let mut asks = 0;
        let mut ms = 0_u64;
        while ms < 300_000 {
            let mut pages = vec![];
            // The relay's keepalive.
            if ms.is_multiple_of(10_000) {
                reuse.heard = Some(start + Duration::from_millis(ms));
            }
            // The periodic snapshot (`refresh_secs`), in which "s" is live.
            if ms.is_multiple_of(15_000) {
                see_live(&mut reuse, &["s"], start + Duration::from_millis(ms));
            }
            if ms.is_multiple_of(2_300) {
                pages.push(100);
            }
            if ms.is_multiple_of(15_000) {
                pages.push(500);
            }
            for limit in pages {
                asks += 1;
                let now = start + Duration::from_millis(ms);
                match reuse.serve(limit, &pending, now) {
                    DecisionQueueServe::Read => {
                        *reads.entry(limit).or_default() += 1;
                        let id = format!("r{asks}");
                        let epoch = reuse.epoch;
                        let (request, _response) = pending_read(epoch);
                        pending.insert(id.clone(), request);
                        reuse.sent(limit, id.clone());
                        pending.remove(&id);
                        reuse.answered(limit, &id, epoch, Some(&queue(limit)), now);
                    }
                    // Whatever answers, it is what this page's read returns.
                    DecisionQueueServe::Fresh(kept) => assert_eq!(*kept, queue(limit)),
                    DecisionQueueServe::Join(_) => unreachable!("reads answer at once here"),
                }
            }
            ms += 100;
        }
        (asks, reads)
    }

    fn local_command(
        operation: FleetOperation,
    ) -> (
        HostCommand,
        oneshot::Receiver<Result<FleetCommandResult, String>>,
    ) {
        let (reply, response) = oneshot::channel();
        (
            HostCommand {
                expected_node: None,
                operation,
                answer_by: Instant::now() + Duration::from_secs(60),
                reply,
            },
            response,
        )
    }

    fn local_queue_read(
        limit: usize,
    ) -> (
        HostCommand,
        oneshot::Receiver<Result<FleetCommandResult, String>>,
    ) {
        local_command(FleetOperation::DecisionQueue {
            limit,
            external: tend::collaboration::ExternalCards::Include,
        })
    }

    /// Serve `reads` against a host whose answer to a read of a page is
    /// `queue(page)`; the pages the daemon was asked for.
    async fn serve_counting(
        reads: Vec<(usize, CommandReply)>,
        queue: impl Fn(usize) -> Result<tend::decision_queue::PendingQueue, String>,
    ) -> Vec<usize> {
        let asked = std::sync::Mutex::new(Vec::new());
        let made = serve_local_decision_reads(reads, |limit| {
            asked.lock().unwrap().push(limit);
            let answer = queue(limit);
            async move { answer }
        })
        .await;
        let asked = asked.into_inner().unwrap();
        assert_eq!(made, asked.len());
        asked
    }

    /// A read without (a paired device's) or with only external cards is
    /// never taken into a shared read: it waits as the next command, and
    /// is never a shared read's first.
    #[tokio::test]
    async fn a_filtered_local_decision_read_is_never_shared() {
        for external in [
            tend::collaboration::ExternalCards::Hide,
            tend::collaboration::ExternalCards::Only,
            tend::collaboration::ExternalCards::Ordinary,
        ] {
            let (tx, mut rx) = mpsc::channel(8);
            let (first, _first_reply) = local_queue_read(100);
            let (filtered, _filtered_reply) = local_command(FleetOperation::DecisionQueue {
                limit: 100,
                external,
            });
            assert!(!is_local_decision_read(&filtered));
            tx.send(filtered).await.unwrap();
            let (later, _later_reply) = local_queue_read(100);
            tx.send(later).await.unwrap();
            let (reads, held) = take_local_decision_reads(first, &mut rx);
            assert_eq!(reads.len(), 1);
            assert!(matches!(
                held.map(|command| command.operation),
                Some(FleetOperation::DecisionQueue { external: held, .. }) if held == external
            ));
        }
    }

    /// Home's limit-100 and push's limit-500 reads queued together on the
    /// local host: one daemon read answers all of them while the queue is
    /// whole, and a command queued between reads keeps them apart.
    #[tokio::test]
    async fn queued_local_decision_reads_share_one_read() {
        let (tx, mut rx) = mpsc::channel(8);
        let (first, first_reply) = local_queue_read(100);
        let mut replies = vec![first_reply];
        for limit in [500, 100, 0] {
            let (command, reply) = local_queue_read(limit);
            tx.send(command).await.unwrap();
            replies.push(reply);
        }
        let (write, _write_reply) = local_command(FleetOperation::WorkCommand {
            args: vec!["done".into()],
            stdin: None,
        });
        tx.send(write).await.unwrap();
        let (behind, _behind_reply) = local_queue_read(100);
        tx.send(behind).await.unwrap();

        let (reads, held) = take_local_decision_reads(first, &mut rx);
        assert_eq!(reads.len(), 4);
        assert!(matches!(
            held.map(|command| command.operation),
            Some(FleetOperation::WorkCommand { .. })
        ));
        // The read queued after the write is not taken: it must see it.
        assert!(matches!(
            rx.try_recv().map(|command| command.operation),
            Ok(FleetOperation::DecisionQueue { limit: 100, .. })
        ));

        let whole = tend::decision_queue::assemble_queue(&[], &[], Vec::new(), 500);
        let asked = serve_counting(reads, |_| Ok(whole.clone())).await;
        assert_eq!(asked, [500], "one read for four callers");
        for mut reply in replies {
            let result = reply.try_recv().unwrap().unwrap();
            assert_eq!(result.decision_queue.as_deref(), Some(&whole));
        }
    }

    /// A queue cut by a page is read per page; a failed read fails only
    /// the callers of its page.
    #[tokio::test]
    async fn local_reads_of_a_long_queue_keep_their_own_pages() {
        let page_of = |limit| {
            let mut queue = tend::decision_queue::assemble_queue(&[], &[], Vec::new(), limit);
            queue.truncated = true;
            queue
        };
        let mut reads = Vec::new();
        let mut replies = Vec::new();
        for limit in [100, 500, 100] {
            let (command, reply) = local_queue_read(limit);
            let FleetOperation::DecisionQueue { limit, .. } = command.operation else {
                unreachable!()
            };
            reads.push((limit, command.reply));
            replies.push((limit, reply));
        }
        let asked = serve_counting(reads, |limit| Ok(page_of(limit))).await;
        assert_eq!(asked, [500, 100]);
        for (limit, mut reply) in replies {
            let result = reply.try_recv().unwrap().unwrap();
            assert_eq!(result.decision_queue.as_deref(), Some(&page_of(limit)));
        }

        let (a, mut a_reply) = local_queue_read(500);
        let (b, mut b_reply) = local_queue_read(100);
        let reads = vec![(500, a.reply), (100, b.reply)];
        let asked = serve_counting(reads, |limit| {
            if limit == 500 {
                Err("daemon busy".into())
            } else {
                Ok(page_of(limit))
            }
        })
        .await;
        assert_eq!(asked, [500, 100], "an error answers no other page");
        assert_eq!(a_reply.try_recv().unwrap().unwrap_err(), "daemon busy");
        assert!(b_reply.try_recv().unwrap().is_ok());
    }

    /// A read meant for a remote relay is never taken into a local batch.
    #[test]
    fn a_relay_bound_read_ends_the_local_batch() {
        let (_tx, mut rx) = mpsc::channel::<HostCommand>(1);
        let (mut remote, _reply) = local_queue_read(100);
        remote.expected_node = Some(NodeId::generate());
        let (reads, held) = take_local_decision_reads(remote, &mut rx);
        assert!(reads.is_empty());
        assert!(held.is_some_and(|command| command.expected_node.is_some()));
    }

    /// A quiet host with a short queue: the limit-500 polls ride the
    /// limit-100 page (before cross-page reuse: 27 + 20 reads).
    #[test]
    fn the_observed_caller_mix_reads_the_host_once_per_window() {
        let short = |limit| tend::decision_queue::assemble_queue(&[], &[], Vec::new(), limit);
        let (asks, reads) = observed_caller_mix(DecisionQueueReuse::default(), short);
        assert_eq!(asks, 131 + 20);
        let total: usize = reads.values().sum();
        eprintln!("caller mix: {asks} asks, {total} host reads {reads:?}");
        // Any page read covers both for the window: reads are 10s apart
        // (27 here, 3 of them limit-500 polls that found the window ended).
        assert!(total <= 28, "{total} host reads for {asks} asks: {reads:?}");
        assert!(reads.get(&500).copied().unwrap_or(0) <= 3, "{reads:?}");
    }

    /// Reuse over a relay that signals every stored change.
    fn signalled_reuse() -> DecisionQueueReuse {
        DecisionQueueReuse::for_relay(&["mailbox_watch".into(), "fleet_decision_events_v1".into()])
    }

    fn queue_of(fields: serde_json::Value) -> tend::decision_queue::PendingQueue {
        serde_json::from_value(fields).unwrap()
    }

    fn review_queue(summary: &str) -> tend::decision_queue::PendingQueue {
        queue_of(serde_json::json!({"items": [{
            "kind": "review", "id": "r", "target": {"kind": "session", "session_id": "s"},
            "generation": 1, "summary": summary, "requested_at": "2026-12-14T00:00:00Z",
            "requested_by": {"kind": "agent"},
        }]}))
    }

    /// `queue` read for page 100 at `now`, over a relay heard from then.
    fn answer_at(
        reuse: &mut DecisionQueueReuse,
        queue: &tend::decision_queue::PendingQueue,
        now: Instant,
    ) {
        reuse.heard = Some(now);
        reuse.answered(100, "r", reuse.epoch, Some(queue), now);
    }

    /// Reads that find `queue` unchanged until its window stops growing; when
    /// the last was answered.
    fn settle(
        reuse: &mut DecisionQueueReuse,
        queue: &tend::decision_queue::PendingQueue,
    ) -> Instant {
        let mut now = Instant::now();
        for wait in [0, 10, 20, 30] {
            now += Duration::from_secs(wait);
            answer_at(reuse, queue, now);
        }
        now
    }

    /// Whether page 100 is answered from the kept read `secs` after `at`,
    /// over a relay still heard from.
    fn kept_after(reuse: &mut DecisionQueueReuse, at: Instant, secs: u64) -> bool {
        let now = at + Duration::from_secs(secs);
        reuse.heard = Some(now);
        matches!(
            reuse.serve(100, &HashMap::new(), now),
            DecisionQueueServe::Fresh(_)
        )
    }

    #[test]
    fn a_stable_signalled_queue_is_read_less_than_half_as_often() {
        let total = |reuse| {
            let (_, reads) = observed_caller_mix(reuse, |_| review_queue("same"));
            reads.values().sum::<usize>()
        };
        let legacy = total(DecisionQueueReuse::default());
        let signalled = total(signalled_reuse());
        assert!(legacy >= 27, "{legacy} host reads in five minutes");
        // 0s, 11.5s and 32.2s, then one for each 30s.
        assert_eq!(signalled, 11, "against {legacy}");
    }

    #[test]
    fn a_window_grows_only_as_reads_find_the_queue_unchanged() {
        let mut reuse = signalled_reuse();
        let queue = review_queue("same");
        let mut now = Instant::now();
        for window in [10, 20, 30, 30] {
            answer_at(&mut reuse, &queue, now);
            assert!(kept_after(&mut reuse, now, window - 1), "{window}");
            assert!(!kept_after(&mut reuse, now, window), "{window}");
            now += Duration::from_secs(window);
        }
        // Changed without a signal: back to the short window.
        answer_at(&mut reuse, &review_queue("other"), now);
        assert!(!kept_after(&mut reuse, now, 10));
    }

    #[test]
    fn a_relay_without_every_signal_keeps_the_short_window() {
        for capabilities in [
            vec![],
            vec!["mailbox_watch".to_owned()],
            vec!["fleet_decision_events_v1".to_owned()],
        ] {
            let mut reuse = DecisionQueueReuse::for_relay(&capabilities);
            let at = settle(&mut reuse, &review_queue("same"));
            assert!(kept_after(&mut reuse, at, 9), "{capabilities:?}");
            assert!(!kept_after(&mut reuse, at, 10), "{capabilities:?}");
        }
    }

    #[test]
    fn a_quiet_relay_keeps_the_short_window() {
        let mut reuse = signalled_reuse();
        let at = settle(&mut reuse, &review_queue("same"));
        let serve = |secs| {
            matches!(
                reuse.serve(100, &HashMap::new(), at + Duration::from_secs(secs)),
                DecisionQueueServe::Fresh(_)
            )
        };
        assert!(serve(15));
        assert!(!serve(16), "nothing heard since the read");
    }

    #[test]
    fn a_queue_that_changes_without_a_signal_keeps_the_short_window() {
        let at = "2026-12-14T00:00:00Z";
        for fields in [
            serde_json::json!({"items": [], "truncated": true}),
            serde_json::json!({"items": [], "unavailable": ["review items: closed"]}),
            serde_json::json!({"items": [], "unanswerable_count": 1}),
            serde_json::json!({"items": [], "turn_people": {"unit:s": ["someone"]}}),
            serde_json::json!({"items": [{
                "kind": "human_request", "request_id": "q", "body": "which?",
                "from_session_id": "s", "from_pane": "%1", "created_at": at,
            }]}),
            serde_json::json!({"items": [{
                "kind": "agent_waiting", "session_id": "s", "agent_kind": "codex",
                "state": "waiting_input", "since": at,
            }]}),
        ] {
            let mut reuse = signalled_reuse();
            let last = settle(&mut reuse, &queue_of(fields.clone()));
            assert!(kept_after(&mut reuse, last, 9), "{fields}");
            assert!(!kept_after(&mut reuse, last, 10), "{fields}");
        }
    }

    #[test]
    fn a_filtered_page_earns_its_own_window() {
        use tend::collaboration::ExternalCards::{Hide, Only, Ordinary};
        let mut reuse = signalled_reuse();
        let queue = review_queue("same");
        let at = settle(&mut reuse, &queue);
        let last = at + Duration::from_secs(10);
        reuse.heard = Some(last + Duration::from_secs(10));
        for external in [Hide, Only, Ordinary] {
            let page = DecisionPage {
                limit: 100,
                external,
            };
            let fresh = |reuse: &DecisionQueueReuse, secs| {
                matches!(
                    reuse.serve(page, &HashMap::new(), last + Duration::from_secs(secs)),
                    DecisionQueueServe::Fresh(_)
                )
            };
            assert!(!fresh(&reuse, 0), "{external:?}");
            reuse.answered(page, "f", reuse.epoch, Some(&queue), last);
            assert!(fresh(&reuse, 9), "{external:?}");
            assert!(!fresh(&reuse, 10), "{external:?}");
        }
        assert!(kept_after(&mut reuse, at, 29));
    }

    /// A snapshot applied at `now` in which exactly `sessions` are live.
    fn see_live(reuse: &mut DecisionQueueReuse, sessions: &[&str], now: Instant) {
        let live = sessions.iter().map(|&session| session.to_owned()).collect();
        reuse.observed(Some(live), now);
    }

    /// A question or approval by session "s", with `fields` over it.
    fn request_item(id: &str, fields: &serde_json::Value) -> serde_json::Value {
        let mut item = serde_json::json!({
            "kind": "human_request", "request_id": id, "body": "which?",
            "from_session_id": "s", "from_pane": "%1",
            "created_at": "2026-12-14T00:00:00Z", "attention": "decide",
        });
        for (key, value) in fields.as_object().unwrap() {
            item[key] = value.clone();
        }
        item
    }

    /// The review of [`review_queue`] with `items` before it.
    fn mixed_queue(items: Vec<serde_json::Value>) -> tend::decision_queue::PendingQueue {
        let mut queue = queue_of(serde_json::json!({ "items": items }));
        queue.items.extend(review_queue("same").items);
        queue
    }

    /// A question, an approval, an FYI and a review.
    fn stable_mixed_queue() -> tend::decision_queue::PendingQueue {
        mixed_queue(vec![
            request_item("q", &serde_json::json!({})),
            request_item("a", &serde_json::json!({"action": "approval"})),
            request_item("f", &serde_json::json!({"attention": "fyi"})),
        ])
    }

    #[test]
    fn mixed_push_page_can_answer_home_without_another_relay_read() {
        use tend::collaboration::ExternalCards;
        let now = Instant::now();
        let mut reuse = DecisionQueueReuse::default();
        let page = |limit, external| DecisionPage { limit, external };
        let hide = ExternalCards::Hide;
        let mut queue = mixed_queue(
            (0..13)
                .map(|i| request_item(&format!("q{i}"), &serde_json::json!({})))
                .collect(),
        );
        for i in 1..100 {
            queue.items.extend(review_queue(&format!("r{i}")).items);
        }
        reuse.answered(page(500, hide), "push", reuse.epoch, Some(&queue), now);
        let read = |reuse: &DecisionQueueReuse, external| {
            reuse.serve(page(100, external), &HashMap::new(), now)
        };
        assert!(matches!(read(&reuse, hide), DecisionQueueServe::Fresh(q)
            if q.truncated && q.items == queue.items[..100]));
        assert!(matches!(
            read(&reuse, ExternalCards::Ordinary),
            DecisionQueueServe::Read
        ));
        reuse.invalidate();
        assert!(matches!(read(&reuse, hide), DecisionQueueServe::Read));
        assert!(queue.smaller_page(99).is_none());
        queue.turn_people.insert("x".into(), vec!["owner".into()]);
        assert!(queue.smaller_page(100).is_none());
        queue.turn_people.clear();
        queue.truncated = true;
        assert!(queue.smaller_page(100).is_none());
    }

    /// Reads of `queue` every 10s for `secs`, "s" live in a snapshot before
    /// each; when the last was answered.
    fn settle_live(
        reuse: &mut DecisionQueueReuse,
        queue: &tend::decision_queue::PendingQueue,
        secs: u64,
    ) -> Instant {
        let start = Instant::now();
        let mut now = start;
        for at in (0..=secs).step_by(10) {
            now = start + Duration::from_secs(at);
            see_live(reuse, &["s"], now);
            answer_at(reuse, queue, now);
        }
        now
    }

    #[test]
    fn a_stable_mixed_queue_is_read_half_as_often_while_its_askers_are_live() {
        let total = |reuse, queue: &tend::decision_queue::PendingQueue| {
            let (asks, reads) = observed_caller_mix(reuse, |_| queue.clone());
            assert_eq!(asks, 131 + 20);
            reads.values().sum::<usize>()
        };
        let mixed = stable_mixed_queue();
        let legacy = total(DecisionQueueReuse::default(), &mixed);
        assert!(legacy >= 27, "{legacy} host reads in five minutes");
        // Seven short windows (0s to 66.7s), 87.4s, 119.6s, then one for
        // each 30s from 150s.
        assert_eq!(total(signalled_reuse(), &mixed), 14, "against {legacy}");

        // An FYI needs no asker, so it settles as a review does.
        let fyi = mixed_queue(vec![request_item(
            "f",
            &serde_json::json!({"attention": "fyi", "from_session_id": "gone"}),
        )]);
        assert_eq!(total(signalled_reuse(), &fyi), 11);

        // An asker no snapshot shows live: no fewer reads than before.
        let gone = mixed_queue(vec![request_item(
            "q",
            &serde_json::json!({"from_session_id": "gone"}),
        )]);
        assert_eq!(total(signalled_reuse(), &gone), legacy);
    }

    #[test]
    fn a_question_is_reused_longer_only_once_settled() {
        let queue = stable_mixed_queue();
        for (secs, window) in [(50, 10), (60, 20), (70, 30), (120, 30)] {
            let mut reuse = signalled_reuse();
            let at = settle_live(&mut reuse, &queue, secs);
            assert!(kept_after(&mut reuse, at, window - 1), "{secs}");
            assert!(!kept_after(&mut reuse, at, window), "{secs}");
        }

        // One read without its asker live, or any signal, starts over.
        let restarts: [fn(&mut DecisionQueueReuse, Instant); 2] = [
            |reuse, now| {
                see_live(reuse, &[], now);
                answer_at(reuse, &stable_mixed_queue(), now);
                see_live(reuse, &["s"], now);
            },
            |reuse, _| reuse.invalidate(),
        ];
        for restart in restarts {
            let mut reuse = signalled_reuse();
            let mut now = settle_live(&mut reuse, &queue, 120);
            restart(&mut reuse, now);
            for _ in 0..6 {
                now += Duration::from_secs(10);
                answer_at(&mut reuse, &queue, now);
                assert!(!kept_after(&mut reuse, now, 10));
            }
            now += Duration::from_secs(10);
            answer_at(&mut reuse, &queue, now);
            assert!(kept_after(&mut reuse, now, 19), "settled again");
        }
    }

    #[test]
    fn a_question_that_may_change_by_the_clock_keeps_the_short_window() {
        let at = "2026-12-14T00:00:00Z";
        let mut pages = Vec::new();
        for fields in [
            serde_json::json!({"from_session_id": "gone"}),
            serde_json::json!({"system": true}),
            serde_json::json!({"external": true}),
            serde_json::json!({"attention": null}),
            serde_json::json!({"decision": {"deadline": at}}),
            serde_json::json!({"attention": "fyi", "decision": {"deadline": at}}),
            serde_json::json!({"waiting_on_you": {"recheck_at": at}}),
            serde_json::json!({"unanswerable": {
                "cause": "pane_gone", "episode": "e", "since": at,
            }}),
        ] {
            let queue = mixed_queue(vec![request_item("q", &fields)]);
            pages.push((fields.to_string(), queue));
        }
        let mut waiting = stable_mixed_queue();
        let agent = queue_of(serde_json::json!({"items": [{
            "kind": "agent_waiting", "session_id": "s", "agent_kind": "codex",
            "state": "waiting_input", "since": at,
        }]}));
        waiting.items.extend(agent.items);
        pages.push(("a waiting agent".into(), waiting));
        let mut cut = stable_mixed_queue();
        cut.truncated = true;
        pages.push(("cut short".into(), cut));
        let mut unread = stable_mixed_queue();
        unread.unavailable.push("review items: closed".into());
        pages.push(("a source unread".into(), unread));
        let mut assigned = stable_mixed_queue();
        let people = serde_json::json!({"items": [], "turn_people": {"unit:s": ["someone"]}});
        assigned.turn_people = queue_of(people).turn_people;
        pages.push(("assigned".into(), assigned));
        for (name, queue) in pages {
            let mut reuse = signalled_reuse();
            let last = settle_live(&mut reuse, &queue, 120);
            assert!(kept_after(&mut reuse, last, 9), "{name}");
            assert!(!kept_after(&mut reuse, last, 10), "{name}");
        }
    }

    #[test]
    fn a_settled_question_still_needs_signals_and_recent_evidence() {
        let queue = stable_mixed_queue();
        // A relay that does not signal every change.
        let mut legacy = DecisionQueueReuse::default();
        let at = settle_live(&mut legacy, &queue, 120);
        assert!(!kept_after(&mut legacy, at, 10));

        // A relay gone quiet.
        let mut reuse = signalled_reuse();
        let at = settle_live(&mut reuse, &queue, 120);
        let quiet = at + DECISION_SIGNAL_SILENCE + Duration::from_secs(1);
        assert!(matches!(
            reuse.serve(100, &HashMap::new(), quiet),
            DecisionQueueServe::Read
        ));

        // Another filter's page earns nothing from it.
        let page = DecisionPage {
            limit: 100,
            external: tend::collaboration::ExternalCards::Hide,
        };
        reuse.answered(page, "f", reuse.epoch, Some(&queue), at);
        reuse.heard = Some(at + DECISION_QUEUE_REUSE);
        assert!(matches!(
            reuse.serve(page, &HashMap::new(), at + DECISION_QUEUE_REUSE),
            DecisionQueueServe::Read
        ));

        // No snapshot for longer than one is trusted.
        let last = at + LIVE_EVIDENCE;
        answer_at(&mut reuse, &queue, last);
        assert!(kept_after(&mut reuse, last, 29));
        let stale = last + Duration::from_secs(30);
        answer_at(&mut reuse, &queue, stale);
        assert!(!kept_after(&mut reuse, stale, 10));
    }

    /// Which sessions are live comes from snapshots; a stop or a missed
    /// transition takes it back until the next one.
    #[tokio::test]
    async fn askers_are_live_as_the_relay_last_showed_them() {
        let task = host_task(HostAccessMode::Observe);
        task.store
            .upsert_host(base_host("dev", &task.config, true))
            .await;
        let dir = tempfile::tempdir().unwrap();
        let mut connected = recorded_connection(&dir.path().join("requests"));
        let mut pending = HashMap::new();
        let live = |connected: &Connected| {
            ["one", "two"].map(|id| connected.decision_reuse.is_live(id, Instant::now()))
        };
        let snapshot = |revision, two: tend::AgentState| {
            let mut remote = remote_at(revision);
            remote.agents = vec![agent_saying("one", "same"), agent_saying("two", "same")];
            remote.agents[1].state = two;
            RelayFrame::Snapshot {
                request_id: format!("s{revision}"),
                snapshot: remote,
                trusted_hubs: None,
                token: None,
            }
        };
        assert_eq!(live(&connected), [false, false], "nothing seen yet");

        let mut stopped = agent_saying("one", "same");
        stopped.state = tend::AgentState::Stopped;
        let stop = RelayFrame::Transition {
            revision: 2,
            transition: tend::Transition {
                from: tend::AgentState::Working,
                to: tend::AgentState::Stopped,
                agent: Arc::new(stopped),
            },
        };
        let ahead = RelayFrame::Keepalive {
            revision: 9,
            observed_at: OffsetDateTime::now_utc(),
            mailbox_revision: None,
        };
        for (name, frame, expected) in [
            (
                "a stopped row is not live",
                snapshot(1, tend::AgentState::Stopped),
                [true, false],
            ),
            ("a stop ends it", stop, [false, false]),
            (
                "a scan from before the stop does not undo it",
                snapshot(1, tend::AgentState::Working),
                [false, false],
            ),
            (
                "a newer snapshot shows both",
                snapshot(3, tend::AgentState::Idle),
                [true, true],
            ),
            ("a missed transition", ahead, [false, false]),
            (
                "a snapshot still behind the relay",
                snapshot(4, tend::AgentState::Idle),
                [false, false],
            ),
            (
                "one that caught up",
                snapshot(9, tend::AgentState::Idle),
                [true, true],
            ),
        ] {
            task.handle_frame(frame, &mut connected, &mut pending)
                .await
                .unwrap();
            assert_eq!(live(&connected), expected, "{name}");
        }
    }

    /// Every signal ends a grown window at once, drops a read already in
    /// flight, and starts the window over.
    #[tokio::test]
    async fn a_signal_ends_a_grown_window_and_drops_the_read_in_flight() {
        let task = host_task(HostAccessMode::Control);
        let keepalive = |revision, mailbox_revision| RelayFrame::Keepalive {
            revision,
            observed_at: OffsetDateTime::now_utc(),
            mailbox_revision,
        };
        let write_failed = RelayFrame::Error {
            request_id: "write".into(),
            code: "request_failed".into(),
            message: "busy".into(),
        };
        let write_done = |id: &str| RelayFrame::Result {
            request_id: id.into(),
            result: Box::new(FleetCommandResult::accepted("done")),
        };
        for (name, frame, ends) in [
            ("a mailbox revision", keepalive(0, Some(7)), true),
            ("a resubscribed mailbox", keepalive(0, Some(0)), true),
            ("a missed transition", keepalive(1, None), true),
            ("a finished write", write_done("write"), true),
            ("a failed write", write_failed, true),
            ("a write that timed out", write_done("expired"), true),
            ("a plain keepalive", keepalive(0, None), false),
        ] {
            let mut host = base_host("dev", &task.config, true);
            host.remote = Some(remote_at(0));
            task.store.upsert_host(host).await;
            let dir = tempfile::tempdir().unwrap();
            let mut connected = recorded_connection(&dir.path().join("requests"));
            connected.decision_reuse = signalled_reuse();
            let queue = review_queue("same");
            let at = settle(&mut connected.decision_reuse, &queue);
            assert!(kept_after(&mut connected.decision_reuse, at, 29), "{name}");

            let (reply, _response) = oneshot::channel();
            let mut write =
                PendingRequest::new(PendingReply::Command(reply), Duration::from_secs(60));
            write.changes_queue = true;
            let left_at = connected.decision_reuse.epoch;
            let (read, _answer) = pending_read(left_at);
            let mut pending = HashMap::from([("write".into(), write), ("read".into(), read)]);
            connected.decision_reuse.sent(100, "read".into());

            task.handle_frame(frame, &mut connected, &mut pending)
                .await
                .unwrap();
            let reuse = &mut connected.decision_reuse;
            assert_eq!(kept_after(reuse, at, 1), !ends, "{name}");
            if !ends {
                continue;
            }
            let now = at + Duration::from_secs(1);
            assert!(
                matches!(reuse.serve(100, &pending, now), DecisionQueueServe::Read),
                "{name}: the read in flight is not joined"
            );
            reuse.answered(100, "read", left_at, Some(&queue), now);
            assert!(!kept_after(reuse, at, 1), "{name}: nor is its answer kept");
            answer_at(reuse, &queue, now);
            assert!(kept_after(reuse, now, 9), "{name}");
            assert!(!kept_after(reuse, now, 10), "{name}: the window restarts");
        }
    }

    /// A queue longer than the smaller page: each page is still read on its
    /// own, as a limit-500 read sees items a limit-100 page cut.
    #[test]
    fn a_page_cut_short_answers_only_itself() {
        // More than 500 waiting: every page is cut.
        let long = |limit| {
            let mut queue = tend::decision_queue::assemble_queue(&[], &[], Vec::new(), limit);
            queue.truncated = true;
            queue
        };
        for reuse in [DecisionQueueReuse::default(), signalled_reuse()] {
            let (_, reads) = observed_caller_mix(reuse, long);
            assert_eq!(reads.get(&500), Some(&20), "{reads:?}");
        }

        let pending = HashMap::new();
        let now = Instant::now();
        let mut reuse = DecisionQueueReuse::default();
        let whole = tend::decision_queue::assemble_queue(&[], &[], Vec::new(), 500);
        let mut unreadable = whole.clone();
        unreadable.unavailable.push("review items: closed".into());
        reuse.answered(500, "r1", reuse.epoch, Some(&unreadable), now);
        assert!(
            matches!(reuse.serve(100, &pending, now), DecisionQueueServe::Read),
            "a page missing a source answers only itself"
        );
        // A whole queue from another page still ends with any change.
        reuse.answered(500, "r2", reuse.epoch, Some(&whole), now);
        assert!(matches!(
            reuse.serve(100, &pending, now),
            DecisionQueueServe::Fresh(kept) if *kept == whole
        ));
        reuse.invalidate();
        assert!(matches!(
            reuse.serve(100, &pending, now),
            DecisionQueueServe::Read
        ));
    }

    #[test]
    fn concurrent_reads_of_a_changing_page_each_get_the_queue_they_read() {
        // Two reads of the page leave with the same token; the relay
        // answers them concurrently, the queue changes in between, and the
        // replies arrive changed-first.
        let mut cache = DecisionQueueCache::new();
        let queue = tend::decision_queue::assemble_queue(&[], &[], Vec::new(), 100);
        resolve_page(&mut cache, 100, queue_reply(&queue, None)).unwrap();
        let token = tend::decision_queue::queue_token(&queue).unwrap();
        let first = DecisionQueueRead::of(&cache, 100);
        let second = DecisionQueueRead::of(&cache, 100);
        assert_eq!(first.if_unchanged().as_deref(), Some(token.as_str()));

        let mut changed = queue.clone();
        changed.truncated = true;
        let fresh =
            resolve_decision_queue_reply(&mut cache, first, queue_reply(&changed, Some(&token)))
                .unwrap();
        assert!(fresh.decision_queue.as_deref().is_some_and(|q| q.truncated));

        // The late unchanged reply names the queue the second read held,
        // which is what it gets (never the newer one, never an error).
        let late =
            resolve_decision_queue_reply(&mut cache, second, queue_reply(&queue, Some(&token)))
                .unwrap();
        assert_eq!(late.decision_queue.as_deref(), Some(&queue));
        // The cache keeps the newer queue for the next read.
        assert_eq!(
            cache.get(&100.into()).map(|(t, _)| t.clone()),
            tend::decision_queue::queue_token(&changed)
        );
    }

    #[test]
    fn an_unchanged_decision_queue_is_answered_from_the_connection_cache() {
        let mut cache = DecisionQueueCache::new();
        let queue = tend::decision_queue::assemble_queue(&[], &[], Vec::new(), 100);
        let first = resolve_page(&mut cache, 100, queue_reply(&queue, None)).unwrap();
        assert!(first.decision_queue.is_some());
        let token = cache
            .get(&100.into())
            .map(|(token, _)| token.clone())
            .expect("kept");

        let reply = queue_reply(&queue, Some(&token));
        assert!(reply.decision_queue_unchanged && reply.decision_queue.is_none());
        let second = resolve_page(&mut cache, 100, reply).unwrap();
        assert!(!second.decision_queue_unchanged);
        assert_eq!(
            serde_json::to_value(second.decision_queue).unwrap(),
            serde_json::to_value(Some(&queue)).unwrap(),
            "callers get the queue they would have read"
        );

        // A changed queue replaces what is kept.
        let mut changed = queue.clone();
        changed.truncated = true;
        resolve_page(&mut cache, 100, queue_reply(&changed, Some(&token))).unwrap();
        assert_ne!(
            cache.get(&100.into()).map(|(t, _)| t.as_str()),
            Some(token.as_str())
        );
        // Other pages are kept apart.
        assert!(!cache.contains_key(&500.into()));
    }

    #[test]
    fn a_whole_queue_kept_for_one_page_offers_its_token_to_another_page() {
        // Home reads limit 100, push reads limit 500, alternating; the
        // reuse window was invalidated, so each goes to the host. A short
        // queue read at 100 is exactly what 500 reads, so 500 sends its token.
        let mut cache = DecisionQueueCache::new();
        let queue = tend::decision_queue::assemble_queue(&[], &[], Vec::new(), 100);
        let token = tend::decision_queue::queue_token(&queue).unwrap();
        resolve_page(&mut cache, 100, queue_reply(&queue, None)).unwrap();

        let read = DecisionQueueRead::of(&cache, 500);
        assert_eq!(read.if_unchanged().as_deref(), Some(token.as_str()));
        // The relay still decides: it matched, so the queue comes back as a token.
        let reply = queue_reply(&queue, read.if_unchanged().as_deref());
        assert!(reply.decision_queue_unchanged && reply.decision_queue.is_none());
        let served = resolve_decision_queue_reply(&mut cache, read, reply).unwrap();
        assert!(!served.decision_queue_unchanged);
        assert_eq!(served.decision_queue.as_deref(), Some(&queue));
        // The page now holds its own entry for the next read.
        assert_eq!(
            cache.get(&500.into()).map(|(t, _)| t.as_str()),
            Some(token.as_str())
        );
    }

    /// A page under other external cards never offers its token: a paired
    /// device's read never borrows the operator's queue, nor the reverse;
    /// a device's page offers its own to another device page.
    #[test]
    fn a_kept_queue_is_offered_only_under_the_same_external_cards() {
        use tend::collaboration::ExternalCards;
        let mut cache = DecisionQueueCache::new();
        let queue = tend::decision_queue::assemble_queue(&[], &[], Vec::new(), 100);
        let token = tend::decision_queue::queue_token(&queue).unwrap();
        resolve_page(&mut cache, 100, queue_reply(&queue, None)).unwrap();
        let device = |limit| DecisionPage {
            limit,
            external: ExternalCards::Hide,
        };
        assert_eq!(
            DecisionQueueRead::of(&cache, device(500)).if_unchanged(),
            None
        );
        assert_eq!(
            DecisionQueueRead::of(&cache, device(100)).if_unchanged(),
            None
        );
        cache.clear();
        resolve_page(&mut cache, device(100), queue_reply(&queue, None)).unwrap();
        assert_eq!(DecisionQueueRead::of(&cache, 500).if_unchanged(), None);
        assert_eq!(
            DecisionQueueRead::of(&cache, device(500))
                .if_unchanged()
                .as_deref(),
            Some(token.as_str())
        );
    }

    #[test]
    fn a_changed_queue_on_another_page_comes_back_whole() {
        // The borrowed token is only a candidate: the host's queue changed,
        // so the relay sends it whole and the page keeps the new one.
        let mut cache = DecisionQueueCache::new();
        let queue = tend::decision_queue::assemble_queue(&[], &[], Vec::new(), 100);
        let token = tend::decision_queue::queue_token(&queue).unwrap();
        resolve_page(&mut cache, 100, queue_reply(&queue, None)).unwrap();

        let mut changed = queue.clone();
        changed.unanswerable_count = 1;
        let read = DecisionQueueRead::of(&cache, 500);
        let reply = queue_reply(&changed, read.if_unchanged().as_deref());
        assert!(!reply.decision_queue_unchanged);
        let served = resolve_decision_queue_reply(&mut cache, read, reply).unwrap();
        assert_eq!(served.decision_queue.as_deref(), Some(&changed));
        assert_eq!(
            cache.get(&500.into()).map(|(t, _)| t.clone()),
            tend::decision_queue::queue_token(&changed)
        );
        // The other page keeps what it read; its own next read checks it.
        assert_eq!(
            cache.get(&100.into()).map(|(t, _)| t.as_str()),
            Some(token.as_str())
        );

        // An unchanged reply naming a token the read never sent is refused.
        let read = DecisionQueueRead::of(&cache, 200);
        let mut foreign = queue_reply(&queue, Some(&token));
        foreign.decision_queue_token = Some("dq1:other".into());
        assert!(resolve_decision_queue_reply(&mut cache, read, foreign).is_err());
    }

    #[test]
    fn a_cut_or_partial_page_offers_no_token_to_another_page() {
        let mut cache = DecisionQueueCache::new();
        let mut cut = tend::decision_queue::assemble_queue(&[], &[], Vec::new(), 100);
        cut.truncated = true;
        resolve_page(&mut cache, 100, queue_reply(&cut, None)).unwrap();
        assert!(DecisionQueueRead::of(&cache, 500).if_unchanged().is_none());
        // Its own page still uses it.
        assert!(DecisionQueueRead::of(&cache, 100).if_unchanged().is_some());

        let mut cache = DecisionQueueCache::new();
        let mut partial = tend::decision_queue::assemble_queue(&[], &[], Vec::new(), 500);
        partial.unavailable.push("reviews".into());
        resolve_page(&mut cache, 500, queue_reply(&partial, None)).unwrap();
        assert!(DecisionQueueRead::of(&cache, 100).if_unchanged().is_none());
    }

    #[test]
    fn a_decision_queue_reply_the_cache_cannot_serve_is_refused_and_forgotten() {
        let mut cache = DecisionQueueCache::new();
        let queue = tend::decision_queue::assemble_queue(&[], &[], Vec::new(), 100);
        let token = tend::decision_queue::queue_token(&queue).unwrap();
        let error = resolve_page(&mut cache, 100, queue_reply(&queue, Some(&token))).unwrap_err();
        assert!(error.contains("read again"), "{error}");
        assert!(cache.is_empty());

        // An older relay sends no token: nothing is kept for it.
        resolve_page(&mut cache, 100, queue_reply(&queue, None)).unwrap();
        assert_eq!(cache.len(), 1);
        let old_relay = FleetCommandResult::decision_queue(queue);
        resolve_page(&mut cache, 100, old_relay).unwrap();
        assert!(cache.is_empty());
    }

    #[test]
    fn the_decision_queue_cache_stays_bounded() {
        let mut cache = DecisionQueueCache::new();
        let queue = tend::decision_queue::assemble_queue(&[], &[], Vec::new(), 1);
        for limit in 0..DECISION_QUEUE_CACHE_PAGES * 3 {
            resolve_page(&mut cache, limit, queue_reply(&queue, None)).unwrap();
        }
        assert!(cache.len() <= DECISION_QUEUE_CACHE_PAGES);
    }

    #[test]
    fn a_scan_that_changes_only_who_owns_a_work_still_invalidates() {
        let base: RemoteSnapshot = serde_json::from_value(serde_json::json!({
            "revision": 1, "observed_at": "2026-12-01T00:00:00Z",
            "agents": [], "panes": [], "sessions": [], "backends": [],
        }))
        .unwrap();
        let mut later = base.clone();
        later.revision = 2;
        later.observed_at = base.observed_at + time::Duration::minutes(1);
        assert!(
            !remote_payload_changed(&base, &later),
            "churn alone is quiet"
        );
        let mut with_run = later.clone();
        with_run.pipeline_runs = vec![tend::pipeline_run::PipelineRun {
            identity: tend::work::WorkIdentity::new("app", "TASK-1"),
            pipeline: "impl".into(),
            desired: Vec::new(),
            cwd: "/w".into(),
            generation: 1,
            window_id: None,
            aliases: std::collections::BTreeMap::new(),
            updated_at: base.observed_at,
            queue_lease: None,
        }];
        assert!(remote_payload_changed(&later, &with_run), "a Run added");
        assert!(remote_payload_changed(&with_run, &later), "a Run removed");
        let mut with_task = later.clone();
        with_task.owned_tasks = vec![tend::work::WorkIdentity::new("app", "TASK-2")];
        assert!(
            remote_payload_changed(&later, &with_task),
            "an accepted task"
        );
    }
    use tend::event::{AgentEvent, AgentId, AgentKind, AgentState};
    use tend::state::Store;

    #[test]
    fn a_session_pinned_send_names_the_session_not_the_pane() {
        let pane = PaneKey {
            window: WindowKey {
                session: tend::SessionKey {
                    endpoint: tend::BackendEndpoint {
                        host: HostKind::Tmux,
                        socket: "default".into(),
                    },
                    session_id: "$1".into(),
                },
                window_id: "@1".into(),
            },
            pane_id: "%3".into(),
        };
        assert_eq!(collaboration_send_target(&pane, None), "pane:%3");
        assert_eq!(
            collaboration_send_target(&pane, Some("s1")),
            "session:s1",
            "a replaced pane cannot take it"
        );
        assert!(FLEET_CAPABILITIES.contains(&tend::fleet::FLEET_COLLABORATION_SESSION_CAPABILITY));
    }

    #[test]
    fn unbounded_relays_cannot_claim_but_can_still_list_mailboxes() {
        let pane = PaneKey {
            window: WindowKey {
                session: tend::SessionKey {
                    endpoint: tend::BackendEndpoint {
                        host: HostKind::Rmux,
                        socket: "/tmp/rmux-test/default".into(),
                    },
                    session_id: "$1".into(),
                },
                window_id: "@1".into(),
            },
            pane_id: "rmux:%1".into(),
        };
        let hello = |capabilities: &[&str]| RelayHello {
            fleet_protocol: FLEET_PROTOCOL_VERSION,
            min_fleet_protocol: FLEET_PROTOCOL_VERSION,
            node_id: NodeId::generate(),
            hostname: "remote".into(),
            os: "linux".into(),
            arch: "x86_64".into(),
            tend_version: "0.0.0".into(),
            capabilities: capabilities.iter().map(|c| (*c).to_owned()).collect(),
            daemon_generation: None,
            boot_id: "boot".into(),
            backends: Vec::new(),
            server_time: OffsetDateTime::now_utc(),
            trusted_hubs: Vec::new(),
        };
        let claim = FleetOperation::CollaborationClaim { pane: pane.clone() };
        let list = FleetOperation::CollaborationMailbox {
            pane,
            operator_only: false,
            if_unchanged: None,
        };
        // A relay from before bounded claims advertised collaboration alone.
        let legacy = hello(&["collaboration", "collaboration_get"]);
        let refusal = unbounded_claim_refusal("remote", &legacy, &claim).unwrap();
        assert!(refusal.contains("host 'remote'"), "{refusal}");
        assert!(refusal.contains("upgrade tend"), "{refusal}");
        assert!(unbounded_claim_refusal("remote", &legacy, &list).is_none());
        // Current relays advertise the shared list, which carries the bound.
        let current = hello(FLEET_CAPABILITIES);
        assert!(FLEET_CAPABILITIES.contains(&FLEET_BOUNDED_CLAIM_CAPABILITY));
        assert!(unbounded_claim_refusal("remote", &current, &claim).is_none());
        assert!(unbounded_claim_refusal("remote", &current, &list).is_none());
    }

    fn decision_hello(capabilities: &[&str]) -> RelayHello {
        RelayHello {
            fleet_protocol: FLEET_PROTOCOL_VERSION,
            min_fleet_protocol: FLEET_PROTOCOL_VERSION,
            node_id: NodeId::generate(),
            hostname: "remote".into(),
            os: "linux".into(),
            arch: "x86_64".into(),
            tend_version: "0.0.0".into(),
            capabilities: capabilities.iter().map(|c| (*c).to_owned()).collect(),
            daemon_generation: None,
            boot_id: "boot".into(),
            backends: Vec::new(),
            server_time: OffsetDateTime::now_utc(),
            trusted_hubs: Vec::new(),
        }
    }

    #[test]
    fn bulk_older_checks_the_connected_relay_even_after_an_alias_reconnects() {
        use tend::collaboration::older::OnHost;
        let owner = decision_hello(FLEET_CAPABILITIES);
        let replacement = decision_hello(FLEET_CAPABILITIES);
        for confirm in [false, true] {
            let operation = |node_id| FleetOperation::DecisionOlder {
                action: OnHost {
                    node_id,
                    items: vec![],
                    confirm,
                    actor: "operator".into(),
                    surface: "web".into(),
                },
            };
            let bound = operation(Some(owner.node_id.clone()));
            assert!(unanswerable_refusal("alias", &owner, &bound).is_none());
            assert!(unanswerable_refusal("alias", &replacement, &bound).is_some());
            assert!(unanswerable_refusal("alias", &owner, &operation(None)).is_some());
            let legacy = RelayHello {
                capabilities: vec!["fleet_decision_older_v1".into()],
                ..owner.clone()
            };
            assert!(unanswerable_refusal("alias", &legacy, &bound).is_some());
        }
    }

    /// Hosts on different versions: an older relay is never sent a cancel it
    /// would not know, and the sender is told nothing happened.
    #[test]
    fn a_sender_cancel_reaches_only_a_relay_that_checks_the_sender() {
        let cancel = FleetOperation::CollaborationCancel {
            request_id: "req_1".into(),
            sender: tend::collaboration::sender_cancel::SenderCancel::default(),
        };
        assert!(cancel.is_control());
        let current = decision_hello(FLEET_CAPABILITIES);
        assert!(sender_cancel_refusal("remote", &current, &cancel).is_none());
        // Also a new relay over an older daemon: it withholds the capability.
        let without: Vec<&str> = FLEET_CAPABILITIES
            .iter()
            .copied()
            .filter(|c| *c != tend::fleet::FLEET_SENDER_CANCEL_CAPABILITY)
            .collect();
        let older = decision_hello(&without);
        let refusal = sender_cancel_refusal("remote", &older, &cancel).unwrap();
        assert!(refusal.contains("upgrade tend"), "{refusal}");
        assert!(refusal.contains("Nothing was cancelled"), "{refusal}");
        let queue = FleetOperation::DecisionQueue {
            limit: 1,
            external: tend::collaboration::ExternalCards::Include,
        };
        assert!(sender_cancel_refusal("remote", &older, &queue).is_none());
    }

    #[test]
    fn keep_and_close_all_reach_only_relays_that_apply_them() {
        use tend::collaboration::subject_check::CloseItem;
        use tend::fleet::{FleetCloseUnanswerable, FleetDecisionKeep};
        let keep = FleetOperation::DecisionKeep {
            keep: FleetDecisionKeep {
                id: "rq_1".into(),
                episode: "ep_1".into(),
                actor: "web:owner".into(),
                surface: "web".into(),
                controller: "here".into(),
                device: false,
            },
        };
        let close = FleetOperation::DecisionCloseUnanswerable {
            close: FleetCloseUnanswerable {
                items: vec![CloseItem {
                    request_id: "rq_1".into(),
                    episode: "ep_1".into(),
                }],
                actor: "web:owner".into(),
                surface: "web".into(),
                controller: "here".into(),
                device: false,
            },
        };
        assert!(keep.is_control() && close.is_control());
        // An older relay: neither, with an upgrade.
        let older = decision_hello(&[FLEET_REVIEW_DISPOSE_CAPABILITY]);
        for operation in [&keep, &close] {
            let refusal = unanswerable_refusal("remote", &older, operation).unwrap();
            assert!(refusal.contains("upgrade tend"), "{refusal}");
        }
        // Close all off on that host: Keep goes, Close all is refused with
        // that reason, not an upgrade.
        let keep_only = decision_hello(&[FLEET_DECISION_UNANSWERABLE_CAPABILITY]);
        assert!(unanswerable_refusal("remote", &keep_only, &keep).is_none());
        let refusal = unanswerable_refusal("remote", &keep_only, &close).unwrap();
        assert!(refusal.contains("turned off"), "{refusal}");
        assert!(!refusal.contains("upgrade"), "{refusal}");
        // Both.
        let current = decision_hello(FLEET_CAPABILITIES);
        assert!(unanswerable_refusal("remote", &current, &keep).is_none());
        assert!(unanswerable_refusal("remote", &current, &close).is_none());
        // Nothing else is judged here.
        let queue = FleetOperation::DecisionQueue {
            limit: 1,
            external: tend::collaboration::ExternalCards::Include,
        };
        assert!(unanswerable_refusal("remote", &older, &queue).is_none());
    }

    #[test]
    #[allow(clippy::too_many_lines)] // one matrix of gated operations
    fn the_decision_history_reaches_only_relays_that_send_it() {
        let hello = |capabilities: &[&str]| RelayHello {
            fleet_protocol: FLEET_PROTOCOL_VERSION,
            min_fleet_protocol: FLEET_PROTOCOL_VERSION,
            node_id: NodeId::generate(),
            hostname: "remote".into(),
            os: "linux".into(),
            arch: "x86_64".into(),
            tend_version: "0.0.0".into(),
            capabilities: capabilities.iter().map(|c| (*c).to_owned()).collect(),
            daemon_generation: None,
            boot_id: "boot".into(),
            backends: Vec::new(),
            server_time: OffsetDateTime::now_utc(),
            trusted_hubs: Vec::new(),
        };
        let older = hello(&[FLEET_DECISION_QUEUE_CAPABILITY]);
        let current = hello(FLEET_CAPABILITIES);
        let history = FleetOperation::DecisionHistory {
            limit: 50,
            include_closures: false,
            hide_external: false,
        };
        let refusal = decision_queue_refusal("remote", &older, &history).unwrap();
        assert!(refusal.contains("decision history"), "{refusal}");
        assert!(decision_queue_refusal("remote", &current, &history).is_none());
        // A relay with the history but not the closures: the plain read
        // goes as the request it knows, the closures read is refused
        // rather than answered with the plain history.
        let plain_only = hello(&[FLEET_DECISION_HISTORY_CAPABILITY]);
        assert!(decision_queue_refusal("remote", &plain_only, &history).is_none());
        let with_closures = FleetOperation::DecisionHistory {
            limit: 50,
            include_closures: true,
            hide_external: false,
        };
        let refusal = decision_queue_refusal("remote", &plain_only, &with_closures).unwrap();
        assert!(refusal.contains("tend's closures"), "{refusal}");
        // A device's filtered reads go only to a relay that applies the
        // filter; the operator's plain reads still reach an older one.
        let hidden = FleetOperation::DecisionHistory {
            limit: 50,
            include_closures: false,
            hide_external: true,
        };
        let refusal = decision_queue_refusal("remote", &plain_only, &hidden).unwrap();
        assert!(refusal.contains("without external cards"), "{refusal}");
        assert!(decision_queue_refusal("remote", &current, &hidden).is_none());
        let only = FleetOperation::DecisionQueue {
            limit: 50,
            external: tend::collaboration::ExternalCards::Only,
        };
        let refusal = decision_queue_refusal("remote", &older, &only).unwrap();
        assert!(refusal.contains("without external cards"), "{refusal}");
        assert!(decision_queue_refusal("remote", &current, &only).is_none());
        // The operator's ordinary read goes only to a relay that passes it
        // on, not to one that only filters for a device.
        let ordinary = FleetOperation::DecisionQueue {
            limit: 50,
            external: tend::collaboration::ExternalCards::Ordinary,
        };
        let filtering = hello(&[
            FLEET_DECISION_QUEUE_CAPABILITY,
            tend::fleet::FLEET_DECISION_EXTERNAL_FILTER_CAPABILITY,
        ]);
        let refusal = decision_queue_refusal("remote", &filtering, &ordinary).unwrap();
        assert!(refusal.contains("queue of ordinary cards"), "{refusal}");
        assert!(decision_queue_refusal("remote", &current, &ordinary).is_none());
        // A non-acknowledging read (a device's) goes only to a relay that
        // does one; the plain read still reaches an older one.
        let console = tend::PaneKey {
            window: tend::WindowKey {
                session: tend::SessionKey {
                    endpoint: tend::BackendEndpoint {
                        host: HostKind::Tmux,
                        socket: "default".into(),
                    },
                    session_id: "console".into(),
                },
                window_id: "console".into(),
            },
            pane_id: "console".into(),
        };
        let read = |peek, device| FleetOperation::CollaborationGet {
            pane: console.clone(),
            request_id: "req_1".into(),
            peek,
            device,
        };
        for (peek, device) in [(true, true), (true, false), (false, true)] {
            let refusal = device_decision_refusal("remote", &older, &read(peek, device)).unwrap();
            assert!(
                refusal.starts_with(tend::fleet::DEVICE_DECISION_REFUSED),
                "{refusal}"
            );
            assert!(device_decision_refusal("remote", &current, &read(peek, device)).is_none());
        }
        // The operator's plain read still reaches an older relay.
        assert!(device_decision_refusal("remote", &older, &read(false, false)).is_none());
        // A device's exact review receipt goes only to a relay that filters
        // external cards now, whatever the snapshot said; the owner's goes
        // to any relay that checks receipts.
        let receipt = |device| FleetOperation::ReviewSubmissionCheck {
            check: tend::decision::ReviewSubmissionCheck {
                id: "rev_1".into(),
                submission: tend::decision::Submission {
                    key: "k".into(),
                    actor: "device:phone".into(),
                    by: None,
                },
                generation: None,
            },
            device,
        };
        let checks_only = hello(&[
            FLEET_DECISION_QUEUE_CAPABILITY,
            tend::fleet::FLEET_DECISION_SUBMISSION_CAPABILITY,
        ]);
        let refusal = device_filter_refusal("remote", &checks_only, &receipt(true)).unwrap();
        assert!(
            refusal.starts_with(tend::fleet::DEVICE_DECISION_REFUSED),
            "{refusal}"
        );
        assert!(device_filter_refusal("remote", &checks_only, &receipt(false)).is_none());
        assert!(device_filter_refusal("remote", &current, &receipt(true)).is_none());
        // Every device read (queue, history, Bulk Older, receipt) needs the
        // live relay to redact at its source too: one that only filters
        // (an earlier build of this change) is refused; the owner's reads
        // still go.
        let filters_only = hello(&[
            FLEET_DECISION_QUEUE_CAPABILITY,
            tend::fleet::FLEET_DECISION_SUBMISSION_CAPABILITY,
            tend::fleet::FLEET_DECISION_EXTERNAL_FILTER_CAPABILITY,
            tend::fleet::FLEET_DECISION_OLDER_CAPABILITY,
        ]);
        let older_action = |surface: &str| tend::collaboration::older::OnHost {
            node_id: None,
            items: Vec::new(),
            confirm: false,
            actor: "person".into(),
            surface: surface.into(),
        };
        let reads = |device: bool| {
            vec![
                FleetOperation::DecisionQueue {
                    limit: 10,
                    external: if device {
                        tend::collaboration::ExternalCards::Hide
                    } else {
                        tend::collaboration::ExternalCards::Include
                    },
                },
                FleetOperation::DecisionHistory {
                    limit: 10,
                    include_closures: false,
                    hide_external: device,
                },
                FleetOperation::DecisionOlder {
                    action: older_action(if device { "ios" } else { "web" }),
                },
                receipt(device),
                FleetOperation::Capture {
                    pane: console.clone(),
                    device,
                },
                FleetOperation::CollaborationGet {
                    pane: console.clone(),
                    request_id: "req_1".into(),
                    peek: true,
                    device,
                },
            ]
        };
        // Unreleased intermediate builds of this change advertised
        // `fleet_device_redaction_v1`/`_v2` and `fleet_device_decisions_v1`
        // before the behaviour they now name was complete: a relay listing
        // only those old names is treated as without the capabilities, for
        // device reads and device writes alike.
        let intermediate = hello(&[
            FLEET_DECISION_QUEUE_CAPABILITY,
            tend::fleet::FLEET_DECISION_SUBMISSION_CAPABILITY,
            tend::fleet::FLEET_DECISION_EXTERNAL_FILTER_CAPABILITY,
            tend::fleet::FLEET_DECISION_OLDER_CAPABILITY,
            "fleet_device_redaction_v1",
            "fleet_device_redaction_v2",
            "fleet_device_decisions_v1",
        ]);
        for operation in reads(true) {
            for relay in [&filters_only, &intermediate] {
                let refusal = device_filter_refusal("remote", relay, &operation)
                    .unwrap_or_else(|| panic!("{operation:?}"));
                assert!(
                    refusal.starts_with(tend::fleet::DEVICE_DECISION_REFUSED),
                    "{refusal}"
                );
            }
            assert!(device_filter_refusal("remote", &current, &operation).is_none());
        }
        for operation in reads(false) {
            assert!(device_filter_refusal("remote", &filters_only, &operation).is_none());
        }
        // A device's Seen, Keep, Close all and answer likewise, checked at
        // dispatch against the relay connected now; the operator's still go.
        for device in [false, true] {
            let seen = FleetOperation::DecisionSeen {
                seen: tend::fleet::FleetDecisionSeen {
                    id: "req_1".into(),
                    actor: "a".into(),
                    surface: "ios".into(),
                    controller: "c".into(),
                    device,
                },
            };
            let keep = FleetOperation::DecisionKeep {
                keep: tend::fleet::FleetDecisionKeep {
                    id: "req_1".into(),
                    episode: "e1".into(),
                    actor: "a".into(),
                    surface: "ios".into(),
                    controller: "c".into(),
                    device,
                },
            };
            let close = FleetOperation::DecisionCloseUnanswerable {
                close: tend::fleet::FleetCloseUnanswerable {
                    items: Vec::new(),
                    actor: "a".into(),
                    surface: "ios".into(),
                    controller: "c".into(),
                    device,
                },
            };
            let answer = FleetOperation::DecisionAnswer {
                request_id: "req_1".into(),
                status: tend::collaboration::RequestStatus::Completed,
                body: "ok".into(),
                generation: None,
                submission: tend::decision::Submission {
                    key: "k".into(),
                    actor: "a".into(),
                    by: None,
                },
                device,
            };
            // An older host's unkeyed answer.
            let reply = FleetOperation::CollaborationReply {
                pane: console.clone(),
                request_id: "req_1".into(),
                status: tend::collaboration::RequestStatus::Completed,
                body: "ok".into(),
                report: None,
                device,
            };
            for operation in [&seen, &keep, &close, &answer, &reply] {
                for relay in [&older, &intermediate] {
                    assert_eq!(
                        device_decision_refusal("remote", relay, operation).is_some(),
                        device,
                        "{operation:?}"
                    );
                }
                assert!(device_decision_refusal("remote", &current, operation).is_none());
            }
        }
        assert!(decision_queue_refusal("remote", &current, &with_closures).is_none());
        assert!(
            !history.is_control(),
            "a read: observe-only hosts send it too"
        );
    }

    #[test]
    #[allow(clippy::too_many_lines)] // one hello per capability, side by side
    fn navigation_keys_reach_only_relays_that_take_them() {
        let pane = PaneKey {
            window: WindowKey {
                session: tend::SessionKey {
                    endpoint: tend::BackendEndpoint {
                        host: HostKind::Tmux,
                        socket: "default".into(),
                    },
                    session_id: "$1".into(),
                },
                window_id: "@1".into(),
            },
            pane_id: "%1".into(),
        };
        let hello = |capabilities: &[&str]| RelayHello {
            fleet_protocol: FLEET_PROTOCOL_VERSION,
            min_fleet_protocol: FLEET_PROTOCOL_VERSION,
            node_id: NodeId::generate(),
            hostname: "remote".into(),
            os: "linux".into(),
            arch: "x86_64".into(),
            tend_version: "0.0.0".into(),
            capabilities: capabilities.iter().map(|c| (*c).to_owned()).collect(),
            daemon_generation: None,
            boot_id: "boot".into(),
            backends: Vec::new(),
            server_time: OffsetDateTime::now_utc(),
            trusted_hubs: Vec::new(),
        };
        let keys = FleetOperation::SendKeys {
            pane: pane.clone(),
            keys: vec![tend::fleet::FleetKey::Down, tend::fleet::FleetKey::Enter],
        };
        let capture = FleetOperation::Capture {
            pane,
            device: false,
        };
        // A relay from before navigation keys advertised send_prompt only.
        let legacy = hello(&["capture", "send_prompt"]);
        let refusal = send_keys_refusal("remote", &legacy, &keys).unwrap();
        assert!(refusal.contains("host 'remote'"), "{refusal}");
        assert!(refusal.contains("upgrade tend"), "{refusal}");
        assert!(send_keys_refusal("remote", &legacy, &capture).is_none());
        let current = hello(FLEET_CAPABILITIES);
        assert!(send_keys_refusal("remote", &current, &keys).is_none());
        let mut checkboxes = keys.clone();
        if let FleetOperation::SendKeys { keys, .. } = &mut checkboxes {
            keys.push(tend::fleet::FleetKey::Space);
        }
        let mut navigation_only = current.clone();
        navigation_only
            .capabilities
            .retain(|capability| capability != tend::fleet::FLEET_MULTISELECT_CAPABILITY);
        assert!(send_keys_refusal("remote", &navigation_only, &checkboxes)
            .unwrap()
            .contains("multi-select"));
        assert!(send_keys_refusal("remote", &current, &checkboxes).is_none());

        // The worktree inventory follows the same rule.
        let inventory = FleetOperation::WorktreeInventory;
        let refusal = worktree_inventory_refusal("remote", &legacy, &inventory).unwrap();
        assert!(refusal.contains("upgrade tend"), "{refusal}");
        assert!(worktree_inventory_refusal("remote", &legacy, &keys).is_none());
        assert!(worktree_inventory_refusal("remote", &current, &inventory).is_none());
        // And the worktree change.
        let change = FleetOperation::WorktreeChange {
            change: tend::worktree_change::ChangeRequest {
                op_id: "op".into(),
                action: tend::worktree_receipt::ChangeAction::SetAside,
                items: vec![],
                expected_node: None,
            },
        };
        let older = hello(&["capture", FLEET_WORKTREE_INVENTORY_CAPABILITY]);
        let refusal = worktree_change_refusal("remote", &older, &change).unwrap();
        assert!(refusal.contains("upgrade tend"), "{refusal}");
        assert!(worktree_change_refusal("remote", &older, &inventory).is_none());
        assert!(worktree_change_refusal("remote", &current, &change).is_none());
        // Both worktree operations outlast their own time limits.
        let configured = Duration::from_secs(10);
        assert!(relay_timeout(configured, &inventory) > tend::worktree_inventory::SCAN_BUDGET);
        assert!(relay_timeout(configured, &change) > tend::worktree_change::CHANGE_BUDGET);
        assert_eq!(relay_timeout(configured, &capture), configured);
        // The server inventory: read-only, refused by older relays, and
        // given time to answer.
        let servers = FleetOperation::ServerInventory;
        let refusal = server_inventory_refusal("remote", &older, &servers).unwrap();
        assert!(refusal.contains("upgrade tend"), "{refusal}");
        assert!(server_inventory_refusal("remote", &current, &servers).is_none());
        assert!(server_inventory_refusal("remote", &older, &inventory).is_none());
        assert!(relay_timeout(configured, &servers) > tend::worktree_inventory::SCAN_BUDGET);
        // The decision queue goes only to a relay that answers it.
        let queue = FleetOperation::DecisionQueue {
            limit: 50,
            external: tend::collaboration::ExternalCards::Include,
        };
        let refusal = decision_queue_refusal("remote", &older, &queue).unwrap();
        assert!(refusal.contains("upgrade tend"), "{refusal}");
        assert!(decision_queue_refusal("remote", &current, &queue).is_none());
        assert!(decision_queue_refusal("remote", &older, &servers).is_none());
        // A review decision goes only to a relay that applies it exactly,
        // and only to a control-mode host.
        let dispose = FleetOperation::ReviewDispose {
            dispose: tend::fleet::FleetReviewDispose {
                generation: None,
                submission: None,
                id: "rv_1".into(),
                disposition: tend::review::ReviewAction::Accepted,
                by: "web:token".into(),
                option: None,
                note: None,
            },
        };
        let refusal = review_dispose_refusal("remote", &older, &dispose).unwrap();
        assert!(refusal.contains("upgrade tend"), "{refusal}");
        assert!(review_dispose_refusal("remote", &current, &dispose).is_none());
        assert!(review_dispose_refusal("remote", &older, &queue).is_none());
        assert!(dispose.is_control());
        assert!(!queue.is_control());
        // A keyed decision goes only to a relay that checks the key in its
        // host's store (`fleet_decision_submission_v1`); an unkeyed one as
        // before.
        let submission = tend::decision::Submission {
            key: "6f1c2b3a-0000-4000-8000-000000000001".into(),
            actor: "web:token".into(),
            by: None,
        };
        let answer = FleetOperation::DecisionAnswer {
            request_id: "rq_1".into(),
            status: tend::collaboration::RequestStatus::Completed,
            body: "yes".into(),
            generation: Some(0),
            submission: submission.clone(),
            device: false,
        };
        let mut keyed = dispose.clone();
        if let FleetOperation::ReviewDispose { dispose } = &mut keyed {
            dispose.submission = Some(submission);
        }
        let checking = hello(&[tend::fleet::FLEET_DECISION_SUBMISSION_CAPABILITY]);
        for operation in [&answer, &keyed] {
            let refusal = decision_submission_refusal("remote", &older, operation).unwrap();
            assert!(refusal.contains("upgrade tend"), "{refusal}");
            assert!(decision_submission_refusal("remote", &checking, operation).is_none());
        }
        assert!(decision_submission_refusal("remote", &older, &dispose).is_none());
        assert!(answer.is_control());
    }

    #[test]
    fn local_host_is_first_class_with_truthful_managed_labels() {
        let mut cfg = FleetConfig::default();
        cfg.local
            .labels
            .insert("environment".into(), "development".into());
        cfg.local
            .annotations
            .insert("example.com/owner".into(), "June".into());
        let observed_at = OffsetDateTime::now_utc();
        let remote = RemoteSnapshot {
            revision: 4,
            observed_at,
            agents: Vec::new(),
            panes: Vec::new(),
            sessions: Vec::new(),
            backends: Vec::new(),
            pipeline_runs: Vec::new(),
            owned_tasks: Vec::new(),
            projects: tend::home_board::ProjectObservation::default(),
        };
        let host = local_host(&cfg, NodeId::generate(), 9, remote, None);
        assert!(host.local);
        assert_eq!(host.alias, LOCAL_HOST_ALIAS);
        assert_eq!(host.ssh_target, "local://");
        assert_eq!(host.mode, HostAccessMode::Control);
        assert_eq!(host.state, FleetHostState::Online);
        assert_eq!(host.labels["tend.io/local"], "true");
        assert_eq!(host.labels["tend.io/transport"], "local");
        assert_eq!(host.labels["environment"], "development");
        assert_eq!(host.annotations["example.com/owner"], "June");
        assert_eq!(host.daemon_generation, Some(9));
        assert_eq!(host.remote.unwrap().revision, 4);
    }

    #[tokio::test]
    async fn local_mailbox_updates_do_not_require_a_running_ipc_server() {
        let store = Arc::new(FleetStore::new());
        let cfg = FleetConfig {
            refresh_secs: 3600,
            ..FleetConfig::default()
        };
        store
            .upsert_host(local_host(
                &cfg,
                NodeId::generate(),
                0,
                RemoteSnapshot {
                    revision: 0,
                    observed_at: OffsetDateTime::now_utc(),
                    agents: Vec::new(),
                    panes: Vec::new(),
                    sessions: Vec::new(),
                    backends: Vec::new(),
                    pipeline_runs: Vec::new(),
                    owned_tasks: Vec::new(),
                    projects: tend::home_board::ProjectObservation::default(),
                },
                None,
            ))
            .await;
        let mut updates = store.subscribe();
        let agents = tend::Store::shared();
        let (changes, mailbox_changes) = watch::channel(0_u64);
        let (_commands, receiver) = mpsc::channel(1);
        let (stop, shutdown) = broadcast::channel(1);
        let dir = tempfile::tempdir().unwrap();
        let task = LocalTask {
            fleet: cfg,
            store,
            transitions: agents.subscribe(),
            agents,
            backends: Vec::new(),
            collaboration: tend::collaboration::CollaborationStore::in_memory(
                tend::collaboration::CollaborationOptions::default(),
            ),
            client: tend::ipc::Client::new(dir.path().join("absent.sock")),
            mailbox_changes,
            commands: receiver,
            revision: Arc::new(AtomicU64::new(0)),
            identity_error: None,
            shutdown,
        };
        // No new change is required to invalidate pre-existing mailbox reads.
        // The initial revision must be announced even if it was already seen.
        changes.send_replace(42);
        let mut task = task;
        task.mailbox_changes.borrow_and_update();
        let task = tokio::spawn(task.run());
        let update = tokio::time::timeout(Duration::from_secs(1), updates.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(update.host, LOCAL_HOST_ALIAS);
        assert_eq!(update.mailbox_revision, Some(42));
        changes.send_replace(43);
        assert_eq!(
            tokio::time::timeout(Duration::from_secs(1), updates.recv())
                .await
                .unwrap()
                .unwrap()
                .mailbox_revision,
            Some(43)
        );
        drop(changes);
        stop.send(()).unwrap();
        tokio::time::timeout(Duration::from_secs(1), task)
            .await
            .unwrap()
            .unwrap();
    }

    /// A command held behind a decision queue read is not run once its caller
    /// gave up.
    #[tokio::test]
    async fn the_local_manager_drops_an_abandoned_command_held_behind_a_read() {
        let store = Arc::new(FleetStore::new());
        store
            .upsert_host(base_host(
                LOCAL_HOST_ALIAS,
                &FleetHostConfig::default(),
                true,
            ))
            .await;
        let agents = tend::Store::shared();
        let (_changes, mailbox_changes) = watch::channel(0_u64);
        let (commands, receiver) = mpsc::channel(4);
        let (stop, shutdown) = broadcast::channel(1);
        let dir = tempfile::tempdir().unwrap();
        let task = LocalTask {
            fleet: FleetConfig {
                refresh_secs: 3600,
                ..FleetConfig::default()
            },
            store: Arc::clone(&store),
            transitions: agents.subscribe(),
            agents,
            backends: Vec::new(),
            collaboration: tend::collaboration::CollaborationStore::in_memory(
                tend::collaboration::CollaborationOptions::default(),
            ),
            client: tend::ipc::Client::new(dir.path().join("absent.sock")),
            mailbox_changes,
            commands: receiver,
            revision: Arc::new(AtomicU64::new(0)),
            identity_error: None,
            shutdown,
        };
        let command = |operation| {
            let (reply, answer) = oneshot::channel();
            let command = HostCommand {
                expected_node: None,
                operation,
                answer_by: Instant::now() + Duration::from_secs(60),
                reply,
            };
            (command, answer)
        };
        let read = || FleetOperation::DecisionQueue {
            limit: 10,
            external: tend::collaboration::ExternalCards::Include,
        };
        let refreshed = || async {
            let host = store.host_snapshot(LOCAL_HOST_ALIAS).await.unwrap();
            host.received_at.is_some()
        };
        // All queued before the manager starts: the read takes the refresh
        // from the queue itself.
        let (first, first_answer) = command(read());
        let (abandoned, answer) = command(FleetOperation::Refresh);
        drop(answer);
        let (last, last_answer) = command(read());
        for queued in [first, abandoned, last] {
            commands.try_send(queued).ok().unwrap();
        }
        let task = tokio::spawn(task.run());
        for answer in [first_answer, last_answer] {
            let _ = tokio::time::timeout(Duration::from_secs(5), answer)
                .await
                .unwrap()
                .unwrap();
        }
        assert!(!refreshed().await);

        let (wanted, answer) = command(FleetOperation::Refresh);
        commands.try_send(wanted).ok().unwrap();
        tokio::time::timeout(Duration::from_secs(5), answer)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        assert!(refreshed().await);
        stop.send(()).unwrap();
        tokio::time::timeout(Duration::from_secs(5), task)
            .await
            .unwrap()
            .unwrap();
    }

    /// A dashboard follow-up to this machine must go unpinned: the local
    /// manager refuses any node-pinned command, and serves an unpinned one.
    #[tokio::test]
    async fn the_local_manager_refuses_node_pinned_follow_up_reads_and_serves_unpinned_ones() {
        let store = Arc::new(FleetStore::new());
        let cfg = FleetConfig {
            refresh_secs: 3600,
            ..FleetConfig::default()
        };
        let agents = tend::Store::shared();
        let (_changes, mailbox_changes) = watch::channel(0_u64);
        let (commands, receiver) = mpsc::channel(4);
        let (stop, shutdown) = broadcast::channel(1);
        let dir = tempfile::tempdir().unwrap();
        let task = LocalTask {
            fleet: cfg,
            store,
            transitions: agents.subscribe(),
            agents,
            backends: Vec::new(),
            collaboration: tend::collaboration::CollaborationStore::in_memory(
                tend::collaboration::CollaborationOptions::default(),
            ),
            client: tend::ipc::Client::new(dir.path().join("absent.sock")),
            mailbox_changes,
            commands: receiver,
            revision: Arc::new(AtomicU64::new(0)),
            identity_error: None,
            shutdown,
        };
        let task = tokio::spawn(task.run());
        let pane = PaneKey {
            window: WindowKey {
                session: tend::SessionKey {
                    endpoint: tend::BackendEndpoint {
                        host: HostKind::Tmux,
                        socket: "default".into(),
                    },
                    session_id: "$1".into(),
                },
                window_id: "@1".into(),
            },
            pane_id: "%3".into(),
        };
        let read = |expected_node: Option<NodeId>| {
            let (reply, answer) = oneshot::channel();
            let command = HostCommand {
                expected_node,
                operation: FleetOperation::CollaborationGet {
                    pane: pane.clone(),
                    request_id: "dispatch-x".into(),
                    peek: false,
                    device: false,
                },
                answer_by: Instant::now() + Duration::from_secs(60),
                reply,
            };
            (command, answer)
        };
        let (pinned, answer) = read(Some(NodeId::generate()));
        commands.send(pinned).await.unwrap();
        let refused = answer.await.unwrap().unwrap_err();
        assert!(refused.contains("requires a remote relay"), "{refused}");
        let (unpinned, answer) = read(None);
        commands.send(unpinned).await.unwrap();
        let served = tokio::time::timeout(Duration::from_secs(5), answer)
            .await
            .unwrap()
            .unwrap();
        // It reached the local daemon client (absent here), not the refusal.
        if let Err(error) = served {
            assert!(!error.contains("requires a remote relay"), "{error}");
        }
        stop.send(()).unwrap();
        tokio::time::timeout(Duration::from_secs(5), task)
            .await
            .unwrap()
            .unwrap();
    }

    #[tokio::test]
    async fn saturated_host_queue_rejects_work_without_blocking_other_hosts() {
        let (busy, _busy_rx) = mpsc::channel(1);
        let (free, mut free_rx) = mpsc::channel(1);
        let (reply, _result) = oneshot::channel();
        route_host_command(
            &busy,
            HostCommand {
                expected_node: None,
                operation: FleetOperation::Refresh,
                answer_by: Instant::now() + Duration::from_secs(60),
                reply,
            },
        );
        let (reply, result) = oneshot::channel();
        route_host_command(
            &busy,
            HostCommand {
                expected_node: None,
                operation: FleetOperation::Refresh,
                answer_by: Instant::now() + Duration::from_secs(60),
                reply,
            },
        );
        assert!(result.await.unwrap().unwrap_err().contains("queue is full"));
        let (reply, _result) = oneshot::channel();
        route_host_command(
            &free,
            HostCommand {
                expected_node: None,
                operation: FleetOperation::Refresh,
                answer_by: Instant::now() + Duration::from_secs(60),
                reply,
            },
        );
        assert!(matches!(
            free_rx.try_recv().unwrap().operation,
            FleetOperation::Refresh
        ));
        drop(free_rx);
        let (reply, result) = oneshot::channel();
        route_host_command(
            &free,
            HostCommand {
                expected_node: None,
                operation: FleetOperation::Refresh,
                answer_by: Instant::now() + Duration::from_secs(60),
                reply,
            },
        );
        assert!(result.await.unwrap().unwrap_err().contains("unavailable"));
    }

    pub(super) fn host_task(mode: HostAccessMode) -> HostTask {
        let (_commands_tx, commands) = mpsc::channel(1);
        let (_shutdown_tx, shutdown) = broadcast::channel(1);
        HostTask {
            alias: "dev".into(),
            config: FleetHostConfig {
                ssh: "dev.example".into(),
                mode,
                ..FleetHostConfig::default()
            },
            fleet: FleetConfig::default(),
            store: Arc::new(FleetStore::new()),
            permits: Arc::new(Semaphore::new(1)),
            node_registry: Arc::new(RwLock::new(BTreeMap::new())),
            commands,
            shutdown,
        }
    }

    fn work_command(
        args: &[&str],
    ) -> (
        HostCommand,
        oneshot::Receiver<Result<FleetCommandResult, String>>,
    ) {
        let (reply, receiver) = oneshot::channel();
        (
            HostCommand {
                expected_node: None,
                operation: FleetOperation::WorkCommand {
                    args: args.iter().map(ToString::to_string).collect(),
                    stdin: None,
                },
                answer_by: Instant::now() + Duration::from_secs(60),
                reply,
            },
            receiver,
        )
    }

    #[tokio::test]
    async fn work_commands_are_authorized_before_any_transport_is_chosen() {
        let observe = host_task(HostAccessMode::Observe);
        let (command, reply) = work_command(&["work", "pipeline", "set", "--from-json", "-"]);
        assert!(observe.intercept_work_command(command, None).is_none());
        let error = reply.await.unwrap().unwrap_err();
        assert!(error.contains("observe-only"), "{error}");

        let control = host_task(HostAccessMode::Control);
        let (command, reply) = work_command(&["work", "start", "W-1"]);
        assert!(control.intercept_work_command(command, None).is_none());
        let error = reply.await.unwrap().unwrap_err();
        assert!(error.contains("not allowed"), "{error}");

        // A relay that advertises the operation carries it unchanged.
        let capabilities = vec![FLEET_WORK_COMMAND_CAPABILITY.to_string()];
        let (command, _reply) = work_command(&["work", "options", "--json"]);
        let forwarded = control
            .intercept_work_command(command, Some(&capabilities))
            .expect("relay path keeps the command");
        assert!(matches!(
            forwarded.operation,
            FleetOperation::WorkCommand { ref args, stdin: None } if args[1] == "options"
        ));

        // Other operations pass straight through on every host.
        let (reply, _receiver) = oneshot::channel();
        let passthrough = observe.intercept_work_command(
            HostCommand {
                expected_node: None,
                operation: FleetOperation::Refresh,
                answer_by: Instant::now() + Duration::from_secs(60),
                reply,
            },
            None,
        );
        assert!(matches!(
            passthrough.map(|command| command.operation),
            Some(FleetOperation::Refresh)
        ));
        assert!(!relay_supports_work_command(&["capture".to_string()]));
        assert!(relay_supports_work_command(&capabilities));
    }

    /// A signed action never reaches a relay that would not have it verified,
    /// whatever this dashboard last heard about the host.
    #[tokio::test]
    async fn a_persons_signed_action_needs_a_relay_that_has_it_verified() {
        use tend::owner_attestation::{person, Attestation, FLEET_APPROVAL_CAPABILITY};
        let mut task = host_task(HostAccessMode::Control);
        let (commands, receiver) = mpsc::channel(1);
        let (_stop, shutdown) = broadcast::channel(1);
        task.commands = receiver;
        task.shutdown = shutdown;
        task.store
            .upsert_host(base_host("dev", &task.config, true))
            .await;
        let dir = tempfile::tempdir().unwrap();
        let requests = dir.path().join("requests");
        let mut connected = recorded_connection(&requests);
        // An older relay: it verifies approvals only.
        connected.hello = decision_hello(&[FLEET_APPROVAL_CAPABILITY]);
        let served = tokio::spawn(async move {
            let mut desired = true;
            task.serve_connection(connected, &mut desired).await
        });
        let (reply, answer) = oneshot::channel();
        let command = HostCommand {
            expected_node: None,
            operation: FleetOperation::PersonCleanupAttested {
                action: "{}".into(),
                attestation: Attestation {
                    v: 1,
                    payload: "p".into(),
                    sig: "s".into(),
                },
            },
            answer_by: Instant::now() + Duration::from_secs(60),
            reply,
        };
        assert!(commands.send(command).await.is_ok());
        let error = tokio::time::timeout(Duration::from_secs(5), answer)
            .await
            .expect("answered without the relay")
            .unwrap()
            .unwrap_err();
        assert!(error.contains(person::FLEET_CAPABILITY), "{error}");
        assert!(error.contains("nothing was sent"), "{error}");
        served.abort();
        let _ = served.await;
        let sent = std::fs::read_to_string(&requests).unwrap_or_default();
        assert!(!sent.contains("person_cleanup_attested"), "{sent}");
    }

    #[test]
    fn command_streams_are_sanitized_but_not_truncated_or_reflowed() {
        let output = tend::work_control::WorkCommandOutput {
            exit_code: 0,
            stdout: "{\"ok\":true}\n".into(),
            stderr: "warn \u{1b}[31mred\u{1b}[0m\n".into(),
        };
        let result = sanitize_command_result(FleetCommandResult::command(output));
        assert_eq!(result.command_stdout.as_deref(), Some("{\"ok\":true}\n"));
        assert_eq!(result.command_stderr.as_deref(), Some("warn red\n"));
        assert_eq!(result.command_exit_code, Some(0));
    }

    #[test]
    fn ssh_errors_are_classified_without_ansi_controls() {
        assert_eq!(
            classify_error("Permission denied (publickey)"),
            FleetHostState::AuthFailed
        );
        assert_eq!(
            classify_error("fleet protocol mismatch"),
            FleetHostState::VersionSkew
        );
        assert_eq!(classify_error("connection reset"), FleetHostState::Offline);
        assert_eq!(sanitize_remote_error("\u{1b}[31mboom\u{1b}[0m"), "boom");
        let unicode = sanitize_remote_error(&"가".repeat(400));
        assert!(unicode.ends_with('…'));
        assert!(unicode.len() <= FLEET_MAX_DIAGNOSTIC_BYTES + '…'.len_utf8());
    }

    #[test]
    fn reconnect_jitter_is_stable_and_bounded() {
        let base = Duration::from_secs(4);
        let first = deterministic_jitter("dev", base);
        assert_eq!(first, deterministic_jitter("dev", base));
        assert!(first <= Duration::from_secs(1));
    }

    #[tokio::test]
    async fn newer_transition_state_overlays_a_slow_full_snapshot() {
        let store = Store::shared();
        store
            .apply(&AgentEvent::Started {
                id: AgentId {
                    kind: AgentKind::Codex,
                    session_id: "agent-1".into(),
                    surface: None,
                    pane: Some("%1".into()),
                    tmux_socket: Some("default".into()),
                    cwd: Some("/tmp/project".into()),
                },
                at: OffsetDateTime::now_utc(),
            })
            .await;
        let original = store.snapshot().await.pop().unwrap();
        let mut transitioned = original.clone();
        transitioned.state = AgentState::Working;
        let mut other = original.clone();
        other.session_id = "agent-2".into();
        let now = OffsetDateTime::now_utc();
        let current = tend::fleet::RemoteSnapshot {
            revision: 2,
            observed_at: now,
            agents: vec![transitioned],
            panes: Vec::new(),
            sessions: Vec::new(),
            backends: Vec::new(),
            pipeline_runs: Vec::new(),
            owned_tasks: Vec::new(),
            projects: tend::home_board::ProjectObservation::default(),
        };
        let stale_scan = tend::fleet::RemoteSnapshot {
            revision: 1,
            observed_at: now - time::Duration::SECOND,
            agents: vec![original, other],
            panes: Vec::new(),
            sessions: Vec::new(),
            backends: Vec::new(),
            pipeline_runs: Vec::new(),
            owned_tasks: Vec::new(),
            projects: tend::home_board::ProjectObservation::default(),
        };

        let merged = merge_remote_snapshot(Some(current), stale_scan);
        assert_eq!(merged.revision, 2);
        assert_eq!(merged.agents.len(), 2);
        assert_eq!(
            merged
                .agents
                .iter()
                .find(|agent| agent.session_id == "agent-1")
                .unwrap()
                .state,
            AgentState::Working
        );
    }

    #[test]
    fn slow_scans_absorb_timer_ticks_and_repeated_revisions() {
        let now = Instant::now();
        let mut auto = AutoSnapshot::new(Duration::from_secs(10));
        let initial = auto.periodic(now).expect("initial scan");
        assert!(auto.periodic(now + Duration::from_secs(15)).is_none());
        assert!(auto.applied(&initial, 3, now).is_none());

        // The scan sent for a revision covers every repeat of it.
        let resync = auto.ahead(4, now).expect("resync at once");
        for _ in 0..50 {
            assert!(auto.ahead(4, now).is_none());
        }
        assert!(auto.applied(&resync, 4, now).is_none());
        assert!(auto.due(now + AUTO_SNAPSHOT_RETRY).is_none());
        assert!(auto.periodic(now).is_some());
    }

    #[test]
    fn a_stale_scan_waits_before_the_next_resync() {
        let now = Instant::now();
        let mut auto = AutoSnapshot::new(Duration::from_secs(10));
        let mut sent = 0;
        // Every scan comes back at revision 1 while the host reports 2.
        for tick in 0..100 {
            let now = now + Duration::from_millis(100 * tick);
            let mut scan = auto.ahead(2, now);
            while let Some(id) = scan {
                sent += 1;
                assert!(sent <= 2, "one scan per retry window");
                scan = auto.applied(&id, 1, now);
            }
        }
        assert_eq!(sent, 2);
    }

    #[test]
    fn a_failed_scan_is_retried_after_a_pause_without_new_reports() {
        let now = Instant::now();
        let mut auto = AutoSnapshot::new(Duration::from_secs(10));
        let scan = auto.ahead(2, now).unwrap();
        assert!(!auto.failed("someone else's", now));
        assert!(auto.failed(&scan, now));
        assert!(auto.ahead(2, now).is_none());
        assert!(auto.due(now).is_none());
        assert!(auto.due(now + AUTO_SNAPSHOT_RETRY).is_some());
    }

    #[test]
    fn a_lost_scan_times_out_and_its_late_reply_leaves_the_next_one_alone() {
        let now = Instant::now();
        let mut auto = AutoSnapshot::new(Duration::from_secs(10));
        let lost = auto.ahead(2, now).unwrap();
        let expired = now + AUTO_SNAPSHOT_TIMEOUT;
        assert!(auto.periodic(now + AUTO_SNAPSHOT_TIMEOUT / 2).is_none());
        assert!(auto.due(expired).is_none());
        let retry_at = expired + AUTO_SNAPSHOT_RETRY;
        let next = auto.due(retry_at).expect("retried after the pause");
        assert!(auto.applied(&lost, 1, retry_at).is_none());
        assert!(!auto.failed(&lost, retry_at));
        assert!(auto.periodic(retry_at).is_none(), "still in flight");
        assert!(auto.applied(&next, 2, retry_at).is_none());

        // The timer recovers a lost scan without any revision outstanding.
        let lost = auto.periodic(retry_at).unwrap();
        let recovered = auto.periodic(retry_at + AUTO_SNAPSHOT_TIMEOUT).unwrap();
        assert_ne!(lost, recovered);

        let long = AutoSnapshot::new(Duration::from_secs(90));
        assert_eq!(long.timeout, Duration::from_secs(90));
    }

    #[test]
    fn a_stale_reply_keeps_its_target_until_the_revision_held_catches_up() {
        let now = Instant::now();
        let mut auto = AutoSnapshot::new(Duration::from_secs(10));
        let stale = auto.ahead(7, now).unwrap();
        assert!(auto.applied(&stale, 5, now).is_none());
        assert!(auto.behind(5));

        // No further report is needed for the retry to be sent for it.
        assert!(auto.due(now).is_none());
        let retry_at = now + AUTO_SNAPSHOT_RETRY;
        let retry = auto.due(retry_at).expect("retried after the pause");
        assert_eq!(auto.inflight.as_ref().unwrap().target, Some(7));
        assert!(auto.behind(6));
        assert!(auto.applied(&retry, 7, retry_at).is_none());
        assert!(!auto.behind(7));
        assert!(auto.due(retry_at + AUTO_SNAPSHOT_RETRY_MAX).is_none());
    }

    #[test]
    fn repeated_stale_replies_back_off_up_to_a_limit() {
        let mut now = Instant::now();
        let mut auto = AutoSnapshot::new(Duration::from_secs(10));
        let mut scan = auto.ahead(2, now).unwrap();
        for pause in [5, 10, 20, 40, 60, 60].map(Duration::from_secs) {
            assert!(auto.applied(&scan, 1, now).is_none());
            now += pause;
            let early = now.checked_sub(Duration::from_millis(1)).unwrap();
            assert!(auto.due(early).is_none());
            scan = auto.due(now).expect("retried after the pause");
            assert_eq!(auto.inflight.as_ref().unwrap().target, Some(2));
        }

        // Reaching the target starts the pauses over.
        assert!(auto.applied(&scan, 2, now).is_none());
        let scan = auto.ahead(3, now).unwrap();
        assert!(auto.applied(&scan, 2, now).is_none());
        assert!(auto.due(now + AUTO_SNAPSHOT_RETRY).is_some());
    }

    #[test]
    fn an_untargeted_scan_that_fails_or_is_lost_is_retried_with_backoff() {
        let now = Instant::now();
        let mut auto = AutoSnapshot::new(Duration::from_secs(10));
        let initial = auto.periodic(now).unwrap();
        assert!(auto.failed(&initial, now));
        assert!(auto.due(now).is_none());
        let sent = now + AUTO_SNAPSHOT_RETRY;
        assert!(auto.due(sent).is_some());

        // That one is lost: the retry waits for its deadline, then longer.
        let expired = sent + AUTO_SNAPSHOT_TIMEOUT;
        assert!(auto.due(expired).is_none());
        assert!(auto.due(expired + AUTO_SNAPSHOT_RETRY).is_none());
        let sent = expired + AUTO_SNAPSHOT_RETRY * 2;
        let recovered = auto.due(sent).expect("retried after a longer pause");
        assert!(auto.applied(&recovered, 0, sent).is_none());
        assert!(auto.due(sent + AUTO_SNAPSHOT_RETRY_MAX).is_none());

        // An explicit refresh answered during the pause makes up for it.
        let failed = auto.periodic(sent).unwrap();
        assert!(auto.failed(&failed, sent));
        assert!(auto.applied("explicit", 0, sent).is_none());
        assert!(auto.due(sent + AUTO_SNAPSHOT_RETRY_MAX).is_none());
    }

    fn remote_at(revision: u64) -> RemoteSnapshot {
        RemoteSnapshot {
            revision,
            observed_at: OffsetDateTime::now_utc(),
            agents: Vec::new(),
            panes: Vec::new(),
            sessions: Vec::new(),
            backends: Vec::new(),
            pipeline_runs: Vec::new(),
            owned_tasks: Vec::new(),
            projects: tend::home_board::ProjectObservation::default(),
        }
    }

    /// A connection whose requests end up in `requests`, never answered.
    pub(super) fn recorded_connection(requests: &Path) -> Connected {
        // fd 3 keeps the output pipe open: its end would mean a closed relay.
        let mut child = Command::new("sh")
            .args(["-c", "exec 3>&1; exec cat > \"$1\"", "sh"])
            .arg(requests)
            .kill_on_drop(true)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        Connected {
            stdin: child.stdin.take().unwrap(),
            reader: BufReader::new(child.stdout.take().unwrap()),
            child: child.into(),
            stderr: StderrTail::read(tokio::io::empty()),
            hello: decision_hello(FLEET_CAPABILITIES),
            last_frame: Instant::now(),
            decision_queues: HashMap::new(),
            decision_reuse: DecisionQueueReuse::default(),
            decision_batch: decision_batch::DecisionBatcher::default(),
            auto_snapshot: AutoSnapshot::new(Duration::from_secs(10)),
            snapshots: SnapshotBases::default(),
        }
    }

    /// The ids of the complete snapshot requests recorded so far.
    fn recorded_snapshots(requests: &Path) -> Vec<String> {
        std::fs::read_to_string(requests)
            .unwrap_or_default()
            .split_inclusive('\n')
            .filter(|line| line.ends_with('\n'))
            .filter_map(|line| match serde_json::from_str(line).unwrap() {
                RelayRequest::Snapshot { request_id, .. } => Some(request_id),
                _ => None,
            })
            .collect()
    }

    /// The snapshot requests recorded so far, as sent.
    fn recorded_snapshot_requests(requests: &Path) -> Vec<serde_json::Value> {
        std::fs::read_to_string(requests)
            .unwrap_or_default()
            .lines()
            .map(|line| serde_json::from_str::<serde_json::Value>(line).unwrap())
            .filter(|request| request["kind"] == "snapshot")
            .collect()
    }

    fn agent_saying(session: &str, response: &str) -> tend::Agent {
        serde_json::from_value(serde_json::json!({
            "kind": "codex", "agent_session_id": session, "pane": "%1", "state": "working",
            "started_at": "2026-12-14T00:00:00Z", "last_activity_at": "2026-12-14T00:00:00Z",
            "state_entered_at": "2026-12-14T00:00:00Z", "last_response": response,
        }))
        .unwrap()
    }

    /// Over a relay that offers deltas, each poll names the newest snapshot
    /// held and a delta on it lands as the whole snapshot; a delta on a
    /// basis no longer held fails that scan and the next asks for it whole.
    #[tokio::test]
    #[allow(clippy::too_many_lines)] // three polls, each sent and answered
    async fn a_snapshot_delta_lands_as_the_whole_snapshot() {
        let task = host_task(HostAccessMode::Observe);
        task.store
            .upsert_host(base_host("dev", &task.config, true))
            .await;
        let dir = tempfile::tempdir().unwrap();
        let requests = dir.path().join("requests");
        let mut connected = recorded_connection(&requests);
        let mut pending = HashMap::new();
        let mut first = remote_at(1);
        first.agents = vec![agent_saying("one", "same"), agent_saying("two", "old")];
        let mut second = remote_at(2);
        second.agents = vec![agent_saying("one", "same"), agent_saying("two", "new")];
        let held = |task: &HostTask| {
            let task_store = Arc::clone(&task.store);
            async move {
                let remote = task_store
                    .host_snapshot("dev")
                    .await
                    .unwrap()
                    .remote
                    .unwrap();
                let responses = remote
                    .agents
                    .iter()
                    .map(|agent| agent.last_response.clone().unwrap())
                    .collect::<Vec<_>>();
                (remote.revision, responses)
            }
        };

        let initial = connected.auto_snapshot.periodic(Instant::now()).unwrap();
        send_auto_snapshot(&mut connected, Some(initial.clone()))
            .await
            .unwrap();
        task.handle_frame(
            RelayFrame::Snapshot {
                request_id: initial,
                snapshot: first.clone(),
                trusted_hubs: None,
                token: Some("t1".into()),
            },
            &mut connected,
            &mut pending,
        )
        .await
        .unwrap();
        assert_eq!(held(&task).await, (1, vec!["same".into(), "old".into()]));

        let next = connected.auto_snapshot.periodic(Instant::now()).unwrap();
        send_auto_snapshot(&mut connected, Some(next.clone()))
            .await
            .unwrap();
        let delta = tend::fleet::RemoteSnapshotDelta::between(&first, &second).unwrap();
        task.handle_frame(
            RelayFrame::SnapshotDelta {
                request_id: next,
                basis: "t1".into(),
                token: "t2".into(),
                delta: Box::new(tend::fleet::as_received(&delta).unwrap()),
                trusted_hubs: None,
            },
            &mut connected,
            &mut pending,
        )
        .await
        .unwrap();
        assert_eq!(held(&task).await, (2, vec!["same".into(), "new".into()]));
        assert_eq!(connected.snapshots.latest(), Some("t2"));

        let stale = connected.auto_snapshot.periodic(Instant::now()).unwrap();
        send_auto_snapshot(&mut connected, Some(stale.clone()))
            .await
            .unwrap();
        task.handle_frame(
            RelayFrame::SnapshotDelta {
                request_id: stale,
                basis: "gone".into(),
                token: "t3".into(),
                delta: Box::new(delta),
                trusted_hubs: None,
            },
            &mut connected,
            &mut pending,
        )
        .await
        .unwrap();
        assert!(connected.auto_snapshot.inflight.is_none());
        assert_eq!(held(&task).await.0, 2, "an unusable delta changes nothing");
        assert_eq!(connected.snapshots.latest(), None);
        let retry = connected.auto_snapshot.start(false, Instant::now());
        send_auto_snapshot(&mut connected, Some(retry))
            .await
            .unwrap();

        let Connected {
            mut child, stdin, ..
        } = connected;
        drop(stdin);
        child.wait().await.unwrap();
        let sent = recorded_snapshot_requests(&requests);
        let bases = sent
            .iter()
            .map(|request| (request["delta"] == true, request["basis"].as_str()))
            .collect::<Vec<_>>();
        assert_eq!(
            bases,
            [
                (true, None),
                (true, Some("t1")),
                (true, Some("t2")),
                (true, None)
            ]
        );
    }

    /// A relay without the capability gets the request it always got.
    #[tokio::test]
    async fn an_older_relay_is_asked_for_the_whole_snapshot() {
        let dir = tempfile::tempdir().unwrap();
        let requests = dir.path().join("requests");
        let mut connected = recorded_connection(&requests);
        connected.hello = decision_hello(&[]);
        connected.snapshots.insert("t1".into(), remote_at(1));
        send_auto_snapshot(&mut connected, Some("s".into()))
            .await
            .unwrap();
        let Connected {
            mut child, stdin, ..
        } = connected;
        drop(stdin);
        child.wait().await.unwrap();
        assert_eq!(
            recorded_snapshot_requests(&requests),
            [serde_json::json!({"kind": "snapshot", "request_id": "s"})]
        );
    }

    #[tokio::test]
    async fn a_burst_of_ahead_keepalives_costs_one_trailing_scan() {
        let task = host_task(HostAccessMode::Observe);
        let mut host = base_host("dev", &task.config, true);
        host.remote = Some(remote_at(0));
        task.store.upsert_host(host).await;
        let dir = tempfile::tempdir().unwrap();
        let requests = dir.path().join("requests");
        let mut connected = recorded_connection(&requests);
        let mut pending = HashMap::new();
        let mut updates = task.store.subscribe();
        let keepalive = |revision| RelayFrame::Keepalive {
            revision,
            observed_at: OffsetDateTime::now_utc(),
            mailbox_revision: Some(revision),
        };
        let snapshot = |request_id: &str, revision| RelayFrame::Snapshot {
            request_id: request_id.into(),
            snapshot: remote_at(revision),
            trusted_hubs: None,
            token: None,
        };

        let initial = connected.auto_snapshot.periodic(Instant::now()).unwrap();
        send_auto_snapshot(&mut connected, Some(initial.clone()))
            .await
            .unwrap();
        for revision in 1..=20 {
            task.handle_frame(keepalive(revision), &mut connected, &mut pending)
                .await
                .unwrap();
        }
        // Every mailbox change still reaches readers and ends queue reuse.
        assert_eq!(connected.decision_reuse.epoch, 20);
        let mut mailbox = Vec::new();
        while let Ok(update) = updates.try_recv() {
            mailbox.extend(update.mailbox_revision);
        }
        assert_eq!(mailbox, (1..=20).collect::<Vec<u64>>());

        // An explicit refresh answered meanwhile is not the scan in flight.
        let (reply, refreshed) = oneshot::channel();
        pending.insert(
            "explicit".into(),
            PendingRequest::new(PendingReply::Refresh(reply), Duration::from_secs(10)),
        );
        task.handle_frame(snapshot("explicit", 5), &mut connected, &mut pending)
            .await
            .unwrap();
        assert!(refreshed.await.unwrap().is_ok());
        let inflight = |connected: &Connected| {
            connected
                .auto_snapshot
                .inflight
                .as_ref()
                .map(|scan| scan.id.clone())
        };
        assert_eq!(inflight(&connected), Some(initial.clone()));

        task.handle_frame(snapshot(&initial, 10), &mut connected, &mut pending)
            .await
            .unwrap();
        let trailing = inflight(&connected).expect("one trailing scan");
        for revision in 21..=40 {
            task.handle_frame(keepalive(revision), &mut connected, &mut pending)
                .await
                .unwrap();
        }
        task.handle_frame(snapshot(&trailing, 30), &mut connected, &mut pending)
            .await
            .unwrap();
        assert_eq!(inflight(&connected), None);
        assert_eq!(connected.auto_snapshot.wanted, Some(40));

        let Connected {
            mut child, stdin, ..
        } = connected;
        drop(stdin);
        child.wait().await.unwrap();
        assert_eq!(recorded_snapshots(&requests), [initial, trailing]);
    }

    #[tokio::test]
    async fn a_host_known_to_be_ahead_is_not_online_until_a_snapshot_catches_up() {
        let task = host_task(HostAccessMode::Observe);
        let mut host = base_host("dev", &task.config, true);
        host.remote = Some(remote_at(0));
        task.store.upsert_host(host).await;
        let dir = tempfile::tempdir().unwrap();
        let mut connected = recorded_connection(&dir.path().join("requests"));
        let mut pending = HashMap::new();
        let snapshot = |request_id: &str, revision| RelayFrame::Snapshot {
            request_id: request_id.into(),
            snapshot: remote_at(revision),
            trusted_hubs: None,
            token: None,
        };

        // A refused initial scan leaves a retry behind.
        let initial = connected.auto_snapshot.periodic(Instant::now()).unwrap();
        let refused = RelayFrame::Error {
            request_id: initial,
            code: "snapshot_failed".into(),
            message: "busy".into(),
        };
        task.handle_frame(refused, &mut connected, &mut pending)
            .await
            .unwrap();
        let retry_at = Instant::now() + AUTO_SNAPSHOT_RETRY;
        let retry = connected.auto_snapshot.due(retry_at).expect("retried");

        let keepalive = RelayFrame::Keepalive {
            revision: 3,
            observed_at: OffsetDateTime::now_utc(),
            mailbox_revision: None,
        };
        task.handle_frame(keepalive, &mut connected, &mut pending)
            .await
            .unwrap();
        // The second reply is the trailing scan's, stale as well.
        let mut scan = Some(retry);
        for revision in [1, 2] {
            let id = scan.take().expect("a scan in flight");
            task.handle_frame(snapshot(&id, revision), &mut connected, &mut pending)
                .await
                .unwrap();
            let host = task.store.host_snapshot("dev").await.unwrap();
            assert_eq!(host.remote.unwrap().revision, revision);
            assert_eq!(host.state, FleetHostState::Degraded);
            assert_eq!(host.error.as_deref(), Some(REMOTE_AHEAD));
            scan = connected
                .auto_snapshot
                .inflight
                .as_ref()
                .map(|scan| scan.id.clone());
        }
        assert_eq!(scan, None);

        // An explicit refresh is answered and settles it like any other.
        let (reply, refreshed) = oneshot::channel();
        pending.insert(
            "explicit".into(),
            PendingRequest::new(PendingReply::Refresh(reply), Duration::from_secs(10)),
        );
        task.handle_frame(snapshot("explicit", 3), &mut connected, &mut pending)
            .await
            .unwrap();
        assert!(refreshed.await.unwrap().is_ok());
        let host = task.store.host_snapshot("dev").await.unwrap();
        assert_eq!(host.state, FleetHostState::Online);
        assert_eq!(host.error, None);
        let later = Instant::now() + AUTO_SNAPSHOT_RETRY_MAX;
        assert!(connected.auto_snapshot.due(later).is_none());
    }

    #[tokio::test]
    async fn explicit_refreshes_are_sent_while_a_background_scan_is_in_flight() {
        let mut task = host_task(HostAccessMode::Observe);
        let (commands, receiver) = mpsc::channel(4);
        let (_stop, shutdown) = broadcast::channel(1);
        task.commands = receiver;
        task.shutdown = shutdown;
        task.fleet.refresh_secs = 3600;
        task.fleet.keepalive_secs = 3600;
        let dir = tempfile::tempdir().unwrap();
        let requests = dir.path().join("requests");
        let connected = recorded_connection(&requests);
        let served = tokio::spawn(async move {
            let mut desired = true;
            task.serve_connection(connected, &mut desired).await
        });
        let mut replies = Vec::new();
        for _ in 0..2 {
            let (reply, receiver) = oneshot::channel();
            let command = HostCommand {
                expected_node: None,
                operation: FleetOperation::Refresh,
                answer_by: Instant::now() + Duration::from_secs(60),
                reply,
            };
            assert!(commands.send(command).await.is_ok());
            replies.push(receiver);
        }
        tokio::time::timeout(Duration::from_secs(5), async {
            while recorded_snapshots(&requests).len() < 3 {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("the initial scan and both refreshes are sent");
        let mut ids = recorded_snapshots(&requests);
        ids.sort();
        ids.dedup();
        assert_eq!(ids.len(), 3);

        let (reply, _disconnected) = oneshot::channel();
        let command = HostCommand {
            expected_node: None,
            operation: FleetOperation::Disconnect,
            answer_by: Instant::now() + Duration::from_secs(60),
            reply,
        };
        assert!(commands.send(command).await.is_ok());
        served.await.unwrap().unwrap();
        for reply in replies {
            assert!(reply.await.unwrap().is_err(), "each waits for its own scan");
        }
    }

    #[test]
    fn command_deadlines_release_pending_callers() {
        let (reply, mut response) = oneshot::channel();
        let now = Instant::now();
        let mut pending = HashMap::from([(
            "request".into(),
            PendingRequest {
                reply: PendingReply::Command(reply),
                deadline: now,
                decision_queue: None,
                followers: Vec::new(),
                changes_queue: false,
            },
        )]);
        expire_pending(&mut pending, now, 7);
        assert!(pending.is_empty());
        let error = response.try_recv().unwrap().unwrap_err();
        assert_eq!(error, "remote command timed out after 7 seconds");
    }
}
