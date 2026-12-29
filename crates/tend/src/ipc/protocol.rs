use super::*;

#[derive(Debug, thiserror::Error)]
pub enum RuntimeError {
    #[error("i/o error: {0}")]
    Io(#[from] std::io::Error),

    #[error("json error: {0}")]
    Json(#[from] serde_json::Error),

    #[error("socket already exists and is in use at {0}; another daemon may be running")]
    SocketInUse(PathBuf),

    #[error(
        "daemon not reachable at {} — is `tendd` running? (start it with `tend daemon start`, run `tend doctor`, or set TEND_SOCKET)",
        .0.display()
    )]
    NotConnected(PathBuf),

    #[error("ipc message exceeds {0} bytes")]
    MessageTooLarge(usize),

    #[error("ipc request timed out after {0:?}")]
    Timeout(Duration),

    /// The daemon answered, and said no. Carries the server's own message so
    /// a refusal reaches the user as a refusal instead of being flattened
    /// into an empty result — see [`decode_agents`].
    #[error("{0}")]
    Daemon(String),

    /// The connection closed before any answer arrived: tendd stopped or
    /// restarted mid-request. Distinct from a malformed answer, so a caller
    /// can tell "ask again" from "something is broken".
    #[error("tendd closed the connection before answering (it may be restarting); retry")]
    Disconnected,
}

impl RuntimeError {
    pub(super) fn is_client_disconnect(&self) -> bool {
        matches!(self, Self::Io(e) if is_client_disconnect(e))
    }
}

#[derive(Debug, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub(super) enum RequestBody {
    Ingest {
        event: AgentEvent,
        #[serde(default)]
        launch_id: Option<String>,
        #[serde(default)]
        ask_entry: Option<String>,
    },
    Snapshot {
        #[serde(default)]
        launch_identity: bool,
        /// Write each agent with its own list of the fields a reader other
        /// than the operator never gets (a Fleet relay's public agent view,
        /// [`crate::state::Agent::public_omit`]).
        #[serde(default)]
        public_omissions: bool,
    },
    InvalidateAgentDirectory,
    AgentFind {
        query: String,
        limit: usize,
        #[serde(default)]
        exclude_sessions: Vec<String>,
        #[serde(default)]
        refresh: bool,
    },
    /// Ask the room's namespace arbiter for a handle. The daemon is the only
    /// place that sees pane options, registered identities, and handles
    /// promised to callers that have not written them yet.
    CollaborationIssueHandle {
        pane: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        socket: Option<String>,
        request: collaboration::HandleRequest,
    },
    /// `turn_evidence_v1`: the calls `session_id` made since `since`
    /// (RFC 3339, the reviewed prompt's time) and their results, from this
    /// host's own records.
    TurnEvidence {
        session_id: String,
        /// When the prompt being reviewed was submitted; required.
        since: String,
    },
    /// Record a claim that a result needs review (`review_items_v1`).
    ReviewCreate {
        review: Box<crate::review::NewReview>,
    },
    ReviewEvidenceDiff {
        review_id: String,
        #[serde(default)]
        host: Option<String>,
    },
    ReviewGet {
        id: String,
    },
    /// Newest first, at most `review::MAX_LIST_LIMIT`.
    ReviewList {
        #[serde(default)]
        open_only: bool,
        #[serde(default)]
        oldest_first: bool,
        #[serde(default = "default_review_list_limit")]
        limit: usize,
        #[serde(default)]
        offset: usize,
    },
    /// Open count and oldest open request time, for status surfaces.
    ReviewSummary,
    ReviewDispose {
        id: String,
        disposition: crate::review::ReviewAction,
        by: crate::review::ReviewActor,
        #[serde(default)]
        note: Option<String>,
    },
    /// `decision_submission_v1`: a disposition checked and recorded in the
    /// store's transaction ([`crate::review::ReviewStore::dispose_submitted`]);
    /// its own kind, so an older daemon refuses it outright.
    ReviewDisposeSubmitted {
        id: String,
        disposition: crate::review::ReviewAction,
        by: crate::review::ReviewActor,
        #[serde(default)]
        note: Option<String>,
        #[serde(default)]
        generation: Option<u64>,
        submission: crate::decision::Submission,
    },
    /// Record a claim and its disposition together (`review_record_v1`):
    /// `review.requested_by` both asks and decides. Needs an idempotency key.
    ReviewRecord {
        review: Box<crate::review::NewReview>,
        disposition: crate::review::DispositionKind,
        #[serde(default)]
        note: Option<String>,
    },
    /// Everything pending on the person, in one ordered list
    /// (`decision_queue_v1`).
    ///
    /// Human requests come only to an operator-console origin, as with any
    /// listing past the caller's own mailbox; other callers get reviews and
    /// waiting agents, with the human source named as unavailable.
    ProviderPermissionWait {
        agent: crate::AgentId,
        tool: String,
        detail: String,
    },
    ProviderPermissionDecide {
        id: uuid::Uuid,
        session_id: String,
        choice: crate::provider_approval::Choice,
    },
    /// A paired device's capture of the exact pane `pane`, relayed over
    /// Fleet: this daemon captures the pane itself (it must be listed by
    /// the backend now) and returns its sanitized text with this daemon's
    /// external row ids redacted
    /// ([`crate::collaboration::redact::DEVICE_REDACTION_CAPABILITY`]); no
    /// raw bytes, and no text from the caller. Refused to an agent caller.
    DeviceCapture {
        pane: crate::topology::PaneKey,
    },
    #[cfg(feature = "dashboard")]
    HomeWhy {
        hosts: Option<Vec<String>>,
    },
    #[cfg(feature = "dashboard")]
    HomeTurn {
        #[serde(default)]
        details: bool,
    },
    #[cfg(feature = "dashboard")]
    HomeLater {
        request: crate::home_board::LaterRequest,
    },
    #[cfg(feature = "dashboard")]
    HomeOlder {
        request: collaboration::older::Request,
        surface: String,
    },
    #[cfg(feature = "dashboard")]
    HomeTriage {
        request: crate::home_board::triage::Batch,
    },
    /// Dismiss seen: fold the Older and Unknown rows, or undo one dismissal.
    #[cfg(feature = "dashboard")]
    HomeDismissSeen {
        request: crate::home_board::dismiss::Request,
    },
    #[cfg(feature = "dashboard")]
    HomeOutside {
        request: collaboration::outside::Change,
    },
    /// Check the live local CLI caller before it uses the dashboard credential.
    ExternalOwnerCheck,
    DecisionOutside {
        action: collaboration::outside::OnHost,
    },
    DecisionOlder {
        action: collaboration::older::OnHost,
    },
    DecisionQueue {
        #[serde(default = "default_review_list_limit")]
        limit: usize,
        #[serde(default)]
        origin: Option<collaboration::CollaborationOrigin>,
        /// External participants' cards: left out (`hide`) or alone
        /// (`only`) for a paired device read relayed over Fleet. An older
        /// tendd ignores it and answers the whole queue.
        #[serde(default)]
        external: collaboration::ExternalCards,
        /// The `decision_queue_token` of a prior read. When this fresh read
        /// still has it, the reply carries only the token and
        /// `decision_queue_unchanged`. Older daemons ignore it and answer
        /// in full.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        if_unchanged: Option<String>,
        /// Audit-only hint: `tend relay` is reading for a Fleet controller.
        /// Caller-declared and unverified; it only tags the console read's
        /// audit line (`decision_relay`) and changes nothing else. Older
        /// daemons ignore it.
        #[serde(default)]
        relay: bool,
    },
    /// Two or three filters' `decision_queue` reads for `tend relay`, from
    /// one registry snapshot ([`DECISION_QUEUE_BATCH_CAPABILITY`]). The
    /// operator console only; each read is audited as its own relay-tagged
    /// `decision_queue` read. Checked by
    /// [`crate::fleet::validate_decision_batch`] under the first read's id.
    DecisionQueues {
        #[serde(default)]
        origin: Option<collaboration::CollaborationOrigin>,
        reads: Vec<crate::fleet::DecisionQueueBatchRead>,
    },
    /// Decided review items and answered human requests, newest first
    /// (`decision_queue_v1`).
    DecisionHistory {
        #[serde(default = "default_review_list_limit")]
        limit: usize,
        #[serde(default)]
        origin: Option<collaboration::CollaborationOrigin>,
        /// Also list the items tendd closed itself
        /// (`decision_history_closures_v1`).
        #[serde(default)]
        include_closures: bool,
        /// Leave external participants' cards out (a paired device's read
        /// relayed over Fleet). An older tendd ignores it.
        #[serde(default)]
        hide_external: bool,
    },
    ReviewSubmissionCheck {
        check: crate::decision::ReviewSubmissionCheck,
        /// A paired device's read relayed over Fleet: the receipt comes back
        /// with this daemon's external row ids redacted.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        device: bool,
    },
    StartRecovery {
        recovery: crate::collaboration::start_failed::StartRecovery,
        target: crate::NodeId,
    },
    /// A task that did not start before its agent had a pane
    /// (`start_failed_card_v1`): open, or refresh, its Your turn item
    /// (Retry, Edit draft, Discard). Refused from an agent's pane.
    StartFailed {
        report: Box<collaboration::start_failed::StartFailureReport>,
    },
    /// The task's agent started: close its open "did not start" item.
    StartSettled {
        identity: crate::work::WorkIdentity,
        /// From a Retry: the generation it was for.
        #[serde(default)]
        attempt: Option<u64>,
    },
    /// Close the human items tendd opened itself that can no longer matter
    /// (`system_ask_cleanup_v1`): merged duplicates, ones whose original
    /// request moved on, and stale ones nobody is left to act on. Without
    /// `apply`, only reports what it would close. Refused to an origin that
    /// speaks for a pane agent. The console origin is declared, not
    /// authenticated (as for reading the queue), so this is not an
    /// authorization boundary: an agent that declares it can run the
    /// cleanup. That grants nothing past the rules, which close only what
    /// tendd itself would and never answer anything; an applied run goes in
    /// the collaboration ledger with the OS-observed caller.
    SystemAskCleanup {
        #[serde(default)]
        apply: bool,
        #[serde(default)]
        origin: Option<collaboration::CollaborationOrigin>,
    },
    /// Keep one unanswerable question in the person's turn until its
    /// subject is seen alive and gone again (`subject_check_v1`). The
    /// console origin is required, as for `system_ask_cleanup`.
    /// Also `fleet_decision_keep` (`decision_via_fleet_v1`): the same Keep,
    /// sent by a Fleet relay under a kind an older daemon refuses.
    #[serde(alias = "fleet_decision_keep")]
    DecisionKeep {
        request_id: String,
        episode: String,
        #[serde(default)]
        origin: Option<collaboration::CollaborationOrigin>,
        /// Sent by a Fleet relay for another host's controller: recorded
        /// in the collaboration audit, never trusted for authority, only to
        /// take some away: a paired device's (`surface: "ios"`) reads an
        /// external participant's card as an unknown id.
        #[serde(default)]
        via_fleet: Option<crate::collaboration_audit::FleetVia>,
    },
    /// Close exactly these `(request id, episode)` pairs, each still open,
    /// unanswerable, in that episode and not kept, with the reply Dismiss
    /// sends (`close_unanswerable_v1`, only while `[review]
    /// close_unanswerable` is on). The console origin is required.
    /// Also `fleet_decision_close_unanswerable` (`decision_via_fleet_v1`).
    #[serde(alias = "fleet_decision_close_unanswerable")]
    DecisionCloseUnanswerable {
        items: Vec<collaboration::subject_check::CloseItem>,
        #[serde(default)]
        origin: Option<collaboration::CollaborationOrigin>,
        /// The surface the person closed from: `cli` (the default),
        /// `web`, `mac` or `ios`.
        #[serde(default)]
        by_label: Option<String>,
        /// Who closed them, as the surface authenticated them; recorded as
        /// each closure's `actor`.
        #[serde(default)]
        actor: Option<String>,
        /// As for `decision_keep`.
        #[serde(default)]
        via_fleet: Option<crate::collaboration_audit::FleetVia>,
    },
    /// Record that the person saw one open FYI (`collaboration_fyi_v1`):
    /// it leaves the queue on every client. Refused on a decision. The
    /// console origin is required, as for `decision_keep`.
    /// Also `fleet_decision_seen` (`fleet_decision_seen_v1`), sent by a
    /// Fleet relay.
    #[serde(alias = "fleet_decision_seen")]
    DecisionSeen {
        request_id: String,
        #[serde(default)]
        origin: Option<collaboration::CollaborationOrigin>,
        /// `cli` (the default), `mac`, `web` or `ios`.
        #[serde(default)]
        by_label: Option<String>,
        /// Who saw it, as the surface authenticated them.
        #[serde(default)]
        actor: Option<String>,
        /// As for `decision_keep`.
        #[serde(default)]
        via_fleet: Option<crate::collaboration_audit::FleetVia>,
    },
    /// Decline one open question as the operator console
    /// (`decision_decline_v1`): what the dashboard's
    /// `POST /api/decisions/requests/{id}` with `declined` records, for the
    /// CLI. Its asker gets `note`, or the standard declined reply, whether
    /// or not it is still live. Recorded only while the question is still
    /// at `generation`. The console origin is required, and a caller in an
    /// agent's pane or under an agent process is refused: the person
    /// declines, an agent does not.
    DecisionDecline {
        request_id: String,
        generation: u64,
        #[serde(default)]
        note: Option<String>,
        #[serde(default)]
        origin: Option<collaboration::CollaborationOrigin>,
    },
    /// Seen for one of another Fleet host's FYIs, sent from here over Fleet
    /// (`collaboration_fyi_v1`). As for `decision_keep_on_host`.
    DecisionSeenOnHost {
        host: String,
        request_id: String,
        #[serde(default)]
        origin: Option<collaboration::CollaborationOrigin>,
        /// `cli` (the default) or `mac`.
        #[serde(default)]
        by_label: Option<String>,
    },
    /// Keep one of another Fleet host's unanswerable questions, sent from
    /// here over Fleet (`decision_on_host_v1`): what the dashboard's
    /// `POST /api/decisions/keep` with `host` does, for the CLI. The console
    /// origin is required, and a caller in an agent's pane or under an agent
    /// process is refused: over this socket an agent could otherwise decide
    /// for the person on every host.
    /// Without `episode`, the one the question is folded in there now, as
    /// that host's queue lists it.
    DecisionKeepOnHost {
        host: String,
        request_id: String,
        #[serde(default)]
        episode: Option<String>,
        #[serde(default)]
        origin: Option<collaboration::CollaborationOrigin>,
    },
    /// Close one question on another Fleet host (`decision_on_host_v1`),
    /// exactly as Close all would close it there, under that host's rules:
    /// only while it is folded, in that episode and not kept. One question
    /// at a time, by id; Close all stays on the dashboard. As for
    /// `decision_keep_on_host`.
    DecisionCloseOnHost {
        host: String,
        request_id: String,
        #[serde(default)]
        episode: Option<String>,
        #[serde(default)]
        origin: Option<collaboration::CollaborationOrigin>,
    },
    /// Durable Work records, backlog order (`work_backlog_v1`). With
    /// `stage`, only records at that stage.
    WorkBacklog {
        #[serde(default)]
        stage: Option<crate::work::WorkStage>,
    },
    /// `work_queue_v1`: the queue, in order, with each waiting item's
    /// reason. Finished items only with `include_finished`.
    WorkQueueList {
        #[serde(default)]
        include_finished: bool,
    },
    /// `work_queue_v1`: add one item. The target is resolved here (a pane
    /// to its agent session, a new Work to its id).
    WorkQueueAdd {
        item: crate::work_queue::QueueAddRequest,
    },
    /// `work_queue_v1`: edit a waiting item made at `expected_revision`.
    WorkQueueEdit {
        id: String,
        #[serde(default)]
        expected_revision: Option<u64>,
        edit: crate::work_queue::QueueEditRequest,
    },
    /// `work_queue_v1`: move a waiting item to a 0-based place among the
    /// items not finished.
    WorkQueueMove {
        id: String,
        #[serde(default)]
        expected_revision: Option<u64>,
        to: usize,
    },
    /// `work_queue_v1`: cancel a waiting item (kept for status).
    WorkQueueCancel {
        id: String,
        #[serde(default)]
        expected_revision: Option<u64>,
    },
    /// `work_queue_v1`: forget an item that is not being dispatched. One
    /// whose attempt may have reached the agent needs `ack_duplicate_risk`.
    WorkQueueRemove {
        id: String,
        #[serde(default)]
        ack_duplicate_risk: bool,
    },
    /// `work_queue_v1`: dispatch one item now, ahead of the queue order and
    /// the launch throttle but never past a safety gate. A failed or
    /// cancelled item gets a new attempt; an uncertain one only with
    /// `allow_duplicate`.
    WorkQueueRunNow {
        id: String,
        #[serde(default)]
        expected_revision: Option<u64>,
        #[serde(default)]
        allow_duplicate: bool,
    },
    /// `work_queue_v1`: settle an uncertain item: `sent` marks it
    /// dispatched, otherwise it waits again (needs `ack_duplicate_risk`).
    WorkQueueResolve {
        id: String,
        sent: bool,
        #[serde(default)]
        ack_duplicate_risk: bool,
    },
    /// `work_queue_v1`: forget finished items (an agent: its own).
    WorkQueueClear,
    /// Create or partially edit one Work record without launching it.
    WorkEdit {
        identity: crate::work::WorkIdentity,
        edit: crate::work::WorkEdit,
    },
    /// One Work's record, its result records and its durable Run: what was
    /// asked, done and decided, whether or not a window is open.
    WorkRecordShow {
        identity: crate::work::WorkIdentity,
        /// Only the newest `newest` result records (still oldest first in
        /// the reply), for surfaces that show a recent slice.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        newest: Option<usize>,
    },
    /// Attach or refresh one external issue reference on a Work record
    /// (`work_external_v1`). The client fetched it; tendd only stores it.
    WorkExternalUpsert {
        identity: crate::work::WorkIdentity,
        item: crate::work::ExternalItemRef,
    },
    /// Hold a task for Clean up (`work_hold_v1`): granted only while
    /// `accepted` is its newest result, accepted and closing it, of its
    /// current run, and the task is done; while held, tendd refuses a stage
    /// change and a new Run for it. Lapses after `ttl_secs` (at most 120).
    WorkHold {
        identity: crate::work::WorkIdentity,
        accepted: String,
        ttl_secs: u64,
    },
    /// Whether `hold_id` still holds the task (not released, not lapsed),
    /// renewing it for another full window: sent right before each
    /// destructive step.
    WorkHoldCheck {
        identity: crate::work::WorkIdentity,
        hold_id: String,
    },
    /// Release a hold `work_hold` granted.
    WorkRelease {
        identity: crate::work::WorkIdentity,
        hold_id: String,
    },
    /// Durable desired graph and per-alias execution state for every Work Run.
    PipelineRuns,
    PipelineSubscribe,
    /// Start the canonical `tend work up` implementation as a bounded daemon
    /// operation. The initial call returns immediately; native clients poll
    /// `work_up_status` so a ticket lookup never freezes their state stream.
    WorkUp {
        // Keep Work launch options out of the request enum’s inline size.
        request: Box<WorkUpRequest>,
    },
    WorkUpStatus {
        operation_id: String,
    },
    /// Run one allowlisted `tend work options|preset|pipeline|route …` argv
    /// on the local host or a Fleet host and return its exit code and
    /// streams. Bounded to 30 s and 1 MiB of output.
    /// `swap_jobs_v1`: accept a swap as a daemon-owned job, or return the
    /// job its request key already made.
    SwapJobStart {
        request_key: String,
        overrides: crate::swap_api::SwapOverrides,
    },
    /// `swap_jobs_v1`: a job by id or request key, readable even while the
    /// service is halted.
    SwapJobStatus {
        job: crate::swap_api::JobRef,
    },
    /// `swap_plan_v1`: what a start would do, doing none of it.
    SwapPlan {
        overrides: crate::swap_api::SwapOverrides,
    },
    /// `swap_health_v1`: how the swap service is, read-only.
    SwapHealth,
    /// `swap_accounts_v1`: configured accounts first, then optional aas.
    SwapAccounts,
    /// `swap_cancel_v1`: ask a job to start no further target.
    SwapJobCancel {
        job: crate::swap_api::JobRef,
    },
    /// `swap_retry_v1`: retry an ended job's safely retryable targets as a
    /// new job under `request_key`.
    SwapJobRetry {
        request_key: String,
        parent: crate::swap_api::JobRef,
        #[serde(default)]
        overrides: crate::swap_api::RetryOverrides,
    },
    WorkCommand {
        #[serde(default)]
        host: Option<String>,
        args: Vec<String>,
        #[serde(default)]
        stdin: Option<String>,
    },
    // WS-B: new agent
    /// Start one allowlisted agent through `tend agent start --json`, on
    /// this host or a control-mode Fleet host. Synchronous, bounded to 30 s.
    AgentStart {
        request: crate::agent_control::AgentStartRequest,
    },
    /// What `tend new` would do (`task_start_v1`, Task contract). Reads
    /// only. This host only.
    TaskPreview {
        request: crate::task_control::TaskStartRequest,
        #[serde(default)]
        host: Option<String>,
    },
    /// Whether this caller must let the daemon mint the checkout before starting.
    TaskStartNeedsDaemon,
    /// Preview or complete a finished task on its owning host.
    TaskFinish {
        request: crate::task_control::FinishRequest,
        #[serde(default)]
        host: Option<String>,
        #[serde(default)]
        target: Option<crate::NodeId>,
    },
    /// Start a task with one agent through `tend new --json`
    /// (`task_start_v1`). This host only; bounded to 90 s.
    TaskStart {
        request: crate::task_control::TaskStartRequest,
        #[serde(default)]
        host: Option<String>,
    },
    // WS-F: snapshot
    /// Workspace snapshots, run through `tend snapshot` / `tend restore
    /// --json` (`mux_snapshot_v1`). Local host only. Newest first.
    MuxSnapshotList,
    /// Take a manual snapshot of the server tend's agents are on.
    MuxSnapshotSave,
    /// Dry-run a restore of one snapshot: per session "create" or "skip",
    /// and (`mux_snapshot_plan_v1`) what is missing, present or new since
    /// the snapshot on the server now.
    MuxSnapshotPlan {
        id: String,
        /// `mux_snapshot_plan_v1`: false plans existing sessions to get
        /// the windows and panes they lack. Absent means true, which is
        /// all a `mux_snapshot_v1` daemon does.
        #[serde(default = "mux_snapshot_only_missing")]
        only_missing: bool,
    },
    /// Start restoring the sessions of one snapshot that the server does
    /// not have; unless `only_missing` is false (`mux_snapshot_plan_v1`),
    /// existing sessions are never touched. Poll with
    /// `mux_snapshot_restore_status`.
    MuxSnapshotRestore {
        id: String,
        #[serde(default)]
        layout_only: bool,
        #[serde(default = "mux_snapshot_only_missing")]
        only_missing: bool,
        /// `mux_snapshot_continue_v1`: after the relaunch, type this into
        /// every agent the snapshot caught mid-turn (`tend restore
        /// --continue`). Absent or blank sends nothing.
        #[serde(default, rename = "continue")]
        continue_text: Option<String>,
    },
    MuxSnapshotRestoreStatus {
        operation_id: String,
    },
    MuxSnapshotDelete {
        id: String,
    },
    // END WS-F: snapshot
    /// Draft one pipeline from a description with a read-only headless
    /// turn, validated with the `pipeline set` rules and retried once on a
    /// draft that would not launch. Writes nothing.
    WorkCompose {
        description: String,
        /// Provider to draft with; absent means the ask store's selection.
        #[serde(default)]
        agent: Option<String>,
        /// A previous draft to refine; `description` is then the change.
        #[serde(default)]
        current: Option<crate::work_pipeline_spec::PipelineSpec>,
        /// Same shape and handling as `ask_send`'s.
        #[serde(default)]
        credential: Option<AskCredential>,
    },
    /// `ask_one_shot_v1`: one read-only turn of a configured Ask provider,
    /// answered to the caller and recorded nowhere (no conversation, no
    /// history). Tend.app uses it to organize review results and to tailor
    /// one reply into a message per agent.
    AskOneShot {
        prompt: String,
        /// Provider to ask; absent means the ask store's selection.
        #[serde(default)]
        agent: Option<String>,
        /// Same shape and handling as `ask_send`'s.
        #[serde(default)]
        credential: Option<AskCredential>,
    },
    /// Create or update one desired Run and reconcile live pane evidence.
    PipelineRegister {
        registration: PipelineRunRegistration,
        /// `pipeline_create_new_v1`: refuse, before anything changes, when
        /// the Work already has a Run (a queued Work never joins one).
        #[serde(default)]
        create_new: bool,
        /// `pipeline_queue_lease_v1`: the queue attempt registering a
        /// queued Work under its lease.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        lease: Option<String>,
    },
    /// Atomic, generation-checked completion event.
    PipelineDone {
        identity: WorkIdentity,
        alias: String,
        generation: u64,
        /// A result record to file with the completion, as one operation
        /// (`work_done_record_v1`).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        record: Option<Box<crate::review::NewReview>>,
    },
    /// Start a new generation for an alias and its downstream closure.
    PipelineInvalidate {
        identity: WorkIdentity,
        alias: String,
        generation: u64,
    },
    /// Atomically reserve every dependency-ready pending alias.
    PipelineClaim {
        identity: WorkIdentity,
        generation: u64,
        /// `pipeline_queue_lease_v1`: the queue attempt holding the Work's
        /// lease. Without it a leased Work yields no claims.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        lease: Option<String>,
    },
    /// Report the physical outcome of a claimed launch or re-prompt.
    PipelineReport {
        identity: WorkIdentity,
        alias: String,
        generation: u64,
        status: PipelineAliasStatus,
        #[serde(default)]
        pane: Option<String>,
        #[serde(default)]
        error: Option<String>,
        #[serde(default)]
        window_id: Option<String>,
    },
    /// Snapshot of every configured physical SSH host. `selector` follows
    /// Kubernetes label-selector syntax and is evaluated against central
    /// inventory metadata, never against untrusted remote data.
    FleetSnapshot {
        #[serde(default)]
        selector: Option<String>,
        /// Only these host aliases (`fleet_host_revisions_v1`); absent means
        /// every selected host.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        hosts: Option<Vec<String>>,
    },
    /// Long-lived notification stream for changes to the central Fleet cache.
    /// Payloads are deliberately tiny; clients fetch one coherent filtered
    /// snapshot after coalescing notifications.
    FleetSubscribe {
        #[serde(default)]
        selector: Option<String>,
    },
    /// Route one exact operation through the per-host persistent SSH relay.
    #[serde(alias = "fleet_command_contract")]
    FleetCommand {
        host: String,
        operation: FleetOperation,
    },
    FleetWaitReply {
        #[serde(default)]
        after_update: Option<u64>,
        host: String,
        pane: crate::topology::PaneKey,
        request_id: String,
        timeout_secs: u64,
    },
    ByPane {
        pane: String,
    },
    BySession {
        session_id: String,
    },
    BySurface {
        surface_id: String,
    },
    /// Disk-backed prompt audit log. `pane = None` returns prompts across
    /// every tracked pane, sorted newest-first; otherwise filtered to one
    /// pane. `limit = 0` (or absent) returns everything available, capped
    /// by the daemon's in-memory retention.
    RecentPrompts {
        #[serde(default)]
        pane: Option<String>,
        #[serde(default)]
        limit: Option<usize>,
    },
    Health,
    /// Ask the real daemon to drain and stop cleanly. Like `restart`, this is
    /// opt-in so embedded IPC servers used by tests and integrations cannot
    /// be terminated by an ordinary client connection.
    Stop,
    /// Ask the daemon to drain and re-exec itself onto the binary currently
    /// installed at its argv[0]. Opt-in: only the real daemon installs a
    /// restart controller; embedders refuse rather than shutting down with no
    /// way to come back.
    Restart,
    /// Capability handshake. Optional first message; opts the connection
    /// into negotiated-protocol mode. The server replies with its
    /// `[min, max]` supported range and a list of capability tags, then
    /// downgrades wire-visible enum variants for the rest of the
    /// connection so a client pinned to an older protocol stays usable.
    Hello {
        #[serde(default)]
        client: Option<String>,
    },
    /// Coalesced registry invalidations, including same-state activity.
    SubscribeAgentChanges,

    /// Long-lived streaming subscribe. Server replies with a one-shot
    /// `ok` ack, then writes one JSON-encoded `Transition` per
    /// state change (newline-delimited) until the client closes the
    /// socket. Used by `tend watch` to switch from 500 ms polling to
    /// push-based updates, and by the `tend mcp` server's
    /// `tend_wait_for_change` tool.
    ///
    /// `lagged_markers` (default `false`) opts the connection into receiving
    /// the `{"event":"lagged","dropped":N}` control frame after a broadcast
    /// overflow. It defaults OFF so a pre-marker client (whose `Transition`
    /// parser would choke on the frame and abandon push mode) keeps the
    /// historical behavior — the server silently continues after a lag, and the
    /// client reconciles the gap via its fallback snapshot poll. tend's own
    /// `TransitionStream` reader understands the frame and opts in.
    Subscribe {
        #[serde(default)]
        lagged_markers: bool,
        /// Write each transition's agent with its own list of the fields a
        /// reader other than the operator never gets, computed from that
        /// record as it is written
        /// ([`crate::collaboration::AGENT_PUBLIC_VIEW_CAPABILITY`]).
        #[serde(default)]
        public_omissions: bool,
    },

    /// Control action: inject `text` into `pane` as literal keystrokes,
    /// resolving the backend from the pane-id namespace. When `submit`,
    /// a trailing carriage return is sent as a second injection so the
    /// agent's current line is committed. Refused with a structured
    /// error (never a panic) when the target backend lacks the
    /// `send_text` capability (e.g. zellij). Backs `tend mcp`'s
    /// `tend_send_prompt` tool.
    SendPrompt {
        pane: String,
        /// Explicit server endpoint; permits an untracked pane on that server.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        socket: Option<String>,
        /// Refuse unless this agent session still occupies the target pane.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        session_id: Option<String>,
        text: String,
        #[serde(default)]
        submit: bool,
        /// Who asked for it (`prompt_origin_v1`); recorded on the prompt the
        /// agent reports. Only a person, peer or automation can be declared;
        /// anything else is recorded as tend.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        origin: Option<crate::PromptOrigin>,
        /// `send_prompt_state_gate_v1`. `Some(false)` refuses unless the
        /// target is Idle; `Some(true)` types regardless. Absent keeps the
        /// pre-gate behaviour for older operator clients (watch, Mac app),
        /// which type on a person's explicit action.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        force: Option<bool>,
    },

    /// `prompt_origin_v1`: a caller that types into `pane` itself (a Fleet
    /// relay) registers the prompt first, so the hook reporting it is
    /// stamped with `origin`.
    ExpectPrompt {
        pane: String,
        #[serde(default)]
        socket: Option<String>,
        text: String,
        origin: crate::PromptOrigin,
    },

    /// Drops the registration `token` named after typing failed.
    ForgetExpectedPrompt {
        token: u64,
    },

    /// Control/observation: capture the visible contents of `pane` via
    /// the namespace-resolved backend. Backs `tend mcp`'s
    /// `tend_capture_pane` tool. Returns `capture = null` when the pane
    /// is gone or the backend can't capture (best-effort).
    Capture {
        pane: String,
    },

    CollaborationContext {
        origin: CollaborationOrigin,
        /// Preview the same mailbox target resolution as a send.
        #[serde(default)]
        preview_target: Option<String>,
    },
    CollaborationSetIdentity {
        origin: CollaborationOrigin,
        #[serde(default)]
        alias: Option<String>,
        #[serde(default)]
        roles: Vec<String>,
    },
    #[serde(alias = "collaboration_send_contract")]
    CollaborationSend {
        origin: CollaborationOrigin,
        target: String,
        request: Box<NewRequest>,
        #[serde(default)]
        view: collaboration::CollaborationReadView,
    },
    /// `owner_followup_attested_v1`: a paired device's follow-up, signed by
    /// the Fleet hub that authenticated the device. Carries only what the
    /// hub signed; the daemon verifies it against a hub this host trusts and
    /// builds the request itself (`owner_attestation`). Its own kind, so an
    /// older daemon refuses it rather than sending it unverified.
    CollaborationFollowupAttested {
        origin: CollaborationOrigin,
        input: crate::owner_attestation::FollowupInput,
        attestation: crate::owner_attestation::Attestation,
    },
    /// `owner_approval_attested_v1`: a paired device's explicit approval
    /// decision on a card here, signed by the Fleet hub that authenticated
    /// the device. The daemon verifies it and records the operator approval
    /// and submission itself; nothing else of the reply is taken.
    CollaborationApprovalAttested {
        origin: CollaborationOrigin,
        input: crate::owner_attestation::ApprovalInput,
        attestation: crate::owner_attestation::Attestation,
    },
    /// `person_cleanup_attested_v1`: a person's Seen or "waiting outside" on
    /// a card here, signed by the Fleet hub that authenticated them. The
    /// verified signature stands in for the caller's process ancestry, for
    /// this request only. `action` is the exact text the hub signed.
    PersonCleanupAttested {
        origin: CollaborationOrigin,
        action: String,
        attestation: crate::owner_attestation::Attestation,
    },
    /// `trusted_hubs_local_v1`: the Fleet hubs this host trusts (node id,
    /// label, key fingerprint): public data, open to any caller.
    TrustedHubsList,
    /// `trusted_hubs_local_v1`: trust a Fleet hub's owner attestations
    /// without a dashboard (`tend fleet trust-hub add`). Refused for a
    /// caller under an agent; authorized by the one-time enrolment code
    /// the person read from this host's private file (`trust_enrolment`).
    #[cfg_attr(not(feature = "dashboard"), allow(dead_code))]
    TrustedHubAdd {
        node_id: String,
        public_key: String,
        fingerprint: String,
        #[serde(default)]
        label: Option<String>,
        #[serde(default)]
        replace: bool,
        code: EnrolmentCode,
    },
    /// `trusted_hubs_local_v1`: stop trusting a hub, as
    /// [`Self::TrustedHubAdd`] is authorized.
    #[cfg_attr(not(feature = "dashboard"), allow(dead_code))]
    TrustedHubRemove {
        node_id: String,
        code: EnrolmentCode,
    },
    /// Queue a headless question. Returns the pending entry immediately;
    /// the answer lands in the store when the agent exits.
    AskSend {
        prompt: String,
        /// Optional one-turn credential. The socket is owner-only (0600);
        /// the daemon moves this directly into the child environment and the
        /// Ask store never persists it.
        #[serde(default)]
        credential: Option<AskCredential>,
    },
    /// Queue a turn only on the daemon, provider, and conversation confirmed by the client.
    /// A separate kind prevents older servers from ignoring the check.
    AskSendChecked {
        prompt: String,
        #[serde(default)]
        credential: Option<AskCredential>,
        runtime_id: uuid::Uuid,
        provider: String,
        #[serde(default)]
        conversation_id: Option<String>,
    },
    /// Queue the first turn of a fresh conversation atomically. This is a
    /// distinct request kind so an older daemon rejects it instead of
    /// silently ignoring a new flag and appending to the active conversation.
    AskSendNew {
        prompt: String,
        #[serde(default)]
        credential: Option<AskCredential>,
    },
    AskSubscribe,
    /// Report whether the daemon accepted the explicit `[ask].enabled`
    /// grant at startup. This lets native clients present setup before a
    /// typed question fails with a configuration error.
    AskStatus {},
    AskList {
        #[serde(default)]
        id: Option<String>,
        #[serde(default)]
        conversation_id: Option<String>,
    },
    /// List durable conversations and identify the selected one for the
    /// current provider.
    AskConversationList {},
    /// Resume a prior tend conversation, switching provider when needed.
    AskConversationSelect {
        conversation_id: String,
    },
    /// Point the next question at a different agent, or read back which
    /// one is selected when `agent` is omitted.
    AskAgent {
        #[serde(default)]
        agent: Option<String>,
    },
    /// Start a fresh conversation. History is untouched.
    AskReset {},
    /// Remove completed ask history. Running asks and conversation ids stay.
    AskClear {},
    /// Remove one completed ask history entry by opaque id.
    AskDelete {
        id: String,
    },
    /// Every provider instance the daemon can ask — the ones the operator
    /// composed plus the built-ins — with the engine behind each, the
    /// effective model, and which one is selected.
    AskProviders {},
    /// Hand out the daemon's `config.toml` as text, so a client can edit
    /// the sections that have no typed request of their own.
    ConfigRead {},
    ConfigOrchestrationRead {},
    ConfigOrchestrationWrite {
        expected_text: String,
        settings: crate::orchestration::OrchestrationConfig,
    },
    ConfigLaunchRead {},
    ConfigLaunchWrite {
        expected_text: String,
        edits: Vec<crate::config_file::LaunchEdit>,
    },
    /// Replace `config.toml` with `text`. Refused unless the document
    /// parses and validates, and unless `expected_text` (when given) still
    /// matches what is on disk, so two editors cannot clobber each other.
    ConfigWrite {
        text: String,
        #[serde(default)]
        expected_text: Option<String>,
    },
    /// Edit `[ask.providers.<provider>]`. Each key is tri-state: absent
    /// from the request leaves it unchanged, `null` clears it, a string
    /// sets it — so a client sends only what it changed. `engine` is not
    /// among them: it is what the instance is, not a setting. Answers with
    /// the updated provider list.
    AskProviderConfigure {
        provider: String,
        // `Option<Option<_>>` is the point: the outer level is "was the key
        // sent", the inner is "null or a value", and clients rely on both.
        #[allow(clippy::option_option)]
        #[serde(default, deserialize_with = "double_option")]
        title: Option<Option<String>>,
        #[allow(clippy::option_option)]
        #[serde(default, deserialize_with = "double_option")]
        model: Option<Option<String>>,
        #[allow(clippy::option_option)]
        #[serde(default, deserialize_with = "double_option")]
        api_key_env: Option<Option<String>>,
        #[allow(clippy::option_option)]
        #[serde(default, deserialize_with = "double_option")]
        executable: Option<Option<String>>,
    },
    /// Add an `[ask.providers.<id>]` instance driven by `engine`, so the
    /// operator can keep two accounts of one provider side by side.
    /// Answers with the updated provider list.
    AskProviderAdd {
        id: String,
        engine: String,
        #[serde(default)]
        title: Option<String>,
        #[serde(default)]
        model: Option<String>,
        /// The *name* of an environment variable holding the key, never
        /// the key: this is written to config.toml.
        #[serde(default)]
        api_key_env: Option<String>,
        /// Binary a CLI engine spawns for this instance.
        #[serde(default)]
        executable: Option<String>,
    },
    /// Remove an `[ask.providers.<id>]` instance. A built-in id keeps its
    /// row and only loses its overrides. Answers with the updated list.
    AskProviderRemove {
        id: String,
    },
    /// Select `provider` and write it to `[ask] agent`, so the choice
    /// survives a restart. Answers with the updated list.
    AskProviderDefault {
        provider: String,
    },
    // --- automation_v1 ---------------------------------------------------
    /// Every `[[automation.rule]]` with its effective timing, its guards,
    /// and how often it has fired lately, plus the engine's master switch
    /// and pause. Answers in `automation_rules`.
    AutomationList {},
    /// The firing ledger, newest first. Answers in `automation_log`.
    AutomationLog {
        #[serde(default)]
        limit: Option<usize>,
    },
    /// Flip one rule's `enabled`, or the whole engine's when `name` is
    /// absent or null. Takes effect immediately and is written back to
    /// `config.toml`. Answers with the refreshed rule list.
    AutomationSetEnabled {
        #[serde(default)]
        name: Option<String>,
        enabled: bool,
    },
    /// Hold every rule until `until`, or lift the hold with `null`.
    /// Answers with the refreshed rule list.
    AutomationPause {
        #[serde(default, with = "time::serde::rfc3339::option")]
        until: Option<time::OffsetDateTime>,
    },
    /// Write one rule into `config.toml`, replacing the `[[automation.rule]]`
    /// with the same `name` in place or appending it. Validated exactly as
    /// the loader validates it, and the merged document has to read back as
    /// a full `Config` before anything touches disk. Answers with the
    /// refreshed rule list.
    AutomationSetRule {
        rule: AutomationRule,
    },
    /// Remove one rule. An unknown name is refused rather than silently
    /// succeeding — an editor that lost sync should be told. Answers with
    /// the refreshed rule list.
    AutomationRemoveRule {
        name: String,
    },
    /// Evaluate one rule against the live registry and report what it
    /// *would* do, firing nothing and recording nothing. Answers in
    /// `automation_test`.
    AutomationTest {
        name: String,
    },
    AutomationJudgeTest {
        rule: AutomationRule,
        pane: String,
    },
    /// Offer queued user-authorized work to a primary at a turn boundary;
    /// see [`collaboration::turn_offer`]. Answers in `turn_boundary_offers`.
    CollaborationTurnBoundaryOffer {
        origin: CollaborationOrigin,
        event: collaboration::turn_offer::TurnBoundaryEvent,
        #[serde(default)]
        max_requests: Option<usize>,
        #[serde(default)]
        max_bytes: Option<usize>,
        /// Offer kinds the calling hook renders (`reply_ready`); absent from
        /// older hooks.
        #[serde(default)]
        supports: Vec<String>,
    },
    #[serde(alias = "collaboration_accept")]
    CollaborationInbox {
        origin: CollaborationOrigin,
        #[serde(default)]
        request_id: Option<String>,
        #[serde(default)]
        limit: Option<usize>,
    },
    CollaborationPurpose {
        origin: CollaborationOrigin,
        purpose: collaboration::LaunchPurpose,
    },
    /// Set the purpose of exact live agent sessions, on the operator's
    /// instruction. Audited with the caller's provenance.
    CollaborationPromotePurpose {
        session_ids: Vec<String>,
        purpose: collaboration::LaunchPurpose,
    },
    /// Daemon-owned worker capacity. Kept separate from inventory reads.
    /// Operator recovery; the supplied origin must resolve to the console.
    CollaborationWorkerSpawnRelease {
        origin: CollaborationOrigin,
        launch_id: String,
        reason: String,
    },
    /// Body-free launch lifecycle records, with the same trust model as snapshot.
    WorkerDrainPlan {
        origin: CollaborationOrigin,
        policy: collaboration::WorkerDrainPolicy,
    },
    WorkerDrainAcquire {
        origin: CollaborationOrigin,
        target: collaboration::WorkerDrainTarget,
        policy: collaboration::WorkerDrainPolicy,
    },
    WorkerDrainRenew {
        origin: CollaborationOrigin,
        token: collaboration::WorkerDrainToken,
    },
    WorkerDrainStop {
        origin: CollaborationOrigin,
        token: collaboration::WorkerDrainToken,
        operation_id: String,
    },
    WorkerDrainFinish {
        origin: CollaborationOrigin,
        token: collaboration::WorkerDrainToken,
        outcome: collaboration::WorkerDrainFinish,
        detail: String,
    },
    WorkerDrains {
        origin: CollaborationOrigin,
    },
    CollaborationWorkerSpawns,
    CollaborationWorkerAcquire {
        origin: CollaborationOrigin,
        spec: collaboration::WorkerSpawnSpec,
    },
    CollaborationWorkerSpawn {
        ticket: collaboration::WorkerSpawnTicket,
        action: collaboration::WorkerSpawnAction,
    },
    CollaborationWorkerLaunch {
        pane: String,
        socket: Option<String>,
        agent_kind: AgentKind,
        launch_id: String,
    },
    /// Long-lived, content-free durable-mailbox invalidation stream. Reading
    /// actual requests still goes through the normal participant/operator
    /// authorization paths.
    CollaborationSubscribe {
        #[serde(default)]
        requests_only: bool,
    },
    /// Long-lived, content-free invalidation stream for the decision queue:
    /// every `collaboration_subscribe` signal plus review changes
    /// ([`DECISION_SUBSCRIBE_CAPABILITY`]). Frames carry only a revision
    /// counted on this connection; reading the queue stays authorized
    /// separately.
    DecisionSubscribe,
    CollaborationOverview {
        origin: CollaborationOrigin,
    },
    /// Every worker tend launched that is still live, host-wide. Read-only,
    /// like `snapshot`: it names agents and counts open requests without
    /// reading any body, and changes nothing.
    CollaborationWorkers {
        #[serde(default = "default_worker_idle_secs")]
        idle_threshold_secs: u64,
    },
    CollaborationOpenCounts {
        origin: CollaborationOrigin,
        #[serde(default)]
        scope: MailboxScope,
    },
    CollaborationMailboxSnapshot {
        origin: CollaborationOrigin,
        #[serde(default)]
        operator_only: bool,
        #[serde(default)]
        if_unchanged: Option<String>,
    },
    CollaborationList {
        origin: CollaborationOrigin,
        #[serde(default)]
        mailbox: RequestMailbox,
        /// Absent from every client built before scoped listing existed, and
        /// defaulting to the caller's own mailbox is exactly what those
        /// clients asked for.
        #[serde(default)]
        scope: MailboxScope,
        #[serde(default)]
        query: Option<collaboration::CollaborationQuery>,
        #[serde(default)]
        offset: usize,
        #[serde(default)]
        metadata_only: bool,
        #[serde(default)]
        view: collaboration::CollaborationReadView,
        #[serde(default)]
        auto_scope: bool,
    },
    #[serde(alias = "collaboration_reply_contract")]
    CollaborationReply {
        origin: CollaborationOrigin,
        request_id: String,
        status: RequestStatus,
        #[serde(default)]
        body: String,
        #[serde(default)]
        artifacts: Vec<String>,
        #[serde(default)]
        #[serde(deserialize_with = "collaboration::deserialize_report_input")]
        report: Option<collaboration::TaskReport>,
        #[serde(default)]
        view: collaboration::CollaborationReadView,
        /// A paired device's answer, relayed by a Fleet controller
        /// (`device_decisions_v2`): an external row reads as no such
        /// request, decided under the transaction lock.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        device: bool,
    },
    /// `decision_submission_v1`, operator console only: a person's answer,
    /// checked against `generation` and recorded under `submission` in the
    /// reply's transaction. Its own kind, so a daemon without it refuses the
    /// request outright instead of replying without the checks.
    CollaborationReplySubmitted {
        origin: CollaborationOrigin,
        request_id: String,
        status: RequestStatus,
        body: String,
        #[serde(default)]
        generation: Option<u64>,
        submission: crate::decision::Submission,
        /// A paired device's answer, relayed by a Fleet controller
        /// (`device_decisions_v2`): an external row reads as no such
        /// request, decided under the transaction lock.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        device: bool,
    },
    CollaborationGet {
        origin: CollaborationOrigin,
        request_id: String,
        #[serde(default)]
        view: collaboration::CollaborationReadView,
    },
    /// Exact non-acknowledging read for instructions and incremental progress.
    CollaborationPeek {
        origin: CollaborationOrigin,
        request_id: String,
        #[serde(default)]
        view: collaboration::CollaborationReadView,
        /// A paired device's read relayed over Fleet: an external row (or
        /// a pruned one's id) reads exactly as an unknown id, before any
        /// other check, and any other row comes back with this daemon's
        /// external row ids redacted.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        device: bool,
    },
    CollaborationUpdate {
        origin: CollaborationOrigin,
        request_id: String,
        body: String,
        #[serde(default)]
        view: collaboration::CollaborationReadView,
    },
    /// Block on the mailbox's durable revision signal until this exact
    /// participant-visible request becomes terminal, or return its latest
    /// state at the bounded deadline. Unlike `collaboration_get` loops, one
    /// request occupies no client/model polling turns.
    CollaborationWait {
        origin: CollaborationOrigin,
        request_id: String,
        timeout_secs: u64,
        #[serde(default)]
        view: collaboration::CollaborationReadView,
    },
    CollaborationCancel {
        origin: CollaborationOrigin,
        request_id: String,
        #[serde(default)]
        view: collaboration::CollaborationReadView,
        /// The sender's own cancellation, from another host or of a
        /// duplicate ([`collaboration::sender_cancel`]); absent for the
        /// plain cancel of a queued request.
        #[serde(default)]
        sender: Option<collaboration::sender_cancel::SenderCancel>,
    },
    /// Stop waking the caller for replies to its own listed requests.
    /// Releases notification interest only; see
    /// [`crate::collaboration::CollaborationStore::withdraw_reply_wakes`].
    CollaborationWithdrawReplyWakes {
        origin: CollaborationOrigin,
        request_ids: Vec<String>,
    },
    /// Body-free diagnostics over the daemon's cached projections.
    CollaborationHealth,
    /// Read-only inspection of an external participant's event feed
    /// (`external_participant_v1`). Owner tooling reads an endpoint's feed over
    /// the socket. The *mutating* external operations (dispatch/claim/update/
    /// submit/cancel) are deliberately NOT on the socket: a local process that
    /// merely declares a console origin could otherwise bypass the owner's
    /// outbound-approval gate. They live only as the in-process Store API the
    /// dashboard (stream C) calls after that gate, in the same tendd process.
    ExternalEvents {
        origin: CollaborationOrigin,
        endpoint: collaboration::ExternalEndpoint,
        #[serde(default)]
        after: u64,
        #[serde(default)]
        limit: Option<usize>,
    },
    /// A local agent's assignment for an external participant
    /// (`tend_call_peer @name` when no room peer has that alias): routed to
    /// the dashboard's outbound relay, which sends it directly or asks the
    /// owner first (`external_outbound_v1`). Pane origins only.
    ExternalPropose {
        origin: CollaborationOrigin,
        recipient: String,
        request: Box<NewRequest>,
    },
    /// Explicit exact-ID operator retirement; no completion or process stop.
    CollaborationRetire {
        origin: CollaborationOrigin,
        request_id: String,
        reason: String,
        evidence: String,
        dry_run: bool,
    },
    /// Review one open execute reservation (`tend msg hold`): its holder,
    /// age, evidence and revision. Operator console origin only.
    CollaborationHoldReview {
        origin: CollaborationOrigin,
        request_id: String,
    },
    /// Review every open execute reservation with no activity for this long
    /// (`tend msg hold` with no request). Operator console origin only.
    CollaborationHoldList {
        origin: CollaborationOrigin,
        older_than_secs: u64,
    },
    /// Preview or commit the release of one reviewed execute reservation
    /// (`tend msg release-hold`); a commit needs the preview's revision.
    CollaborationHoldRelease {
        origin: CollaborationOrigin,
        request_id: String,
        reason: String,
        evidence: String,
        #[serde(default)]
        revision: Option<String>,
        dry_run: bool,
    },
    /// Preview, or with the preview's revision close, the claimed read-only
    /// requests whose sender is gone (`tend msg close-orphans`). Operator
    /// console origin only.
    CollaborationCloseOrphans {
        origin: CollaborationOrigin,
        older_than_secs: u64,
        #[serde(default)]
        reason: Option<String>,
        #[serde(default)]
        revision: Option<String>,
        dry_run: bool,
    },
    /// Legacy operator expiry. Human decisions are protected on this server.
    CollaborationExpire {
        older_than_secs: u64,
        #[serde(default)]
        quiet_only: bool,
        #[serde(default)]
        request_id: Option<String>,
        #[serde(default)]
        dry_run: bool,
    },
    /// A separate operation prevents legacy parsers from ignoring filters.
    CollaborationExpireFiltered {
        older_than_secs: u64,
        quiet_only: bool,
        request_id: Option<String>,
        #[serde(default)]
        dry_run: bool,
    },

    /// Filtered expiry with a bounded count and ID sample response.
    CollaborationExpireSummary {
        older_than_secs: u64,
        quiet_only: bool,
        request_id: Option<String>,
        #[serde(default)]
        dry_run: bool,
    },
    /// Expire exactly these queued quiet notices, all or nothing, while
    /// their recipient still has `recipient_key`. A distinct operation so an
    /// older daemon refuses it instead of expiring anything broader.
    CollaborationExpireQuietGroup {
        older_than_secs: u64,
        recipient_key: String,
        request_ids: Vec<String>,
    },

    /// Wholesale pane-metadata snapshot pushed by an out-of-process
    /// backend source. Designed for a zellij WASM plugin that never shipped
    /// (the stub crate was removed); no in-tree sender exists today, and the
    /// command stays for wire compatibility. The daemon hands the panes to its
    /// `SharedBackend::ingest_pane_snapshot`, which the zellij backend
    /// caches so `list_panes` / `resolve_pane` answer from real data. A
    /// no-op on tmux (that backend enumerates panes itself).
    BackendPaneSnapshot {
        panes: Vec<PaneInfo>,
    },
    /// Observe locations after a move, without changing agent activity/state.
    RefreshPaneLocations {
        pane: String,
    },
    SpawnSession {
        command: String,
        #[serde(default)]
        args: Vec<String>,
        #[serde(default)]
        env: Vec<(String, String)>,
        #[serde(default)]
        cwd: Option<PathBuf>,
        #[serde(default)]
        name: Option<String>,
        #[serde(default)]
        cols: Option<u16>,
        #[serde(default)]
        rows: Option<u16>,
    },
    ListSessions,
    CaptureSession {
        session_id: String,
    },
    ReadSession {
        session_id: String,
        offset: u64,
    },
    /// Bounded event-driven terminal read. The daemon waits on the PTY
    /// session's output/exit signal instead of requiring native clients to
    /// issue 20-125 empty reads per second.
    ReadSessionWait {
        session_id: String,
        offset: u64,
        #[serde(default = "default_session_wait_ms")]
        timeout_ms: u64,
    },
    WriteSession {
        session_id: String,
        data: String,
    },
    /// Byte-safe input for native terminal clients. The legacy
    /// `write_session` request remains available for text-only clients.
    WriteSessionBytes {
        session_id: String,
        data_base64: String,
    },
    ResizeSession {
        session_id: String,
        cols: u16,
        rows: u16,
    },
    SetSessionAttached {
        session_id: String,
        #[serde(default)]
        client_id: Option<String>,
        attached: bool,
    },
    TerminateSession {
        session_id: String,
    },
    /// Register an arbitrary background process as a pid-tracked `Task` row
    /// so it shows up in `tend status`/`tend watch`. Backs `tend register`.
    Register {
        name: String,
        #[serde(default)]
        pid: Option<u32>,
        #[serde(default)]
        cwd: Option<String>,
        #[serde(default)]
        pane: Option<String>,
        #[serde(default)]
        command: Option<String>,
    },
    /// Explicitly forget one exact agent session without terminating its host.
    ForgetAgent {
        session_id: String,
    },
    /// Delete fully orphaned rows (no pane, surface, or pid) idle longer than
    /// `max_age_secs`. Backs `tend prune` — the on-demand cleanup of
    /// remote/detached ghost rows the reconciler would otherwise only age out
    /// after its 24h sweep. `max_age_secs = 0` (or absent) removes every
    /// orphan regardless of age. Replies with `pruned` = rows removed.
    Prune {
        #[serde(default)]
        max_age_secs: u64,
    },
}

/// The enrolment code a person typed: never printed, logged or echoed.
#[derive(Deserialize)]
#[serde(transparent)]
pub struct EnrolmentCode(pub String);

impl std::fmt::Debug for EnrolmentCode {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("EnrolmentCode(<redacted>)")
    }
}

#[derive(Debug, Deserialize)]
pub(super) struct Request {
    /// Wire protocol version the client expects. Must equal `PROTOCOL_VERSION`.
    #[serde(default)]
    pub(super) protocol: u32,
    #[serde(flatten)]
    pub(super) body: RequestBody,
}

/// `Option<Option<T>>` from JSON: a present key — `null` included — is
/// `Some(...)`, so `#[serde(default)]` alone marks the absent case.
#[allow(clippy::option_option)]
pub(super) fn double_option<'de, T, D>(deserializer: D) -> Result<Option<Option<T>>, D::Error>
where
    T: Deserialize<'de>,
    D: serde::Deserializer<'de>,
{
    Option::<T>::deserialize(deserializer).map(Some)
}

/// Oldest protocol the server can still serve via the negotiated regime
/// (i.e. with v1-compat enum downgrade). Bumped when we drop the
/// downgrade path for an older variant.
pub const MIN_PROTOCOL_VERSION: u32 = 1;

/// Stable feature tags advertised by `hello`. Each token names a
/// semver-additive capability the server supports; clients use the list
/// to feature-gate behaviour without re-reading `protocol`.
pub(super) const CAPABILITIES: &[&str] = &[
    crate::launch_identity::CAPABILITY,
    crate::provenance::STATE_SOURCE_CAPABILITY,
    "agent_session_id",
    "waiting_choice",
    "needs_choice",
    "rate_limited",
    "collaboration_mailbox",
    collaboration::MAILBOX_SNAPSHOT_CAPABILITY,
    collaboration::OPEN_COUNTS_CAPABILITY,
    collaboration::HUMAN_QUERY_CAPABILITY,
    collaboration::HUMAN_PRIORITY_CAPABILITY,
    collaboration::WORKER_SPAWN_CAPABILITY,
    collaboration::WORKER_SPAWN_MAILBOX_CAPABILITY,
    collaboration::WORKER_DRAIN_CAPABILITY,
    collaboration::WORKER_SPAWN_RELEASE_CAPABILITY,
    collaboration::EXACT_SESSION_CAPABILITY,
    collaboration::INBOX_LIMIT_CAPABILITY,
    collaboration::REQUEST_IDS_CAPABILITY,
    "collaboration_overview_v1",
    "collaboration_expire_v1",
    collaboration::COLLABORATION_HEALTH_CAPABILITY,
    "collaboration_expire_filtered_v1",
    collaboration::FILTERED_EXPIRE_CAPABILITY,
    collaboration::EXPIRE_SUMMARY_CAPABILITY,
    QUIET_GROUP_EXPIRE_CAPABILITY,
    collaboration::RETIRE_CAPABILITY,
    collaboration::sender_cancel::SENDER_CANCEL_CAPABILITY,
    collaboration::hold_review::HOLD_REVIEW_CAPABILITY,
    collaboration::hold_review::HOLD_LIST_CAPABILITY,
    collaboration::orphan_reports::CLOSE_ORPHANS_CAPABILITY,
    "collaboration_lifecycle",
    "collaboration_wait",
    "collaboration_peek",
    "collaboration_subscribe",
    "collaboration_dispatch_v1",
    "orchestration_v1",
    "collaboration_identity",
    "collaboration_provenance",
    "collaboration_scope",
    "fleet_v1",
    "fleet_raw_capture_v1",
    "fleet_subscribe",
    crate::fleet::FLEET_HOST_REVISIONS_CAPABILITY,
    "fleet_wait_reply",
    "collaboration_update",
    "collaboration_peer_recovery",
    collaboration::TASK_CONTRACT_CAPABILITY,
    collaboration::HUMAN_ACTIONS_CAPABILITY,
    collaboration::EXECUTE_OVERLAP_CAPABILITY,
    collaboration::PURPOSE_PROMOTE_CAPABILITY,
    collaboration::PIPELINE_PURPOSE_CAPABILITY,
    collaboration::REPLY_WAKE_WITHDRAW_CAPABILITY,
    collaboration::USER_AUTHORIZED_DELIVERY_CAPABILITY,
    "pipeline_runs_v1",
    crate::review::REVIEW_CAPABILITY,
    crate::review_evidence::CAPABILITY,
    "turn_evidence_v1",
    crate::review::REVIEW_RECORD_CAPABILITY,
    crate::decision::SUBMISSION_CAPABILITY,
    crate::decision::REVIEW_DECISION_CAPABILITY,
    crate::decision::HUMAN_DECISION_CAPABILITY,
    crate::decision_queue::DECISION_QUEUE_CAPABILITY,
    #[cfg(feature = "dashboard")]
    "home_turn_v1",
    #[cfg(feature = "dashboard")]
    "home_older_v1",
    #[cfg(feature = "dashboard")]
    "home_why_v1",
    #[cfg(feature = "dashboard")]
    crate::home_board::dismiss::CAPABILITY,
    collaboration::older::CAPABILITY,
    #[cfg(unix)]
    collaboration::outside::CAPABILITY,
    crate::decision_queue::DECISION_HISTORY_CLOSURES_CAPABILITY,
    crate::decision_queue::DECISION_EXTERNAL_FILTER_CAPABILITY,
    crate::decision_queue::DECISION_ORDINARY_CAPABILITY,
    DECISION_QUEUE_BATCH_CAPABILITY,
    DECISION_SUBSCRIBE_CAPABILITY,
    crate::decision_queue::DEVICE_DECISIONS_CAPABILITY,
    collaboration::AGENT_PUBLIC_VIEW_CAPABILITY,
    collaboration::redact::DEVICE_REDACTION_CAPABILITY,
    collaboration::system_asks::SYSTEM_ASK_CLEANUP_CAPABILITY,
    collaboration::start_failed::START_FAILED_CAPABILITY,
    crate::decision::SUBMISSION_CHECK_CAPABILITY,
    #[cfg(unix)]
    collaboration::start_failed::START_RECOVERY_CAPABILITY,
    collaboration::subject_check::SUBJECT_CHECK_CAPABILITY,
    collaboration::subject_check::DECISION_VIA_FLEET_CAPABILITY,
    collaboration::subject_check::DECISION_ON_HOST_CAPABILITY,
    collaboration::fyi::FYI_CAPABILITY,
    crate::decision_queue::DECISION_DECLINE_CAPABILITY,
    collaboration::EXTERNAL_PARTICIPANT_CAPABILITY,
    collaboration::EXTERNAL_OUTBOUND_CAPABILITY,
    collaboration::EXTERNAL_OUTBOUND_WAIT_CAPABILITY,
    crate::work::WORK_BACKLOG_CAPABILITY,
    crate::work::WORK_VERIFY_CAPABILITY,
    crate::work_complete::CAPABILITY,
    crate::work_accept::CAPABILITY,
    crate::work_hold::CAPABILITY,
    crate::work::WORK_RECENT_RESULTS_CAPABILITY,
    crate::work::WORK_EXTERNAL_CAPABILITY,
    crate::work_queue::WORK_QUEUE_CAPABILITY,
    crate::pipeline_run::PIPELINE_CREATE_NEW_CAPABILITY,
    crate::pipeline_run::PIPELINE_QUEUE_LEASE_CAPABILITY,
    "pipeline_subscribe",
    "work_control_v1",
    "work_plan_config_revision_v1",
    "work_command_v1",
    "agent_start_v1", // WS-B: new agent
    "agent_start_provider_permissions_v1",
    crate::task_control::CAPABILITY,
    crate::task_control::FINISH_CAPABILITY,
    crate::task_control::CHECKOUT_DECLARER_CAPABILITY,
    "mux_snapshot_v1", // WS-F: snapshot
    "mux_snapshot_plan_v1",
    "mux_snapshot_continue_v1",
    "handle_namespace_v1",
    "session_bytes_v1",
    "session_attachment_identity_v1",
    "session_wait_v1",
    "ask_one_turn_credential_v1",
    "ask_status_v1",
    "ask_conversations_v1",
    "ask_send_new_v1",
    "ask_checked_send_v1",
    "ask_subscribe",
    "ask_providers_v1",
    "ask_agy_v1",
    crate::agent_directory::CAPABILITY,
    "ask_provider_default_v1",
    "work_compose_v1",
    "ask_one_shot_v1",
    "fleet_keys_v1",
    "fleet_multiselect_v1",
    "fleet_worktrees_v1",
    "prompt_origin_v1",
    crate::state::AWAITING_REPLY_CAPABILITY,
    crate::state::LAST_INPUT_CAPABILITY,
    crate::state::BACKGROUND_CAPABILITY,
    crate::state::WORKING_UNVERIFIED_CAPABILITY,
    "fleet_worktree_change_v1",
    "fleet_servers_v1",
    "automation_v1",
    "automation_ask_v1",
    "config_launch_v1",
    "config_orchestration_v1",
    "config_edit_v1",
    DAEMON_BOOT_ID_CAPABILITY,
    crate::prompt_delivery::SEND_PROMPT_STATE_GATE_CAPABILITY,
    crate::fleet::FLEET_SEND_PROMPT_GATE_CAPABILITY,
];

/// Advertised by a daemon whose `hello` and successful config read/write
/// responses carry [`daemon_boot_id`]. A client that sees it may treat a
/// changed `boot_id` as proof of a different daemon process; without it, the
/// client must fall back to weaker evidence.
pub const DAEMON_BOOT_ID_CAPABILITY: &str = "daemon_boot_id_v1";

/// The daemon serves `collaboration_expire_quiet_group` and keys quiet
/// notices in expiry summaries (`ExpireSample::recipient_key`).
pub const QUIET_GROUP_EXPIRE_CAPABILITY: &str = "collaboration_expire_quiet_group_v1";

/// The daemon serves `decision_queues`: several filters' queue reads for
/// `tend relay` in one request.
pub const DECISION_QUEUE_BATCH_CAPABILITY: &str = "decision_queue_batch_v1";

/// The daemon serves `decision_subscribe`: one invalidation stream covering
/// both the mailbox and the review store.
pub const DECISION_SUBSCRIBE_CAPABILITY: &str = "decision_subscribe_v1";

/// A random identity drawn once per daemon process image.
///
/// `generation` cannot tell daemons apart: every fresh process starts at 0 and
/// only a self-reexec increments it, so an external stop/start looks
/// identical. This id is 128 random bits, generated on first use and fixed for
/// the life of the process image. A self-reexec loads a new image and so
/// draws a new id; the generation changes in the same step, so the pair stays
/// consistent and no state has to survive `exec`.
#[must_use]
pub fn daemon_boot_id() -> &'static str {
    static BOOT_ID: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    BOOT_ID.get_or_init(|| uuid::Uuid::new_v4().simple().to_string())
}

/// Advertised only when the server has the controller required to come back
/// after draining. A server without one refuses `restart`.
pub(super) const RESTART_CAPABILITY: &str = "restart";
/// Refusal for the config requests when tendd was started without a config
/// file path (`--config` absent and no default location).
pub(super) const NO_CONFIG_PATH: &str =
    "this daemon has no config file path; start tendd with --config or a default config location";
/// Advertised only by a server with a lifecycle controller, which can flush
/// durable writers and remove the socket before exiting.
pub(super) const STOP_CAPABILITY: &str = "stop";

#[derive(Debug, Serialize)]
pub struct Response {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub launch_identities: Option<Arc<BTreeMap<String, crate::launch_identity::LaunchIdentity>>>,
    pub ok: bool,
    pub protocol: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// Beside `error`: a send's definite refusal, typed, so a relay or the
    /// Fleet manager can pass it on without reading the message.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error_code: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub agents: Option<Vec<Agent>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub agent_locations: Option<crate::agent_locator::LocationResults>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub prompts: Option<Vec<crate::history::HistoryEntry>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub health: Option<HealthInfo>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub collaboration_error: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub min_protocol: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_protocol: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub capabilities: Option<Vec<&'static str>>,
    /// The daemon's own crate version, sent on `hello`. Protocol numbers move
    /// only when the wire format changes, so two builds can agree on the
    /// protocol and still disagree on everything else; this is what lets a
    /// client notice a stale daemon during the window where the protocol
    /// still matches. Absent from a daemon that predates the field, which is
    /// itself evidence the daemon is old.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub version: Option<&'static str>,
    /// The listing breadth the daemon actually applied. A daemon that predates
    /// scoped listing simply drops the request field, so its absence here is
    /// how a new client detects that its `--scope` was ignored rather than
    /// silently reading a caller-scoped answer as a fleet-wide one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub collaboration_scope: Option<MailboxScope>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub collaboration_page: Option<collaboration::CollaborationPage>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub collaboration_mailbox_snapshot: Option<collaboration::MailboxSnapshot>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub collaboration_open_counts: Option<collaboration::CollaborationOpenCounts>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub collaboration_byte_budget: Option<usize>,
    /// Body-free recovery states for an operator console's whole-fleet
    /// metadata page, keyed by original request id. Omitted otherwise (and
    /// when empty), so older clients and every other caller see no change.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub collaboration_recovery_states:
        Option<std::collections::HashMap<String, collaboration::RecoveryState>>,
    /// Present only when the daemon can restart itself. It increments across
    /// each re-exec so a client can distinguish the replacement image from
    /// the old daemon still finishing an in-flight response.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub generation: Option<u64>,
    /// Per-process daemon identity from [`daemon_boot_id`], present on every
    /// `hello` and successful config read/write from a daemon advertising
    /// [`DAEMON_BOOT_ID_CAPABILITY`]. Unlike `generation` it differs across an
    /// external stop/start.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub boot_id: Option<&'static str>,
    /// On `hello`: where a person opens this host's dashboard
    /// ([`crate::dashboard_link::origin`]), when it has one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dashboard_url: Option<String>,
    /// With `turn_evidence`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub turn_evidence: Option<Box<crate::agent_records::evidence::TurnEvidence>>,
    /// The registration an `expect_prompt` made; absent when tend could not
    /// bind it to exactly one agent session.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub prompt_token: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sessions: Option<Vec<SessionRef>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session: Option<SessionRef>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub terminal: Option<TerminalSnapshot>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub output: Option<SessionOutput>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pruned: Option<usize>,
    /// Visible pane contents for a `capture` request. `Some("")` is a
    /// real empty capture; `None` means the field is absent (any other
    /// response kind, or a `capture` whose backend returned nothing).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub capture: Option<String>,
    /// Whether a `send_prompt`'s text injection landed. Present only on a
    /// `send_prompt` response. `true` means the text is already in the pane
    /// — a caller MUST NOT resend it, even if `submitted` is `false`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sent: Option<bool>,
    /// Whether a `send_prompt`'s submit CR landed. Present only on a
    /// `send_prompt` response. `false` with `sent:true` and a requested
    /// `submit:true` is a PARTIAL success: the text is in the pane but the
    /// host rejected Enter. Inspect the current input before an Enter-only
    /// retry; never resend the whole prompt. `true` is transport acceptance,
    /// not an application acknowledgement (see `submission_confirmed`). `false` is also the
    /// normal value when `submit:false` was requested (nothing to submit).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub submitted: Option<bool>,
    /// Application-level `PromptSubmitted` evidence, separate from transport
    /// acceptance. None means unobserved (including hosts without hooks),
    /// never a reason to resend the body or blindly retry Enter.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub submission_confirmed: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub room: Option<RoomContext>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub resolved_recipient: Option<collaboration::Participant>,
    /// Handle issued by the room's namespace arbiter. Absent when the room
    /// had no free name, or when the pane could not be placed in one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub handle: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub collaboration_requests: Option<Vec<CollaborationRequest>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub turn_boundary_offers: Option<Vec<serde_json::Value>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub collaboration_overview: Option<collaboration::CollaborationOverview>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub collaboration_health: Option<collaboration::CollaborationHealth>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub collaboration_expire_summary: Option<collaboration::ExpireSummary>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub collaboration_hold: Option<collaboration::hold_review::HoldReview>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub collaboration_holds: Option<collaboration::hold_review::StaleHolds>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub collaboration_orphans: Option<collaboration::orphan_reports::OrphanReports>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub worker_drain_plan: Option<collaboration::WorkerDrainPlan>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub worker_drain_acquire: Option<collaboration::WorkerDrainAcquire>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub worker_drain_token: Option<collaboration::WorkerDrainToken>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub worker_drain_stop: Option<collaboration::WorkerDrainStop>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub worker_drain: Option<collaboration::WorkerDrainView>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub worker_drains: Option<Vec<collaboration::WorkerDrainView>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub worker_spawn: Option<collaboration::WorkerSpawnAcquisition>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub worker_spawns: Option<Vec<collaboration::WorkerSpawnView>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub swap_accounts: Option<serde_json::Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub worker_inventory: Option<collaboration::WorkerInventory>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub collaboration_request: Option<CollaborationRequest>,
    /// External endpoint event feed, returned by `external_events`. Carries the
    /// events after the cursor plus the retention/staleness signal, so a reader
    /// whose cursor fell behind pruning learns it must re-snapshot.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub external_events: Option<collaboration::ExternalFeed>,
    /// The outbound relay's receipt for an external proposal
    /// (`external_propose`): its id, and whether it went out or waits for the
    /// owner.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub external_outbound: Option<serde_json::Value>,
    /// Set on the answer to a long poll that tendd cut short to restart:
    /// nothing changed, and the same request may be asked again.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub restarting: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ask_entries: Option<Vec<AskEntry>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ask_entry: Option<AskEntry>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ask_conversations: Option<Vec<AskConversation>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ask_conversation: Option<AskConversation>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ask_agent: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ask_enabled: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ask_permission_mode: Option<crate::config::AskPermissionMode>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ask_runtime_id: Option<uuid::Uuid>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ask_providers: Option<Vec<AskProviderInfo>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub config: Option<crate::config_file::ConfigDocument>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fleet: Option<FleetSnapshot>,
    /// Content stamp of each host in `fleet` (`fleet_host_revisions_v1`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fleet_revisions: Option<std::collections::BTreeMap<String, u64>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fleet_result: Option<FleetCommandResult>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pipeline_runs: Option<Vec<PipelineRun>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pipeline_run: Option<PipelineRun>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub review_item: Option<Box<crate::review::ReviewItem>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub review_evidence_diff: Option<Box<crate::review_evidence::ReviewEvidenceDiff>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub review_items: Option<Vec<crate::review::ReviewItem>>,
    /// With `review_items`: another page follows.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub review_has_more: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub review_summary: Option<crate::review::ReviewSummary>,
    /// `work_backlog_v1`: Work records.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub work_records: Option<Vec<crate::work::WorkRecord>>,
    /// `work_backlog_v1`: one Work record.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub work_record: Option<Box<crate::work::WorkRecord>>,
    /// `work_queue_v1`: the queue.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub work_queue: Option<Box<crate::work_queue::QueueSnapshot>>,
    /// `work_queue_v1`: the item a change made or touched.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub work_queue_item: Option<Box<crate::work_queue::QueueItem>>,
    /// `work_queue_v1`: how many finished items a clear forgot.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub work_queue_cleared: Option<usize>,
    /// `decision_queue_v1`: everything pending on the person.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decision_queue: Option<Box<crate::decision_queue::PendingQueue>>,
    /// The validator of a conditional `decision_queue` read (`if_unchanged`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decision_queue_token: Option<String>,
    /// The fresh queue still matched `if_unchanged`, so `decision_queue`
    /// was left out.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub decision_queue_unchanged: bool,
    /// `decision_queue_batch_v1`: each read's own outcome, in request order.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decision_queues: Option<Vec<crate::fleet::DecisionQueueBatchResult>>,
    /// `decision_queue_batch_v1`: the results together exceed one IPC line,
    /// so none were sent; the caller reads each filter on its own. Set for
    /// no other reason.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub decision_queues_split: bool,
    #[cfg(feature = "dashboard")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub home_turn: Option<serde_json::Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub home_triage: Option<Box<[crate::home_board::triage::Receipt]>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub home_dismiss_seen: Option<Box<crate::home_board::dismiss::Outcome>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub home_older: Option<Box<collaboration::older::Outcome>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decision_older: Option<Box<[collaboration::older::Receipt]>>,
    /// `decision_queue_v1`: past decisions, newest first.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decision_history: Option<Box<crate::decision_queue::DecisionHistory>>,
    /// `system_ask_cleanup_v1`: what a cleanup closed or would close.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub system_ask_cleanup: Option<Box<collaboration::system_asks::SystemAskCleanup>>,
    /// `subject_check_v1`: the item `decision_keep` kept.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decision_keep: Option<Box<collaboration::subject_check::KeepOutcome>>,
    /// `close_unanswerable_v1`: what `decision_close_unanswerable` closed
    /// and skipped.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decision_close_unanswerable: Option<Box<collaboration::subject_check::CloseOutcome>>,
    /// `collaboration_fyi_v1`: what `decision_seen` recorded.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decision_seen: Option<Box<collaboration::fyi::SeenOutcome>>,
    /// `decision_decline_v1`: the question `decision_decline` declined.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decision_decline: Option<Box<crate::decision_queue::DeclineReceipt>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pipeline_claims: Option<Vec<PipelineClaim>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub work_operation: Option<WorkUpOperation>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub work_command: Option<WorkCommandOutput>,
    /// `swap_jobs_v1` / `swap_plan_v1`: the job, accepted job or plan.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub swap: Option<serde_json::Value>,
    /// `agent_start_v1`: the started agent's surface. WS-B: new agent.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub agent_start: Option<crate::agent_control::AgentStartResult>,
    /// `task_start_v1`: the `tend new --dry-run --json` preview, as printed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub task_preview: Option<serde_json::Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub task_start_needs_daemon: Option<bool>,
    /// `task_start_v1`: the started task, as `tend new --json` printed it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub task_start: Option<serde_json::Value>,
    /// `task_start_v1`: why a start failed, with the saved task when there
    /// is one. Set together with `ok: false` and `error`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub task_start_error: Option<crate::task_control::TaskStartFailure>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub task_finish: Option<serde_json::Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub review_submission_check: Option<Box<serde_json::Value>>,
    /// `work_hold_v1`: the granted hold's id.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub work_hold: Option<String>,
    // WS-F: snapshot
    /// `mux_snapshot_v1`: the CLI's own JSON — the listing, a saved
    /// snapshot, or a restore plan — passed through untouched.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mux_snapshot: Option<serde_json::Value>,
    /// Positive caller check for this invocation only. Never a bearer credential.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub external_owner: Option<bool>,
    /// `trusted_hubs_local_v1`: `{hubs, code_path}` (public data only).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub trusted_hubs: Option<serde_json::Value>,
    /// `mux_snapshot_v1`: a restore operation and, once done, its report.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mux_snapshot_operation: Option<crate::mux_snapshot_control::MuxSnapshotOperation>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub work_compose: Option<WorkComposeOutput>,
    /// `ask_one_shot_v1`: the provider's answer text.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ask_one_shot: Option<String>,
    /// `automation_v1`: the rule list plus the engine's switch/pause.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub automation_rules: Option<AutomationRules>,
    /// `automation_v1`: the firing ledger, newest first.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub automation_log: Option<Vec<AutomationLedgerEntry>>,
    /// `automation_v1`: what one rule would do right now.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub automation_test: Option<AutomationTestReport>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub automation_judgment: Option<crate::automation_judge::AutomationJudgment>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub launch: Option<crate::config_file::LaunchSettings>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub orchestration: Option<crate::orchestration::OrchestrationConfig>,
}

#[derive(Debug, Serialize)]
pub struct HealthInfo {
    pub version: &'static str,
    pub protocol: u32,
}

impl Response {
    #[allow(clippy::too_many_lines)] // one line per response field
    pub(super) fn ok() -> Self {
        Self {
            ok: true,
            protocol: PROTOCOL_VERSION,
            error: None,
            error_code: None,
            agents: None,
            launch_identities: None,
            agent_locations: None,
            prompts: None,
            health: None,
            collaboration_error: None,
            min_protocol: None,
            max_protocol: None,
            capabilities: None,
            version: None,
            collaboration_scope: None,
            collaboration_page: None,
            collaboration_mailbox_snapshot: None,
            collaboration_open_counts: None,
            collaboration_byte_budget: None,
            collaboration_recovery_states: None,
            generation: None,
            boot_id: None,
            dashboard_url: None,
            turn_evidence: None,
            prompt_token: None,
            sessions: None,
            session: None,
            terminal: None,
            output: None,
            pruned: None,
            capture: None,
            sent: None,
            submitted: None,
            submission_confirmed: None,
            room: None,
            resolved_recipient: None,
            handle: None,
            collaboration_requests: None,
            turn_boundary_offers: None,
            collaboration_overview: None,
            collaboration_health: None,
            collaboration_expire_summary: None,
            collaboration_hold: None,
            collaboration_holds: None,
            collaboration_orphans: None,
            worker_drain_plan: None,
            worker_drain_acquire: None,
            worker_drain_token: None,
            worker_drain_stop: None,
            worker_drain: None,
            worker_drains: None,
            worker_spawn: None,
            worker_spawns: None,
            swap_accounts: None,
            worker_inventory: None,
            collaboration_request: None,
            external_events: None,
            external_outbound: None,
            restarting: None,
            ask_entries: None,
            ask_entry: None,
            ask_conversations: None,
            ask_conversation: None,
            ask_agent: None,
            ask_enabled: None,
            ask_permission_mode: None,
            ask_runtime_id: None,
            ask_providers: None,
            config: None,
            fleet: None,
            fleet_revisions: None,
            fleet_result: None,
            pipeline_runs: None,
            pipeline_run: None,
            review_item: None,
            review_evidence_diff: None,
            review_items: None,
            review_has_more: None,
            review_summary: None,
            decision_queue: None,
            decision_queue_token: None,
            decision_queue_unchanged: false,
            decision_queues: None,
            decision_queues_split: false,
            #[cfg(feature = "dashboard")]
            home_turn: None,
            home_older: None,
            home_triage: None,
            home_dismiss_seen: None,
            decision_older: None,
            decision_history: None,
            system_ask_cleanup: None,
            decision_keep: None,
            decision_close_unanswerable: None,
            decision_seen: None,
            decision_decline: None,
            work_records: None,
            work_record: None,
            work_queue: None,
            work_queue_item: None,
            work_queue_cleared: None,
            pipeline_claims: None,
            work_operation: None,
            work_command: None,
            swap: None,
            agent_start: None,
            task_preview: None,
            task_start_needs_daemon: None,
            task_start: None,
            task_finish: None,
            review_submission_check: None,
            task_start_error: None,
            work_hold: None,
            mux_snapshot: None,
            external_owner: None,
            trusted_hubs: None,
            mux_snapshot_operation: None,
            work_compose: None,
            ask_one_shot: None,
            automation_rules: None,
            automation_log: None,
            automation_test: None,
            automation_judgment: None,
            launch: None,
            orchestration: None,
        }
    }
    pub(super) fn err(msg: impl Into<String>) -> Self {
        let mut r = Self::ok();
        r.ok = false;
        r.error = Some(msg.into());
        r
    }
    /// A collaboration error, with its typed refusal when it is one.
    pub(super) fn collaboration_err(error: &collaboration::CollaborationError) -> Self {
        let mut r = Self::err(error.to_string());
        r.error_code = collaboration::refusal::SendRefusal::of(error)
            .map(collaboration::refusal::SendRefusal::code);
        r
    }
    pub(super) fn with_agents(agents: Vec<Agent>) -> Self {
        let mut r = Self::ok();
        r.agents = Some(agents);
        r
    }
    pub(super) fn with_fleet(fleet: FleetSnapshot) -> Self {
        let mut response = Self::ok();
        response.fleet = Some(fleet);
        response
    }
    pub(super) fn with_fleet_result(result: FleetCommandResult) -> Self {
        let mut response = Self::ok();
        response.fleet_result = Some(result);
        response
    }
    pub(super) fn with_review_item(item: crate::review::ReviewItem) -> Self {
        let mut response = Self::ok();
        response.review_item = Some(Box::new(item));
        response
    }
    pub(super) fn with_review_page(page: crate::review::ReviewPage) -> Self {
        let mut response = Self::ok();
        response.review_items = Some(page.items);
        response.review_has_more = Some(page.has_more);
        response
    }
    pub(super) fn with_review_summary(summary: crate::review::ReviewSummary) -> Self {
        let mut response = Self::ok();
        response.review_summary = Some(summary);
        response
    }
    pub(super) fn with_pipeline_runs(runs: Vec<PipelineRun>) -> Self {
        let mut response = Self::ok();
        response.pipeline_runs = Some(runs);
        response
    }
    pub(super) fn with_pipeline_run(run: PipelineRun) -> Self {
        let mut response = Self::ok();
        response.pipeline_run = Some(run);
        response
    }
    pub(super) fn with_pipeline_claims(claims: Vec<PipelineClaim>) -> Self {
        let mut response = Self::ok();
        response.pipeline_claims = Some(claims);
        response
    }
    pub(super) fn with_work_operation(operation: WorkUpOperation) -> Self {
        let mut response = Self::ok();
        response.work_operation = Some(operation);
        response
    }
    pub(super) fn with_swap(value: serde_json::Value) -> Self {
        let mut response = Self::ok();
        response.swap = Some(value);
        response
    }
    pub(super) fn with_work_command(output: WorkCommandOutput) -> Self {
        let mut response = Self::ok();
        response.work_command = Some(output);
        response
    }
    pub(super) fn with_agent_start(result: crate::agent_control::AgentStartResult) -> Self {
        let mut response = Self::ok();
        response.agent_start = Some(result);
        response
    }
    pub(super) fn with_task(preview: bool, value: serde_json::Value) -> Self {
        let mut response = Self::ok();
        if preview {
            response.task_preview = Some(value);
        } else {
            response.task_start = Some(value);
        }
        response
    }
    pub(super) fn task_failed(failure: crate::task_control::TaskStartFailure) -> Self {
        let mut response = Self::err(failure.message.clone());
        response.task_start_error = Some(failure);
        response
    }
    // WS-F: snapshot
    pub(super) fn with_mux_snapshot(value: serde_json::Value) -> Self {
        let mut response = Self::ok();
        response.mux_snapshot = Some(value);
        response
    }
    pub(super) fn with_mux_snapshot_operation(
        operation: crate::mux_snapshot_control::MuxSnapshotOperation,
    ) -> Self {
        let mut response = Self::ok();
        response.mux_snapshot_operation = Some(operation);
        response
    }
    pub(super) fn with_ask_one_shot(text: String) -> Self {
        let mut response = Self::ok();
        response.ask_one_shot = Some(text);
        response
    }
    pub(super) fn with_work_compose(output: WorkComposeOutput) -> Self {
        let mut response = Self::ok();
        response.work_compose = Some(output);
        response
    }
    pub(super) fn with_prompts(prompts: Vec<crate::history::HistoryEntry>) -> Self {
        let mut r = Self::ok();
        r.prompts = Some(prompts);
        r
    }
    pub(super) fn health() -> Self {
        let mut r = Self::ok();
        r.health = Some(HealthInfo {
            version: env!("CARGO_PKG_VERSION"),
            protocol: PROTOCOL_VERSION,
        });
        r
    }
    pub(super) fn with_sessions(sessions: Vec<SessionRef>) -> Self {
        let mut r = Self::ok();
        r.sessions = Some(sessions);
        r
    }
    pub(super) fn with_session(session: SessionRef) -> Self {
        let mut r = Self::ok();
        r.session = Some(session);
        r
    }
    pub(super) fn with_terminal(terminal: TerminalSnapshot) -> Self {
        let mut r = Self::ok();
        r.terminal = Some(terminal);
        r
    }
    pub(super) fn with_output(output: SessionOutput) -> Self {
        let mut r = Self::ok();
        r.output = Some(output);
        r
    }
    pub(super) fn with_pruned(pruned: usize) -> Self {
        let mut r = Self::ok();
        r.pruned = Some(pruned);
        r
    }
    pub(super) fn with_capture(capture: Option<String>) -> Self {
        let mut r = Self::ok();
        r.capture = capture;
        r
    }
    /// A `send_prompt` success carrying the two non-atomic outcomes distinctly
    /// (Fix: honest partial-failure signal). Only built when the text landed
    /// (`sent = true`), so `ok = true`; `submitted` reflects whether the
    /// follow-up submit CR also landed.
    pub(super) fn with_send_result(sent: bool, submitted: bool) -> Self {
        let mut r = Self::ok();
        r.sent = Some(sent);
        r.submitted = Some(submitted);
        r
    }
    pub(super) fn with_handle(handle: Option<String>) -> Self {
        let mut r = Self::ok();
        r.handle = handle;
        r
    }
    pub(super) fn with_room(room: RoomContext) -> Self {
        let mut r = Self::ok();
        r.room = Some(room);
        r
    }
    pub(super) fn with_turn_boundary_offers(offers: Vec<serde_json::Value>) -> Self {
        let mut r = Self::ok();
        r.turn_boundary_offers = Some(offers);
        r
    }
    pub(super) fn with_collaboration_requests(requests: Vec<CollaborationRequest>) -> Self {
        let mut r = Self::ok();
        r.collaboration_requests = Some(requests);
        r
    }
    pub(super) fn with_scoped_collaboration_requests(
        requests: Vec<CollaborationRequest>,
        scope: MailboxScope,
    ) -> Self {
        let mut r = Self::with_collaboration_requests(requests);
        r.collaboration_scope = Some(scope);
        r
    }
    /// A read-only long poll ended early because tendd is restarting. It is
    /// still answered, so the client hears "ask again" instead of a closed
    /// socket.
    pub(super) fn restarting() -> Self {
        let mut r = Self::err("tendd is restarting; retry the wait");
        r.restarting = Some(true);
        r
    }
    pub(super) fn with_collaboration_request(request: CollaborationRequest) -> Self {
        let mut r = Self::ok();
        r.collaboration_request = Some(request);
        r
    }
    pub(super) fn with_external_outbound(receipt: serde_json::Value) -> Self {
        let mut r = Self::ok();
        r.external_outbound = Some(receipt);
        r
    }
    pub(super) fn with_external_events(feed: collaboration::ExternalFeed) -> Self {
        let mut r = Self::ok();
        r.external_events = Some(feed);
        r
    }
    pub(super) fn with_ask_entries(entries: Vec<AskEntry>) -> Self {
        let mut r = Self::ok();
        r.ask_entries = Some(entries);
        r
    }
    pub(super) fn with_ask_status(
        enabled: bool,
        permission_mode: crate::config::AskPermissionMode,
        runtime_id: uuid::Uuid,
    ) -> Self {
        let mut response = Self::ok();
        response.ask_enabled = Some(enabled);
        response.ask_permission_mode = Some(permission_mode);
        response.ask_runtime_id = Some(runtime_id);
        response
    }
    pub(super) fn with_ask_agent(agent: String) -> Self {
        let mut r = Self::ok();
        r.ask_agent = Some(agent);
        r
    }
    pub(super) fn with_ask_entry(entry: AskEntry) -> Self {
        let mut r = Self::ok();
        r.ask_entry = Some(entry);
        r
    }
    pub(super) fn with_ask_conversations(
        conversations: Vec<AskConversation>,
        active: Option<AskConversation>,
    ) -> Self {
        let mut response = Self::ok();
        response.ask_conversations = Some(conversations);
        response.ask_conversation = active;
        response
    }
    pub(super) fn with_ask_conversation(conversation: AskConversation) -> Self {
        let mut response = Self::ok();
        response.ask_conversation = Some(conversation);
        response
    }
    /// Every successful config read or write names the daemon process that
    /// served it, so a client can anchor "saved, applies on restart" to the
    /// daemon that actually took the write rather than to a cached hello.
    pub(super) fn with_config(document: crate::config_file::ConfigDocument) -> Self {
        let mut response = Self::ok();
        response.config = Some(document);
        response.boot_id = Some(daemon_boot_id());
        response
    }

    pub(super) fn with_ask_providers(providers: Vec<AskProviderInfo>) -> Self {
        let mut response = Self::ok();
        response.ask_providers = Some(providers);
        response
    }
    pub(super) fn with_automation_rules(rules: AutomationRules) -> Self {
        let mut response = Self::ok();
        response.automation_rules = Some(rules);
        response
    }
    pub(super) fn with_automation_log(entries: Vec<AutomationLedgerEntry>) -> Self {
        let mut response = Self::ok();
        response.automation_log = Some(entries);
        response
    }
    pub(super) fn with_automation_test(report: AutomationTestReport) -> Self {
        let mut response = Self::ok();
        response.automation_test = Some(report);
        response
    }
    pub(super) fn hello(restart: Option<&RestartController>) -> Self {
        let mut r = Self::ok();
        r.min_protocol = Some(MIN_PROTOCOL_VERSION);
        r.max_protocol = Some(PROTOCOL_VERSION);
        let mut capabilities = CAPABILITIES.to_vec();
        if restart.is_some() {
            capabilities.push(RESTART_CAPABILITY);
            capabilities.push(STOP_CAPABILITY);
        }
        r.capabilities = Some(capabilities);
        r.version = Some(env!("CARGO_PKG_VERSION"));
        r.generation = restart.map(RestartController::generation);
        r.boot_id = Some(daemon_boot_id());
        r
    }
}

pub(super) const RESTART_RUNNING: u8 = 0;
pub(super) const RESTART_REQUESTED: u8 = 1;
pub(super) const RESTART_STOPPING: u8 = 2;

#[cfg(test)]
mod ask_one_shot_tests {
    use super::*;

    #[test]
    fn ask_one_shot_parses_with_optional_agent_and_credential() {
        let request: Request = serde_json::from_value(serde_json::json!({
            "protocol": crate::event::PROTOCOL_VERSION,
            "kind": "ask_one_shot",
            "prompt": "Summarize these results",
        }))
        .unwrap();
        match request.body {
            RequestBody::AskOneShot {
                prompt,
                agent,
                credential,
            } => {
                assert_eq!(prompt, "Summarize these results");
                assert!(agent.is_none() && credential.is_none());
            }
            other => panic!("unexpected {other:?}"),
        }
    }
}
