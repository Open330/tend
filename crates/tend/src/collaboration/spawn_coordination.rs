//! Daemon-wide worker capacity reservations. A lease expiry is not evidence
//! that a physical launch failed: uncertain launches continue to occupy capacity.
use super::purpose::ProcessFence;
use super::{
    is_pending_session, pane_participant, pane_room, CollaborationError, CollaborationOrigin,
    CollaborationStore, LaunchPurpose, Participant, RoomId,
};
use crate::{
    event::{AgentKind, AgentState},
    tmux::PaneInfo,
};
use rusqlite::{params, Connection};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use time::OffsetDateTime;

pub const WORKER_SPAWN_CAPABILITY: &str = "collaboration_worker_spawn_v1";
pub const WORKER_SPAWN_RELEASE_CAPABILITY: &str = "collaboration_worker_spawn_release_v1";
pub const WORKER_SPAWN_MAILBOX_CAPABILITY: &str = "collaboration_worker_spawn_mailbox_v1";
const LEASE_SECONDS: i64 = 30;
const CLOSED_RETENTION_DAYS: i64 = 7;

/// A provider target is a wildcard over roles; a role target requires its
/// exact role. The role stamped on a new launch is retained even for wildcard
/// callers, so provider/reviewer calls share capacity without merging roles.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorkerSpawnSpec {
    pub agent_kind: AgentKind,
    pub role: Option<String>,
    pub launch_role: String,
}

impl WorkerSpawnSpec {
    fn normalize(mut self) -> Result<Self, CollaborationError> {
        if !matches!(
            self.agent_kind,
            AgentKind::Codex | AgentKind::ClaudeCode | AgentKind::Opencode | AgentKind::Antigravity
        ) {
            return Err(CollaborationError::WorkerLaunch(
                "not a worker provider".into(),
            ));
        }
        self.role = self.role.map(|r| r.trim().to_ascii_lowercase());
        self.launch_role = self.launch_role.trim().to_ascii_lowercase();
        if self.launch_role.is_empty()
            || self.launch_role.len() > 64
            || self
                .role
                .as_ref()
                .is_some_and(|r| r.is_empty() || r.len() > 64 || *r != self.launch_role)
        {
            return Err(CollaborationError::WorkerLaunch(
                "invalid worker routing role".into(),
            ));
        }
        Ok(self)
    }

    fn accepts_role(&self, roles: &[String]) -> bool {
        self.role
            .as_ref()
            .is_none_or(|role| roles.iter().any(|r| r.eq_ignore_ascii_case(role)))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkerSpawnPhase {
    Requested,
    Launching,
    PaneObserved,
    SessionBound,
    Failed,
    Uncertain,
}

/// Why Tend closed a request saved for a worker launch before any agent
/// received it. Derived from the launch's close detail, so rows written before
/// this type existed classify the same way.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkerLaunchCloseReason {
    /// The fenced worker process was observed to exit before taking the request.
    ProcessExited,
    /// The mux refused to create the worker pane.
    CreateRejected,
    /// The launcher failed before Begin; nothing physical was started.
    FailedBeforeBegin,
    /// The reservation lease ran out before Begin.
    ReservationExpired,
    /// An operator or the reserving session released the launch.
    Released,
    /// The worker moved to another room or endpoint.
    Moved,
    /// The worker reached Error/Stopped before taking the request.
    BecameIneligible,
    /// The worker exited through a graceful prune.
    Drained,
    /// The worker started but this request could not be bound to it.
    BindingRefused,
    Other,
}

pub(super) const BINDING_REFUSED_PREFIX: &str = "worker binding refused: ";

impl WorkerLaunchCloseReason {
    #[must_use]
    pub fn classify(detail: &str) -> Self {
        let detail = detail.trim_start();
        [
            ("observed worker process exited", Self::ProcessExited),
            ("mux create rejected", Self::CreateRejected),
            ("failed before Begin", Self::FailedBeforeBegin),
            ("reservation expired before Begin", Self::ReservationExpired),
            ("released:", Self::Released),
            ("worker moved to another room", Self::Moved),
            ("worker became ineligible", Self::BecameIneligible),
            ("fenced worker exited through graceful prune", Self::Drained),
            (BINDING_REFUSED_PREFIX, Self::BindingRefused),
        ]
        .into_iter()
        .find(|(prefix, _)| detail.starts_with(prefix))
        .map_or(Self::Other, |(_, reason)| reason)
    }

    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::ProcessExited => "process_exited",
            Self::CreateRejected => "create_rejected",
            Self::FailedBeforeBegin => "failed_before_begin",
            Self::ReservationExpired => "reservation_expired",
            Self::Released => "released",
            Self::Moved => "moved",
            Self::BecameIneligible => "became_ineligible",
            Self::Drained => "drained",
            Self::BindingRefused => "binding_refused",
            Self::Other => "other",
        }
    }

    /// Fixed detail text that `classify` maps back to `self`. Redacted views
    /// carry this instead of the launcher's raw detail.
    #[must_use]
    pub fn canonical_detail(self) -> &'static str {
        match self {
            Self::ProcessExited => "observed worker process exited",
            Self::CreateRejected => "mux create rejected",
            Self::FailedBeforeBegin => "failed before Begin",
            Self::ReservationExpired => "reservation expired before Begin",
            Self::Released => "released:",
            Self::Moved => "worker moved to another room or endpoint",
            Self::BecameIneligible => "worker became ineligible",
            Self::Drained => "fenced worker exited through graceful prune",
            Self::BindingRefused => BINDING_REFUSED_PREFIX,
            Self::Other => "worker launch closed",
        }
    }

    fn cause_hint(self) -> &'static str {
        match self {
            Self::ProcessExited | Self::BecameIneligible => {
                "Check why the worker stopped (its pane, provider sign-in, quota or startup prompt) before retrying."
            }
            Self::CreateRejected => "Fix the reported mux error before retrying.",
            Self::FailedBeforeBegin | Self::ReservationExpired => {
                "The launcher stopped before starting a worker; check the reported error before retrying."
            }
            Self::Released => {
                "The launch was released on purpose; retry only if the work is still wanted."
            }
            Self::Moved => {
                "The worker moved away; address the new location or start a new worker."
            }
            Self::Drained => "The worker was pruned; a retry starts or reuses another worker.",
            Self::BindingRefused => {
                "The started worker could not take this request (see detail); resolve the conflict before retrying."
            }
            Self::Other => "Inspect the launch with `tend workers` before retrying.",
        }
    }
}

/// A request Tend expired because its reserved worker launch closed before
/// any agent received it. Nothing was delivered and nothing is resent.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorkerLaunchClosure {
    pub launch_id: String,
    pub reason: WorkerLaunchCloseReason,
    pub detail: String,
    #[serde(with = "time::serde::rfc3339")]
    pub closed_at: OffsetDateTime,
    /// Always false: no wake, offer or claim was recorded.
    pub delivered: bool,
    /// Always false: Tend never resubmits a closed request.
    pub resubmitted: bool,
    pub next_action: String,
}

impl WorkerLaunchClosure {
    pub(super) fn new(
        launch_id: String,
        detail: String,
        closed_at: OffsetDateTime,
        request_id: &str,
    ) -> Self {
        let reason = WorkerLaunchCloseReason::classify(&detail);
        let next_action = format!(
            "Worker launch {launch_id} closed before delivery ({}). No agent received request {request_id} and Tend will not resend it. {} To retry, send one new request with a new dispatch_id; reusing this request's dispatch_id returns this closed request.",
            reason.as_str(),
            reason.cause_hint()
        );
        Self {
            launch_id,
            reason,
            detail,
            closed_at,
            delivered: false,
            resubmitted: false,
            next_action,
        }
    }

    /// The closure as seen from a launch record, for a caller that saved a
    /// request on this launch and learned it closed while starting it.
    #[must_use]
    pub fn from_view(view: &WorkerSpawnView, request_id: &str) -> Self {
        Self::new(
            view.launch_id.clone(),
            view.detail
                .clone()
                .unwrap_or_else(|| "worker launch closed".into()),
            view.closed_at.unwrap_or(view.lease_until),
            request_id,
        )
    }
}

/// Possession is not authorization: each action resolves origin again and
/// checks that it is the exact session which acquired the reservation.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorkerSpawnTicket {
    pub launch_id: String,
    pub origin: CollaborationOrigin,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum WorkerSpawnAcquisition {
    Draining {
        drain_id: String,
        expires_at: OffsetDateTime,
    },
    Reuse {
        peer: Participant,
    },
    Pending {
        launch_id: String,
        phase: WorkerSpawnPhase,
        pane: Option<String>,
        socket: Option<String>,
        detail: Option<String>,
        #[serde(default)]
        owned_by_caller: bool,
        /// A fenced pending pane, never a promoted real primary session.
        peer: Option<Participant>,
    },
    LaunchToken {
        ticket: WorkerSpawnTicket,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum WorkerSpawnAction {
    Begin,
    Renew,
    Observe {
        pane: String,
        socket: Option<String>,
    },
    /// The single mux create command finished unsuccessfully without a pane
    /// ID. This is a definite rejection, unlike a killed/timed-out command.
    CreateRejected {
        detail: String,
    },
    Uncertain {
        detail: String,
    },
    /// Explicit abandonment after investigation; does not stop any process.
    Release {
        reason: String,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) struct WorkerSpawnRecord {
    launch_id: String,
    owner: Participant,
    room: RoomId,
    agent_kind: AgentKind,
    role: String,
    phase: WorkerSpawnPhase,
    lease_until: OffsetDateTime,
    pane: Option<String>,
    socket: Option<String>,
    fence: Option<ProcessFence>,
    #[serde(default)]
    bound_session: Option<String>,
    detail: Option<String>,
    #[serde(default)]
    closed_at: Option<OffsetDateTime>,
}

/// Body-free lifecycle information for operator inventory and recovery.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorkerSpawnView {
    pub launch_id: String,
    pub room: RoomId,
    pub agent_kind: AgentKind,
    pub role: String,
    pub phase: WorkerSpawnPhase,
    pub pane: Option<String>,
    pub socket: Option<String>,
    pub detail: Option<String>,
    #[serde(with = "time::serde::rfc3339")]
    pub lease_until: OffsetDateTime,
    #[serde(default, with = "time::serde::rfc3339::option")]
    pub closed_at: Option<OffsetDateTime>,
}

impl WorkerSpawnRecord {
    fn kind_matches_drain(&self, token: &super::WorkerDrainToken) -> bool {
        self.agent_kind == token.target.agent_kind
            && self.room.host == token.target.room.host
            && self.socket == token.target.socket
    }
    // A hook can consume the grant after Observe. The next acquisition may
    // never happen, so inventory and prune must also consult that binding.
    // This is a read-only projection, never a new grant or a lease timeout.
    fn effective_phase(&self, grants: &[super::purpose::PurposeGrant]) -> WorkerSpawnPhase {
        if self.phase == WorkerSpawnPhase::PaneObserved {
            if let (Some(fence), Some(pane)) = (&self.fence, &self.pane) {
                if grants.iter().any(|g| {
                    g.confirms_worker(
                        &self.launch_id,
                        fence,
                        &self.room,
                        self.agent_kind,
                        pane,
                        self.socket.as_deref(),
                    )
                }) {
                    return WorkerSpawnPhase::SessionBound;
                }
            }
        }
        self.phase
    }
    fn incomplete_for(&self, p: &Participant, grants: &[super::purpose::PurposeGrant]) -> bool {
        (self.owner.same_session(p)
            || (self.pane.as_deref() == Some(&p.pane) && self.socket == p.socket))
            && !matches!(
                self.effective_phase(grants),
                WorkerSpawnPhase::Failed | WorkerSpawnPhase::SessionBound
            )
    }
    fn close(&mut self, detail: String) {
        self.phase = WorkerSpawnPhase::Failed;
        self.closed_at = Some(OffsetDateTime::now_utc());
        self.detail = Some(detail.chars().take(512).collect());
    }

    fn expired_history(&self) -> bool {
        self.phase == WorkerSpawnPhase::Failed
            && self.closed_at.unwrap_or(self.lease_until)
                < OffsetDateTime::now_utc() - time::Duration::days(CLOSED_RETENTION_DAYS)
    }
}

pub(super) fn load_spawns(
    connection: &Connection,
) -> Result<Vec<WorkerSpawnRecord>, CollaborationError> {
    let mut statement =
        connection.prepare("SELECT payload FROM collaboration_worker_spawns ORDER BY rowid")?;
    let rows = statement.query_map([], |row| row.get::<_, String>(0))?;
    let mut records: Vec<WorkerSpawnRecord> = rows
        .map(|row| Ok(serde_json::from_str(&row?)?))
        .collect::<Result<_, CollaborationError>>()?;
    drop(statement);
    let mut pruned = std::collections::HashSet::new();
    for record in &mut records {
        if record.phase != WorkerSpawnPhase::Failed
            && record
                .fence
                .as_ref()
                .is_some_and(ProcessFence::definitely_exited)
        {
            record.close("observed worker process exited".into());
            connection.execute(
                "UPDATE collaboration_worker_spawns SET payload=?2 WHERE id=?1",
                params![record.launch_id, serde_json::to_string(record)?],
            )?;
        }
        // Keep the close as recovery evidence if the daemon stopped before
        // expiring a saved request from this launch.
        if record.expired_history()
            && !connection.query_row(
                "SELECT EXISTS(SELECT 1 FROM collaboration_requests
                  WHERE to_agent_session_id = ?1 AND status = 'queued')",
                [super::pending_launch_session_id(&record.launch_id)],
                |row| row.get::<_, bool>(0),
            )?
        {
            connection.execute(
                "DELETE FROM collaboration_worker_spawns WHERE id=?1",
                [&record.launch_id],
            )?;
            pruned.insert(record.launch_id.clone());
        }
    }
    records.retain(|record| !pruned.contains(&record.launch_id));
    Ok(records)
}

/// Recovery reason for a request saved on a worker launch whose delivery
/// began (a wake was typed, or is part-way) but which nobody claimed before
/// the launch closed (for example, the observed worker process exited).
pub(super) const LAUNCH_CLOSED_AFTER_WAKE: &str = "worker_launch_closed";

/// The launch id a request saved for a worker launch still waits on, once
/// delivery to it began but nobody claimed it. These are exactly the queued
/// rows `expire_closed_worker_requests` must leave alone: a wake may have
/// reached the worker, so expiring them as "never delivered" would be false.
pub(super) fn delivered_unclaimed_launch(request: &super::CollaborationRequest) -> Option<&str> {
    if request.status != super::RequestStatus::Queued
        || request.claimed_at.is_some()
        || (request.notified_at.is_none() && request.wake_delivery.is_none())
    {
        return None;
    }
    request
        .to
        .agent_session_id
        .strip_prefix(super::PENDING_LAUNCH_PREFIX)
}

impl CollaborationStore {
    /// Closed launches that a delivered, unclaimed request still waits on,
    /// for the peer recovery pass. In-memory only (the launch records are
    /// loaded once and written through), and the launch lock is taken only
    /// while such a request is not yet held as interrupted: the steady state
    /// takes no lock beyond a read of the requests. Called before the
    /// mailbox transaction lock, which is taken after the launch lock
    /// elsewhere.
    pub(super) async fn closed_launches_after_delivery(&self) -> HashSet<String> {
        let candidates: HashSet<String> = self
            .requests
            .read()
            .await
            .values()
            .filter(|request| {
                !request.interruption.as_ref().is_some_and(|info| {
                    info.active
                        && info.request_id == request.id
                        && info.reason == LAUNCH_CLOSED_AFTER_WAKE
                })
            })
            .filter_map(|request| delivered_unclaimed_launch(request).map(str::to_owned))
            .collect();
        if candidates.is_empty() {
            return candidates;
        }
        self.worker_spawns
            .lock()
            .await
            .iter()
            .filter(|record| {
                record.phase == WorkerSpawnPhase::Failed && candidates.contains(&record.launch_id)
            })
            .map(|record| record.launch_id.clone())
            .collect()
    }

    async fn expire_closed_worker_requests(
        &self,
        record: &WorkerSpawnRecord,
    ) -> Result<(), CollaborationError> {
        if record.phase != WorkerSpawnPhase::Failed {
            return Ok(());
        }
        let _transaction = self.transaction_lock.lock().await;
        let session = super::pending_launch_session_id(&record.launch_id);
        let expired: Vec<_> = self
            .requests
            .read()
            .await
            .values()
            .filter(|request| {
                request.status == super::RequestStatus::Queued
                    && request.to.agent_session_id == session
                    && request.claimed_at.is_none()
                    && request.notified_at.is_none()
                    && request.wake_delivery.is_none()
            })
            .map(|request| {
                let mut request = request.clone();
                request.expire_worker_delivery(
                    record.detail.as_deref().unwrap_or("worker launch closed"),
                );
                request
            })
            .collect();
        if !expired.is_empty() {
            self.commit_request_rows(&expired).await?;
            self.publish_change();
        }
        Ok(())
    }

    /// Retire saved requests after a definite launch failure, including a
    /// daemon restart between persisting the close and expiring its requests.
    pub async fn reconcile_saved_worker_requests(&self) -> Result<(), CollaborationError> {
        let pending: std::collections::HashSet<_> = self
            .requests
            .read()
            .await
            .values()
            .filter(|request| request.status == super::RequestStatus::Queued)
            .filter_map(|request| {
                request
                    .to
                    .agent_session_id
                    .strip_prefix(super::PENDING_LAUNCH_PREFIX)
                    .map(str::to_owned)
            })
            .collect();
        if pending.is_empty() {
            return Ok(());
        }
        let now = OffsetDateTime::now_utc();
        let mut records = self.worker_spawns.lock().await;
        for record in records.iter_mut() {
            if !pending.contains(&record.launch_id) {
                continue;
            }
            let stopped =
                if record.phase == WorkerSpawnPhase::Requested && record.lease_until <= now {
                    Some("reservation expired before Begin")
                } else if let Some(fence) = record
                    .fence
                    .clone()
                    .filter(|_| record.phase != WorkerSpawnPhase::Failed)
                {
                    tokio::task::spawn_blocking(move || fence.definitely_exited())
                        .await
                        .unwrap_or(false)
                        .then_some("observed worker process exited")
                } else {
                    None
                };
            if let Some(reason) = stopped {
                let mut closed = record.clone();
                closed.close(reason.into());
                self.persist_spawn(&closed)?;
                *record = closed;
            }
            self.expire_closed_worker_requests(record).await?;
        }
        Ok(())
    }

    /// Only the session that reserved this launch can queue work before its
    /// physical pane exists.
    pub(crate) async fn reserved_worker_recipient(
        &self,
        owner: &Participant,
        launch_id: &str,
    ) -> Result<Participant, CollaborationError> {
        let records = self.worker_spawns.lock().await;
        let record = records
            .iter()
            .find(|record| {
                !owner.console
                    && record.launch_id == launch_id
                    && record.owner.same_session(owner)
                    && record.room == owner.room
                    && record.phase != WorkerSpawnPhase::Failed
                    && (record.phase != WorkerSpawnPhase::Requested
                        || record.lease_until > OffsetDateTime::now_utc())
            })
            .ok_or_else(|| CollaborationError::UnknownTarget(format!("reservation:{launch_id}")))?;
        let mut recipient = owner.clone();
        recipient.agent_session_id = super::pending_launch_session_id(launch_id);
        recipient.verified_launch_id = Some(launch_id.to_owned());
        recipient.agent_kind = record.agent_kind;
        recipient.launch_purpose = LaunchPurpose::Worker;
        recipient.state = AgentState::Starting;
        recipient.pane.clear();
        recipient.socket = None;
        recipient.alias = None;
        recipient.roles = vec![record.role.clone()];
        Ok(recipient)
    }

    /// Join saved requests to their verified worker when the process becomes
    /// observable. Running from the inventory pass also covers restart.
    pub(crate) async fn bind_reserved_worker_requests(&self, participants: &[Participant]) {
        if !participants.iter().any(|p| p.verified_launch_id.is_some()) {
            return;
        }
        let queued: Vec<_> = self
            .requests
            .read()
            .await
            .values()
            .filter(|r| {
                r.status == super::RequestStatus::Queued
                    && r.to.pane.is_empty()
                    && r.to
                        .agent_session_id
                        .starts_with(super::PENDING_LAUNCH_PREFIX)
            })
            .map(|r| (r.id.clone(), r.to.clone()))
            .collect();
        for (id, pending) in queued {
            let Some(launch) = pending.verified_launch_id.as_deref() else {
                continue;
            };
            let Ok(recipient) = super::resolve_launch_target(
                &pending,
                launch,
                participants,
                crate::config::CollaborationScope::Window,
            ) else {
                continue;
            };
            if let Err(error) = self.rebind_recipient(&id, &pending, recipient).await {
                tracing::warn!(request_id = id, %error, "joining a saved request to its worker failed");
            }
        }
    }

    pub(super) fn close_drained_spawn(
        &self,
        record: &mut WorkerSpawnRecord,
        token: &super::WorkerDrainToken,
    ) -> Result<(), CollaborationError> {
        if record.fence.as_ref() == Some(&token.process_fence) && record.kind_matches_drain(token) {
            let mut updated = record.clone();
            updated.close("fenced worker exited through graceful prune".into());
            self.persist_spawn(&updated)?;
            *record = updated;
        }
        Ok(())
    }
    pub(super) async fn unfinished_launch_for(
        &self,
        records: &[WorkerSpawnRecord],
        p: &Participant,
    ) -> bool {
        let grants = self.purposes.read().await;
        records.iter().any(|r| r.incomplete_for(p, &grants))
    }
    pub async fn worker_spawn_records(&self) -> Vec<WorkerSpawnView> {
        let records = self.worker_spawns.lock().await;
        let grants = self.purposes.read().await;
        records
            .iter()
            .map(|r| WorkerSpawnView {
                launch_id: r.launch_id.clone(),
                room: r.room.clone(),
                agent_kind: r.agent_kind,
                role: r.role.clone(),
                phase: r.effective_phase(&grants),
                pane: r.pane.clone(),
                socket: r.socket.clone(),
                detail: r.detail.clone(),
                lease_until: r.lease_until,
                closed_at: r.closed_at,
            })
            .collect()
    }

    fn prune_closed_spawns(
        &self,
        records: &mut Vec<WorkerSpawnRecord>,
    ) -> Result<(), CollaborationError> {
        if !records.iter().any(WorkerSpawnRecord::expired_history) {
            return Ok(());
        }
        if let Some(database) = &self.database {
            database.with_connection(|connection| {
                let tx = connection.transaction()?;
                for record in records.iter().filter(|r| r.expired_history()) {
                    tx.execute(
                        "DELETE FROM collaboration_worker_spawns WHERE id=?1",
                        [&record.launch_id],
                    )?;
                }
                tx.commit()?;
                Ok(())
            })?;
        }
        records.retain(|r| !r.expired_history());
        Ok(())
    }

    fn persist_spawn(&self, record: &WorkerSpawnRecord) -> Result<(), CollaborationError> {
        if let Some(database) = &self.database {
            database.with_connection(|connection| {
                connection.execute(
                    "INSERT OR REPLACE INTO collaboration_worker_spawns(id,payload) VALUES (?1,?2)",
                    params![record.launch_id, serde_json::to_string(record)?],
                )?;
                Ok(())
            })?;
        }
        Ok(())
    }

    /// The separate spawn mutex serializes acquisition across every IPC client.
    /// Never hold the mailbox transaction lock while observing a CLI process.
    #[allow(clippy::too_many_lines)] // capacity and launch expiry share this transaction order
    pub async fn acquire_worker_spawn(
        &self,
        caller: &Participant,
        origin: CollaborationOrigin,
        spec: WorkerSpawnSpec,
        participants: &[Participant],
        panes: &[PaneInfo],
    ) -> Result<WorkerSpawnAcquisition, CollaborationError> {
        self.ensure_enabled()?;
        if caller.console || is_pending_session(&caller.agent_session_id) {
            return Err(CollaborationError::ConsoleIdentity);
        }
        let spec = spec.normalize()?;
        let mut records = self.worker_spawns.lock().await;
        {
            let _transaction = self.transaction_lock.lock().await;
            self.admit_worker_work(caller).await?;
        }
        for record in records
            .iter()
            .filter(|record| record.phase == WorkerSpawnPhase::Failed)
        {
            self.expire_closed_worker_requests(record).await?;
        }
        self.prune_closed_spawns(&mut records)?;
        // Availability may have changed after this client's inventory scan.
        // Drain acquisition shares this spawn mutex, so refresh inside it.
        let mut current_participants = participants.to_vec();
        self.enrich_worker_drains(&mut current_participants).await;
        let participants = current_participants.as_slice();
        for record in records.iter_mut().filter(|r| {
            r.room == caller.room
                && r.agent_kind == spec.agent_kind
                && r.phase != WorkerSpawnPhase::Failed
        }) {
            let mut updated = record.clone();
            self.reconcile_worker_spawn(&mut updated, participants, panes)
                .await?;
            self.persist_spawn(&updated)?;
            *record = updated;
            self.expire_closed_worker_requests(record).await?;
        }
        // Busy workers remain reusable: only Error/Stopped are excluded.
        let peer = participants
            .iter()
            .filter(|p| {
                p.room == caller.room
                    && !p.same_session(caller)
                    && p.agent_kind == spec.agent_kind
                    && p.launch_purpose == LaunchPurpose::Worker
                    && !p.draining
                    && !matches!(p.state, AgentState::Error | AgentState::Stopped)
                    && spec.accepts_role(&p.roles)
            })
            .min_by_key(|p| {
                (
                    state_rank(p.state),
                    p.pane
                        .rsplit_once('%')
                        .and_then(|(_, n)| n.parse::<u64>().ok())
                        .unwrap_or(u64::MAX),
                )
            });
        if let Some(peer) = peer {
            return Ok(WorkerSpawnAcquisition::Reuse { peer: peer.clone() });
        }
        if let Some(drain) = self
            .draining_worker_pool(caller, spec.agent_kind, spec.role.as_deref())
            .await
        {
            return Ok(WorkerSpawnAcquisition::Draining {
                drain_id: drain.token.drain_id,
                expires_at: drain.token.expires_at,
            });
        }
        if let Some(record) = records.iter().find(|r| {
            r.room == caller.room
                && r.agent_kind == spec.agent_kind
                && r.phase != WorkerSpawnPhase::Failed
                && r.bound_session.as_deref() != Some(&caller.agent_session_id)
                && spec.accepts_role(std::slice::from_ref(&r.role))
        }) {
            return Ok(WorkerSpawnAcquisition::Pending {
                launch_id: record.launch_id.clone(),
                phase: record.phase,
                pane: record.pane.clone(),
                socket: record.socket.clone(),
                detail: record.detail.clone(),
                peer: pending_worker(record, participants, panes),
                owned_by_caller: record.owner.same_session(caller),
            });
        }
        let launch_id = uuid::Uuid::new_v4().to_string();
        let record = WorkerSpawnRecord {
            launch_id: launch_id.clone(),
            owner: caller.clone(),
            room: caller.room.clone(),
            agent_kind: spec.agent_kind,
            role: spec.launch_role,
            phase: WorkerSpawnPhase::Requested,
            lease_until: OffsetDateTime::now_utc() + time::Duration::seconds(LEASE_SECONDS),
            pane: None,
            socket: None,
            fence: None,
            bound_session: None,
            detail: None,
            closed_at: None,
        };
        self.persist_spawn(&record)?;
        records.push(record);
        self.publish_change();
        Ok(WorkerSpawnAcquisition::LaunchToken {
            ticket: WorkerSpawnTicket { launch_id, origin },
        })
    }

    pub async fn update_worker_spawn(
        &self,
        caller: &Participant,
        launch_id: &str,
        action: WorkerSpawnAction,
        panes: &[PaneInfo],
    ) -> Result<(), CollaborationError> {
        self.ensure_enabled()?;
        if let WorkerSpawnAction::Release { reason } = action {
            return self
                .release_worker_spawn(caller, launch_id, &reason, panes)
                .await;
        }
        let mut records = self.worker_spawns.lock().await;
        let record = records
            .iter_mut()
            .find(|r| r.launch_id == launch_id)
            .ok_or_else(|| {
                CollaborationError::WorkerLaunch(
                    "no such launch id; list launches with `tend workers`".into(),
                )
            })?;
        if !record.owner.same_session(caller) || record.room != caller.room {
            return Err(CollaborationError::ScopeDenied);
        }
        let mut updated = record.clone();
        let now = OffsetDateTime::now_utc();
        match action {
            WorkerSpawnAction::Begin => {
                // Begin is single-use, including retries. It fences an old
                // client after a Requested lease has expired or been replaced.
                if record.phase != WorkerSpawnPhase::Requested || record.lease_until <= now {
                    return Err(CollaborationError::DispatchConflict(launch_id.into()));
                }
                updated.phase = WorkerSpawnPhase::Launching;
                updated.lease_until = now + time::Duration::seconds(LEASE_SECONDS);
            }
            WorkerSpawnAction::Renew => {
                if !matches!(
                    record.phase,
                    WorkerSpawnPhase::Requested | WorkerSpawnPhase::Launching
                ) || record.lease_until <= now
                {
                    return Err(CollaborationError::DispatchConflict(launch_id.into()));
                }
                updated.lease_until = now + time::Duration::seconds(LEASE_SECONDS);
            }
            WorkerSpawnAction::Observe { pane, socket } => {
                if !matches!(
                    record.phase,
                    WorkerSpawnPhase::Launching
                        | WorkerSpawnPhase::Uncertain
                        | WorkerSpawnPhase::PaneObserved
                ) {
                    return Err(CollaborationError::DispatchConflict(launch_id.into()));
                }
                let observed = super::unique_pane(&pane, socket.as_deref(), panes)
                    .filter(|p| {
                        p.worker_launch_id.as_deref() == Some(launch_id)
                            && pane_room(&p.pane_id, p, p.socket.clone()) == record.room
                    })
                    .ok_or_else(|| {
                        CollaborationError::WorkerLaunch(
                            "worker launch stamp absent or ambiguous".into(),
                        )
                    })?;
                self.observe_spawn_pane(&mut updated, observed).await?;
            }
            WorkerSpawnAction::CreateRejected { detail } => {
                if !matches!(
                    record.phase,
                    WorkerSpawnPhase::Launching | WorkerSpawnPhase::Uncertain
                ) || record.fence.is_some()
                    || panes
                        .iter()
                        .any(|p| p.worker_launch_id.as_deref() == Some(launch_id))
                {
                    return Err(CollaborationError::DispatchConflict(launch_id.into()));
                }
                updated.close(format!("mux create rejected: {detail}"));
            }
            WorkerSpawnAction::Uncertain { detail } => {
                match record.phase {
                    // No Begin means no physical effect was authorized. Close
                    // the token so late Begin cannot resurrect it.
                    WorkerSpawnPhase::Requested => {
                        updated.close(format!("failed before Begin: {detail}"));
                    }
                    WorkerSpawnPhase::Launching | WorkerSpawnPhase::Uncertain => {
                        updated.phase = WorkerSpawnPhase::Uncertain;
                        updated.detail = Some(detail.chars().take(512).collect());
                    }
                    _ => {}
                }
            }
            WorkerSpawnAction::Release { .. } => {
                unreachable!("release dispatched before taking the lock")
            }
        }
        self.persist_spawn(&updated)?;
        *record = updated;
        self.expire_closed_worker_requests(record).await?;
        self.publish_change();
        Ok(())
    }

    /// A console/operator or the exact originating session can abandon a
    /// reservation. This is explicit recovery, never an automatic lease expiry.
    pub async fn release_worker_spawn(
        &self,
        caller: &Participant,
        launch_id: &str,
        reason: &str,
        panes: &[PaneInfo],
    ) -> Result<(), CollaborationError> {
        self.ensure_enabled()?;
        let reason = reason.trim();
        if reason.is_empty() || reason.len() > 512 {
            return Err(CollaborationError::WorkerLaunch(
                "release needs a reason (1-512 bytes)".into(),
            ));
        }
        let mut records = self.worker_spawns.lock().await;
        let record = records
            .iter_mut()
            .find(|r| r.launch_id == launch_id)
            .ok_or_else(|| {
                CollaborationError::WorkerLaunch(
                    "no such launch id; list launches with `tend workers`".into(),
                )
            })?;
        if !caller.console && !record.owner.same_session(caller) {
            return Err(CollaborationError::ScopeDenied);
        }
        if record.phase == WorkerSpawnPhase::Failed {
            return Ok(());
        }
        if record.phase == WorkerSpawnPhase::Launching
            && record.lease_until > OffsetDateTime::now_utc()
        {
            return Err(CollaborationError::WorkerLaunch(
                "launch is still active; stop the launcher and let its lease expire before release"
                    .into(),
            ));
        }
        let fence = match record.fence.clone() {
            Some(fence) => Some(fence),
            None => self.worker_launch_fence(launch_id).await,
        };
        if let Some(fence) = fence {
            let (exited, location) = observe_fence(
                fence,
                record.agent_kind,
                record.pane.clone(),
                record.socket.clone(),
                panes.to_vec(),
            )
            .await;
            let moved = location
                .as_ref()
                .is_some_and(|p| !same_spawn_location(record, p));
            if !exited && !moved {
                return Err(CollaborationError::WorkerLaunch("worker process still matches or cannot be disproved; stop it or verify its move before release".into()));
            }
        } else {
            // Without a committed grant, a stamp is still evidence of a
            // live effect; inspect it without minting worker authority.
            let kind = record.agent_kind;
            let stamped: Vec<_> = panes
                .iter()
                .filter(|p| p.worker_launch_id.as_deref() == Some(launch_id))
                .cloned()
                .collect();
            if tokio::task::spawn_blocking(move || {
                stamped
                    .iter()
                    .any(|p| ProcessFence::observe(p, kind).is_some())
            })
            .await
            .unwrap_or(true)
            {
                return Err(CollaborationError::WorkerLaunch(
                    "stamped worker process is still live; inspect or stop it before release"
                        .into(),
                ));
            }
        }
        let mut updated = record.clone();
        updated.close(format!("released: {reason}"));
        self.persist_spawn(&updated)?;
        *record = updated;
        self.expire_closed_worker_requests(record).await?;
        self.publish_change();
        Ok(())
    }

    async fn observe_spawn_pane(
        &self,
        record: &mut WorkerSpawnRecord,
        pane: &PaneInfo,
    ) -> Result<(), CollaborationError> {
        // Once committed, removal of a grant can be an explicit Primary
        // decision. An Observe retry must never recreate that authority.
        if record.fence.is_some() && self.worker_launch_fence(&record.launch_id).await.is_none() {
            return Err(CollaborationError::DispatchConflict(
                record.launch_id.clone(),
            ));
        }
        // The ordinary single-use process-fenced grant remains the authority.
        self.register_worker_launch(record.launch_id.clone(), pane.clone(), record.agent_kind)
            .await?;
        record.fence = self.worker_launch_fence(&record.launch_id).await;
        record.pane = Some(pane.pane_id.clone());
        record.socket.clone_from(&pane.socket);
        record.bound_session = self.worker_launch_binding(&record.launch_id).await;
        record.phase = if record.bound_session.is_some() {
            WorkerSpawnPhase::SessionBound
        } else {
            WorkerSpawnPhase::PaneObserved
        };
        record.detail = None;
        Ok(())
    }

    async fn reconcile_worker_spawn(
        &self,
        record: &mut WorkerSpawnRecord,
        participants: &[Participant],
        panes: &[PaneInfo],
    ) -> Result<(), CollaborationError> {
        let now = OffsetDateTime::now_utc();
        if record.phase == WorkerSpawnPhase::Requested {
            if record.lease_until <= now {
                // No physical effect was authorized. Late Begin will refuse.
                record.close("reservation expired before Begin".into());
            }
            return Ok(());
        }
        if record.pane.is_none() {
            let matches: Vec<_> = panes
                .iter()
                .filter(|p| {
                    p.worker_launch_id.as_deref() == Some(&record.launch_id)
                        && pane_room(&p.pane_id, p, p.socket.clone()) == record.room
                })
                .collect();
            if let Some(pane) = matches.first().filter(|first| {
                matches.iter().all(|p| {
                    p.pane_id == first.pane_id
                        && p.socket == first.socket
                        && p.pane_pid == first.pane_pid
                })
            }) {
                // A crash after stamping but before reporting can be recovered.
                // Failure to observe the process is uncertainty, never permission
                // to spawn a replacement.
                // A pane mark can outlive its process. Recover only a grant
                // already registered for this launch; never mint authority
                // from a stale stamp after a crash.
                if let Some(fence) = self.worker_launch_fence(&record.launch_id).await {
                    record.fence = Some(fence);
                    record.pane = Some(pane.pane_id.clone());
                    record.socket.clone_from(&pane.socket);
                    record.phase = WorkerSpawnPhase::PaneObserved;
                } else {
                    record.phase = WorkerSpawnPhase::Uncertain;
                    record.detail = Some(
                        "pane stamped but grant not committed; explicit reconciliation required"
                            .into(),
                    );
                }
            } else if record.lease_until <= now {
                record.phase = WorkerSpawnPhase::Uncertain;
                record.detail = Some(
                    "launch lease expired without an unambiguous pane; reconciliation required"
                        .into(),
                );
            }
        }
        if let Some(session) = self.worker_launch_binding(&record.launch_id).await {
            record.bound_session = Some(session);
        }
        // Grant commit and record commit are separate writes. Recover the
        // existing fence even if its stamped pane has moved out of this room.
        if record.fence.is_none() {
            record.fence = self.worker_launch_fence(&record.launch_id).await;
        }
        let Some(fence) = record.fence.clone() else {
            return Ok(());
        };
        let kind = record.agent_kind;
        let (exited, location) = observe_fence(
            fence,
            kind,
            record.pane.clone(),
            record.socket.clone(),
            panes.to_vec(),
        )
        .await;
        if record.pane.is_none() {
            if let Some(pane) = location.as_ref().filter(|p| same_spawn_location(record, p)) {
                record.pane = Some(pane.pane_id.clone());
                record.socket.clone_from(&pane.socket);
                record.phase = WorkerSpawnPhase::PaneObserved;
            }
        }
        if exited {
            record.close("observed worker process exited".into());
        } else if location
            .as_ref()
            .is_some_and(|p| !same_spawn_location(record, p))
        {
            // Positive process evidence in another room/endpoint is a move,
            // not uncertainty about whether the old room still owns capacity.
            record.close("worker moved to another room or endpoint".into());
        } else if location.is_none() {
            record.phase = WorkerSpawnPhase::Uncertain;
            record.detail = Some("worker endpoint no longer matches its process fence".into());
        } else if let Some(peer) = participants.iter().find(|p| {
            Some(&p.pane) == record.pane.as_ref()
                && p.socket == record.socket
                && p.agent_kind == kind
                && p.room == record.room
                && p.launch_purpose == LaunchPurpose::Worker
                && !is_pending_session(&p.agent_session_id)
        }) {
            record.bound_session = Some(peer.agent_session_id.clone());
            if matches!(peer.state, AgentState::Error | AgentState::Stopped) {
                record.close("worker became ineligible for reuse".into());
            } else {
                record.phase = WorkerSpawnPhase::SessionBound;
            }
        }
        Ok(())
    }
}

fn same_spawn_location(record: &WorkerSpawnRecord, pane: &PaneInfo) -> bool {
    pane_room(&pane.pane_id, pane, pane.socket.clone()) == record.room
        && record.pane.as_deref().is_none_or(|id| id == pane.pane_id)
        && record
            .socket
            .as_deref()
            .is_none_or(|socket| pane.socket.as_deref() == Some(socket))
}

async fn observe_fence(
    fence: ProcessFence,
    kind: AgentKind,
    pane: Option<String>,
    socket: Option<String>,
    panes: Vec<PaneInfo>,
) -> (bool, Option<PaneInfo>) {
    tokio::task::spawn_blocking(move || {
        // An exited fence matches no live pane (a reused pid has a new
        // birth), so probing every pane would only burn the caller's budget.
        if fence.definitely_exited() {
            return (true, None);
        }
        let exited = false;
        let matches = |p: &&PaneInfo| ProcessFence::observe(p, kind).as_ref() == Some(&fence);
        // The fast path avoids probing unrelated panes on ordinary calls.
        if let Some(found) = pane
            .as_deref()
            .and_then(|id| super::unique_pane(id, socket.as_deref(), &panes))
            .filter(|p| matches(p))
        {
            return (exited, Some(found.clone()));
        }
        let locations: Vec<_> = panes.iter().filter(matches).collect();
        let location = locations
            .first()
            .filter(|first| {
                locations.iter().all(|p| {
                    p.pane_id == first.pane_id
                        && p.socket == first.socket
                        && pane_room(&p.pane_id, p, p.socket.clone())
                            == pane_room(&first.pane_id, first, first.socket.clone())
                })
            })
            .map(|p| (*p).clone());
        (exited, location)
    })
    .await
    .unwrap_or((false, None))
}

fn state_rank(state: AgentState) -> u8 {
    match state {
        AgentState::Idle => 0,
        AgentState::Working => 1,
        AgentState::Starting => 2,
        _ => 3,
    }
}

fn pending_worker(
    record: &WorkerSpawnRecord,
    participants: &[Participant],
    panes: &[PaneInfo],
) -> Option<Participant> {
    if !matches!(
        record.phase,
        WorkerSpawnPhase::PaneObserved | WorkerSpawnPhase::SessionBound
    ) {
        return None;
    }
    // A consumed grant cannot bootstrap a second conversation in the same
    // still-running CLI (/new may not have emitted its first hook yet).
    if record.bound_session.is_some() {
        return None;
    }
    let pane = super::unique_pane(record.pane.as_deref()?, record.socket.as_deref(), panes)?;
    if pane_room(&pane.pane_id, pane, pane.socket.clone()) != record.room {
        return None;
    }
    // In particular do not elevate a paneless Codex thread assigned by cwd,
    // or a new primary conversation started in the worker's old CLI.
    if participants.iter().any(|p| {
        p.pane == pane.pane_id
            && p.socket == pane.socket
            && !is_pending_session(&p.agent_session_id)
            && p.launch_purpose != LaunchPurpose::Worker
    }) {
        return None;
    }
    let mut peer = pane_participant(pane, pane.socket.clone(), None);
    peer.agent_kind = record.agent_kind;
    peer.launch_purpose = LaunchPurpose::Worker;
    Some(peer)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::collaboration::CollaborationOptions;

    fn caller() -> Participant {
        serde_json::from_value(serde_json::json!({
            "agent_kind":"claude_code", "agent_session_id":"owner", "pane":"%1",
            "socket":"default", "room":{"host":"tmux","socket":"default","window_id":"@1"},
            "state":"idle"
        }))
        .unwrap()
    }

    fn origin() -> CollaborationOrigin {
        CollaborationOrigin {
            exact_session: false,
            pane: "%1".into(),
            socket: Some("default".into()),
            console: false,
            agent_session_id: Some("owner".into()),
        }
    }

    fn spec(role: Option<&str>) -> WorkerSpawnSpec {
        WorkerSpawnSpec {
            agent_kind: AgentKind::Codex,
            role: role.map(str::to_owned),
            launch_role: role.unwrap_or("reviewer").into(),
        }
    }

    async fn acquire(store: &CollaborationStore, role: Option<&str>) -> WorkerSpawnAcquisition {
        store
            .acquire_worker_spawn(&caller(), origin(), spec(role), &[], &[])
            .await
            .unwrap()
    }

    fn ticket(acquisition: WorkerSpawnAcquisition) -> WorkerSpawnTicket {
        let WorkerSpawnAcquisition::LaunchToken { ticket } = acquisition else {
            panic!("expected a launch token")
        };
        ticket
    }

    async fn expire(store: &CollaborationStore) {
        let mut records = store.worker_spawns.lock().await;
        for record in records.iter_mut() {
            record.lease_until = OffsetDateTime::now_utc() - time::Duration::seconds(1);
            store.persist_spawn(record).unwrap();
        }
    }

    #[tokio::test]
    async fn prune_sees_a_consumed_grant_before_the_next_acquisition() {
        let store = CollaborationStore::in_memory(CollaborationOptions::default());
        let launch = ticket(acquire(&store, None).await);
        let mut child = caller();
        child.pane = "%2".into();
        child.agent_session_id = "child".into();
        child.agent_kind = AgentKind::Codex;
        let mut records = store.worker_spawns.lock().await;
        let r = &mut records[0];
        r.phase = WorkerSpawnPhase::PaneObserved;
        r.pane = Some(child.pane.clone());
        r.socket.clone_from(&child.socket);
        r.fence = Some(ProcessFence {
            pid: 42,
            birth: "old".into(),
        });
        let grant = serde_json::json!({
            "id":launch.launch_id, "room":r.room, "kind":child.agent_kind,
            "pane":child.pane, "socket":child.socket, "purpose":LaunchPurpose::Worker,
            "fence":r.fence, "consumed_by": "child"
        });
        assert!(r.incomplete_for(&caller(), &[]));
        for (key, value) in [
            ("consumed_by", serde_json::Value::Null),
            ("pane", serde_json::json!("%3")),
            ("fence", serde_json::json!({"pid":42,"birth":"new"})),
        ] {
            let mut bad = grant.clone();
            bad[key] = value;
            assert!(r.incomplete_for(&child, &[serde_json::from_value(bad).unwrap()]));
        }
        store
            .purposes
            .write()
            .await
            .push(serde_json::from_value(grant).unwrap());
        assert!(!store.unfinished_launch_for(&records, &caller()).await);
        assert!(!store.unfinished_launch_for(&records, &child).await);
        records[0].phase = WorkerSpawnPhase::Uncertain;
        assert!(store.unfinished_launch_for(&records, &child).await);
        records[0].phase = WorkerSpawnPhase::PaneObserved;
        drop(records);
        assert_eq!(
            store.worker_spawn_records().await[0].phase,
            WorkerSpawnPhase::SessionBound
        );
    }

    #[tokio::test]
    async fn an_expired_reservation_closes_its_saved_request_before_replacement() {
        let store = CollaborationStore::in_memory(CollaborationOptions::default());
        let owner = caller();
        let first = ticket(acquire(&store, None).await);
        let mut other = owner.clone();
        other.agent_session_id = "other".into();
        assert!(store
            .reserved_worker_recipient(&other, &first.launch_id)
            .await
            .is_err());
        let target = store
            .reserved_worker_recipient(&owner, &first.launch_id)
            .await
            .unwrap();
        let saved = store
            .create(
                owner.clone(),
                target,
                super::super::NewRequest {
                    body: "saved before start".into(),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        expire(&store).await;
        store.reconcile_saved_worker_requests().await.unwrap();
        let closed = store.peek_for(&owner, &saved.id).await.unwrap();
        assert_eq!(closed.status, super::super::RequestStatus::Expired);
        let closure = closed.worker_launch_closure().expect("launch closure");
        assert_eq!(closure.launch_id, first.launch_id);
        assert_eq!(closure.reason, WorkerLaunchCloseReason::ReservationExpired);
        let next = ticket(acquire(&store, None).await);
        assert_ne!(first.launch_id, next.launch_id);
    }

    /// A wake was typed for a request saved on a launch, nobody claimed it,
    /// and the launch then closed with "observed worker process exited".
    /// Delivery is uncertain, so the row is neither expired as undelivered
    /// nor left silently queued: it enters the ordinary peer recovery path,
    /// survives a restart (including a row from before any recovery pass)
    /// and a pruned launch record, opens exactly one decision, and ends when
    /// the operator retires it. A sibling request that never got a wake keeps
    /// its pre-delivery expiry.
    #[allow(clippy::too_many_lines)] // one episode across restart and prune
    #[tokio::test]
    async fn a_closed_launch_after_a_wake_is_an_uncertain_interruption_not_an_expiry() {
        use super::super::{NewRequest, RequestStatus};
        let dir = tempfile::tempdir().unwrap();
        let options = CollaborationOptions {
            path: Some(dir.path().join("closed-wake.sqlite3")),
            ..Default::default()
        };
        let store = CollaborationStore::load(options.clone()).await.unwrap();
        let owner = caller();
        let launch = ticket(acquire(&store, None).await);
        let target = store
            .reserved_worker_recipient(&owner, &launch.launch_id)
            .await
            .unwrap();
        let new = |body: &str| NewRequest {
            body: body.into(),
            dispatch_id: Some(uuid::Uuid::new_v4().to_string()),
            ..Default::default()
        };
        let woken = store
            .create(owner.clone(), target.clone(), new("woken"))
            .await
            .unwrap();
        let unwoken = store
            .create(owner.clone(), target, new("never woken"))
            .await
            .unwrap();
        store.mark_notified(&woken.id).await.unwrap();
        {
            let mut records = store.worker_spawns.lock().await;
            records[0].close("observed worker process exited".into());
            store.persist_spawn(&records[0]).unwrap();
        }
        // Historical row: the daemon restarts before any recovery pass.
        drop(store);
        let store = CollaborationStore::load(options.clone()).await.unwrap();
        store.reconcile_saved_worker_requests().await.unwrap();
        let expired = store.peek_for(&owner, &unwoken.id).await.unwrap();
        assert_eq!(
            expired.status,
            RequestStatus::Expired,
            "pre-delivery expiry"
        );
        assert_eq!(
            expired.worker_launch_closure().unwrap().reason,
            WorkerLaunchCloseReason::ProcessExited
        );
        let held = store.peek_for(&owner, &woken.id).await.unwrap();
        assert_eq!(
            held.status,
            RequestStatus::Queued,
            "a woken row is not expired"
        );
        assert!(!held.peer_interrupted());

        store.reconcile_peer_interruptions(&[]).await.unwrap();
        let held = store.peek_for(&owner, &woken.id).await.unwrap();
        assert!(held.peer_interrupted());
        let info = held.interruption.clone().unwrap();
        assert_eq!(info.reason, LAUNCH_CLOSED_AFTER_WAKE);
        assert_eq!(held.status, RequestStatus::Queued);
        assert_eq!(held.to, woken.to, "never rebound");
        assert!(held.claimed_at.is_none() && held.reply.is_none());
        assert!(
            store.pending_human_notifications().await.is_empty(),
            "the healthy coordinator gets the first recovery opportunity"
        );

        // Unacknowledged past the grace: one human decision.
        store
            .requests
            .write()
            .await
            .get_mut(&woken.id)
            .unwrap()
            .interruption
            .as_mut()
            .unwrap()
            .observed_at -= time::Duration::minutes(3);
        store.reconcile_peer_interruptions(&[]).await.unwrap();
        let items = store.pending_human_notifications().await;
        assert_eq!(items.len(), 1);
        let action = items[0].clone();
        assert_eq!(action.parent_request_id.as_deref(), Some(woken.id.as_str()));
        assert!(
            action.body.contains("Delivery is uncertain"),
            "{}",
            action.body
        );
        assert!(action.body.contains(&launch.launch_id));
        assert!(action.body.contains("did not expire, resend, or rebind"));
        let changes = store.subscribe();
        store.reconcile_peer_interruptions(&[]).await.unwrap();
        assert!(
            !changes.has_changed().unwrap(),
            "a steady pass writes nothing"
        );

        // Restart, then the closed launch record is pruned: same episode,
        // same single item.
        drop(changes);
        drop(store);
        let store = CollaborationStore::load(options).await.unwrap();
        store.worker_spawns.lock().await.clear();
        store.reconcile_peer_interruptions(&[]).await.unwrap();
        store.reconcile_saved_worker_requests().await.unwrap();
        let held = store.peek_for(&owner, &woken.id).await.unwrap();
        assert!(held.peer_interrupted());
        assert_eq!(held.status, RequestStatus::Queued);
        assert_eq!(
            held.interruption
                .as_ref()
                .unwrap()
                .action_request_id
                .as_deref(),
            Some(action.id.as_str())
        );
        let (open, _) = store.open_human_requests(10).await.unwrap();
        assert_eq!(open.len(), 1, "no duplicate decision");

        // The operator's retry path: retire, then the item closes.
        store
            .retire_request(&woken.id, "launch exited after wake", "tend workers", false)
            .await
            .unwrap();
        store.reconcile_peer_interruptions(&[]).await.unwrap();
        let retired = store.peek_for(&owner, &woken.id).await.unwrap();
        assert_eq!(retired.status, RequestStatus::Cancelled);
        assert!(!retired.peer_interrupted());
        assert!(store.pending_human_notifications().await.is_empty());
    }

    #[test]
    fn close_details_classify_to_precise_reasons() {
        for (detail, reason) in [
            (
                "observed worker process exited",
                WorkerLaunchCloseReason::ProcessExited,
            ),
            (
                "mux create rejected: no space",
                WorkerLaunchCloseReason::CreateRejected,
            ),
            (
                "failed before Begin: x",
                WorkerLaunchCloseReason::FailedBeforeBegin,
            ),
            (
                "reservation expired before Begin",
                WorkerLaunchCloseReason::ReservationExpired,
            ),
            ("released: stuck", WorkerLaunchCloseReason::Released),
            (
                "worker moved to another room or endpoint",
                WorkerLaunchCloseReason::Moved,
            ),
            (
                "worker became ineligible for reuse",
                WorkerLaunchCloseReason::BecameIneligible,
            ),
            (
                "fenced worker exited through graceful prune",
                WorkerLaunchCloseReason::Drained,
            ),
            (
                "worker binding refused: overlap",
                WorkerLaunchCloseReason::BindingRefused,
            ),
            ("worker launch closed", WorkerLaunchCloseReason::Other),
        ] {
            assert_eq!(
                WorkerLaunchCloseReason::classify(detail),
                reason,
                "{detail}"
            );
        }
    }

    #[tokio::test]
    async fn an_ordinary_expiry_is_not_reported_as_a_launch_closure() {
        let store = CollaborationStore::in_memory(CollaborationOptions::default());
        let owner = caller();
        let launch = ticket(acquire(&store, None).await);
        let target = store
            .reserved_worker_recipient(&owner, &launch.launch_id)
            .await
            .unwrap();
        let mut saved = store
            .create(
                owner.clone(),
                target,
                super::super::NewRequest {
                    body: "saved".into(),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        assert!(saved.worker_launch_closure().is_none());
        // A sweep expiry writes no launch-closure update.
        saved.status = super::super::RequestStatus::Expired;
        assert!(saved.worker_launch_closure().is_none());
        // A launch closure on a request that was already claimed is not a
        // pre-delivery closure.
        saved.expire_worker_delivery("observed worker process exited");
        assert!(saved.worker_launch_closure().is_some());
        saved.claimed_at = Some(OffsetDateTime::now_utc());
        assert!(saved.worker_launch_closure().is_none());
        // Nor one that was already notified.
        saved.claimed_at = None;
        saved.notified_at = Some(OffsetDateTime::now_utc());
        assert!(saved.worker_launch_closure().is_none());
    }

    #[test]
    fn canonical_details_classify_back_to_their_reason() {
        for reason in [
            WorkerLaunchCloseReason::ProcessExited,
            WorkerLaunchCloseReason::CreateRejected,
            WorkerLaunchCloseReason::FailedBeforeBegin,
            WorkerLaunchCloseReason::ReservationExpired,
            WorkerLaunchCloseReason::Released,
            WorkerLaunchCloseReason::Moved,
            WorkerLaunchCloseReason::BecameIneligible,
            WorkerLaunchCloseReason::Drained,
            WorkerLaunchCloseReason::BindingRefused,
            WorkerLaunchCloseReason::Other,
        ] {
            assert_eq!(
                WorkerLaunchCloseReason::classify(reason.canonical_detail()),
                reason
            );
        }
    }

    /// A launch-closed request whose pending recipient already had its pane
    /// bound (the live `pending-launch:<uuid>` on `rmux:%243` case).
    async fn pane_bound_closed_request(
        detail: &str,
    ) -> (super::super::CollaborationRequest, String) {
        let store = CollaborationStore::in_memory(CollaborationOptions::default());
        let owner = caller();
        let launch = ticket(acquire(&store, None).await);
        let target = store
            .reserved_worker_recipient(&owner, &launch.launch_id)
            .await
            .unwrap();
        let mut saved = store
            .create(
                owner,
                target,
                super::super::NewRequest {
                    body: "private instructions".into(),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        saved.to.pane = "%243".into();
        saved.to.socket = Some("rmux".into());
        saved.expire_worker_delivery(detail);
        (saved, launch.launch_id)
    }

    #[tokio::test]
    async fn a_pane_bound_pending_launch_closure_is_reported() {
        let (saved, launch_id) = pane_bound_closed_request("observed worker process exited").await;
        assert!(saved.to.agent_session_id.starts_with("pending-launch:"));
        let closure = saved.worker_launch_closure().expect("pane-bound closure");
        assert_eq!(closure.launch_id, launch_id);
        assert_eq!(closure.reason, WorkerLaunchCloseReason::ProcessExited);
        assert!(!closure.delivered && !closure.resubmitted);
    }

    #[tokio::test]
    async fn outcome_view_keeps_a_canonical_closure_without_raw_detail() {
        use super::super::CollaborationReadView;
        let raw = "worker binding refused: overlaps /secret/customer/path";
        let (saved, launch_id) = pane_bound_closed_request(raw).await;
        // A later update must not hide the closure on the projection.
        let mut later = saved.clone();
        later.append_update(
            super::super::Participant::console(later.from.room.clone()),
            "operator note with private text".into(),
            OffsetDateTime::now_utc(),
        );
        for request in [saved, later] {
            let mut outcome = request.clone();
            CollaborationReadView::Outcome.apply(&mut outcome);
            let closure = outcome.worker_launch_closure().expect("exact closure kept");
            assert_eq!(closure.launch_id, launch_id);
            assert_eq!(closure.reason, WorkerLaunchCloseReason::BindingRefused);
            assert_eq!(
                closure.detail,
                WorkerLaunchCloseReason::BindingRefused.canonical_detail()
            );
            let json = serde_json::to_string(&outcome).unwrap();
            assert!(!json.contains("/secret/customer/path"), "{json}");
            assert!(!json.contains("private instructions"), "{json}");
            assert!(!json.contains("operator note with private text"), "{json}");

            // List privacy is unchanged: metadata/preview views strip it.
            for view in [
                CollaborationReadView::Metadata,
                CollaborationReadView::Preview,
            ] {
                let mut listed = request.clone();
                view.apply(&mut listed);
                assert!(listed.worker_launch_closure().is_none());
                assert!(!serde_json::to_string(&listed).unwrap().contains("/secret/"));
            }
        }
    }

    #[tokio::test]
    async fn a_saved_execute_request_expires_if_binding_would_overlap_another_worker() {
        use crate::collaboration::{NewRequest, RequestStatus, WorkMode};
        let store = CollaborationStore::in_memory(CollaborationOptions::default());
        let dir = tempfile::tempdir().unwrap();
        let cwd = |name| dir.path().join(name).to_string_lossy().into_owned();
        let mut owner = caller();
        owner.cwd = Some(cwd("initial"));
        let launch = ticket(acquire(&store, None).await);
        let target = store
            .reserved_worker_recipient(&owner, &launch.launch_id)
            .await
            .unwrap();
        let input = NewRequest {
            body: "edit".into(),
            work_mode: WorkMode::Execute,
            paths: vec!["src".into()],
            ..Default::default()
        };
        let awaiting = store
            .create(owner.clone(), target, input.clone())
            .await
            .unwrap();
        let mut competing = owner.clone();
        competing.pane = "%8".into();
        competing.agent_session_id = "other-worker".into();
        competing.cwd = Some(cwd("actual"));
        let overlap = store.create(owner.clone(), competing, input).await.unwrap();
        let mut launched = owner.clone();
        launched.pane = "%2".into();
        launched.agent_session_id = "worker".into();
        launched.agent_kind = AgentKind::Codex;
        launched.launch_purpose = LaunchPurpose::Worker;
        launched.verified_launch_id = Some(launch.launch_id);
        launched.cwd = Some(cwd("actual"));
        store.bind_reserved_worker_requests(&[launched]).await;
        let result = store.peek_for(&owner, &awaiting.id).await.unwrap();
        assert_eq!(result.status, RequestStatus::Expired);
        assert!(result.updates[0].body.contains(&overlap.id));
    }

    #[tokio::test]
    async fn concurrent_provider_and_role_calls_share_one_launch() {
        let store = CollaborationStore::in_memory(CollaborationOptions::default());
        let (provider, role) =
            tokio::join!(acquire(&store, None), acquire(&store, Some("REVIEWER")));
        let outcomes = [provider, role];
        assert_eq!(
            outcomes
                .iter()
                .filter(|o| matches!(o, WorkerSpawnAcquisition::LaunchToken { .. }))
                .count(),
            1
        );
        assert_eq!(
            outcomes
                .iter()
                .filter(|o| matches!(o, WorkerSpawnAcquisition::Pending { peer: None, .. }))
                .count(),
            1
        );
        assert_eq!(store.worker_spawns.lock().await.len(), 1);
        // A genuinely different role is separate capacity, not an affinity key.
        assert!(matches!(
            acquire(&store, Some("implementer")).await,
            WorkerSpawnAcquisition::LaunchToken { .. }
        ));
        assert!(matches!(
            acquire(&store, None).await,
            WorkerSpawnAcquisition::Pending { .. }
        ));
    }

    #[tokio::test]
    async fn expired_requested_can_be_replaced_but_old_begin_is_fenced() {
        let store = CollaborationStore::in_memory(CollaborationOptions::default());
        let old = ticket(acquire(&store, None).await);
        expire(&store).await;
        let new = ticket(acquire(&store, None).await);
        assert_ne!(old.launch_id, new.launch_id);
        assert!(store
            .update_worker_spawn(&caller(), &old.launch_id, WorkerSpawnAction::Begin, &[])
            .await
            .is_err());
        store
            .update_worker_spawn(&caller(), &new.launch_id, WorkerSpawnAction::Begin, &[])
            .await
            .unwrap();
        // Retrying Begin can never authorize a second physical launch.
        assert!(store
            .update_worker_spawn(&caller(), &new.launch_id, WorkerSpawnAction::Begin, &[])
            .await
            .is_err());
    }

    #[tokio::test]
    async fn expired_launching_survives_restart_as_uncertain_not_a_new_token() {
        let dir = tempfile::tempdir().unwrap();
        let opts = CollaborationOptions {
            path: Some(dir.path().join("launches.sqlite3")),
            ..Default::default()
        };
        let store = CollaborationStore::load(opts.clone()).await.unwrap();
        let first = ticket(acquire(&store, None).await);
        store
            .update_worker_spawn(&caller(), &first.launch_id, WorkerSpawnAction::Begin, &[])
            .await
            .unwrap();
        store
            .update_worker_spawn(&caller(), &first.launch_id, WorkerSpawnAction::Renew, &[])
            .await
            .unwrap();
        expire(&store).await;
        drop(store);
        let store = CollaborationStore::load(opts).await.unwrap();
        for _ in 0..3 {
            let WorkerSpawnAcquisition::Pending {
                launch_id,
                phase,
                peer,
                ..
            } = acquire(&store, None).await
            else {
                panic!("uncertain launch must occupy capacity")
            };
            assert_eq!(launch_id, first.launch_id);
            assert_eq!(phase, WorkerSpawnPhase::Uncertain);
            assert!(peer.is_none());
        }
        assert!(store
            .update_worker_spawn(&caller(), &first.launch_id, WorkerSpawnAction::Begin, &[])
            .await
            .is_err());
        assert!(store
            .update_worker_spawn(&caller(), &first.launch_id, WorkerSpawnAction::Renew, &[])
            .await
            .is_err());
    }

    #[tokio::test]
    async fn worker_busy_reuse_and_primary_protection_are_preserved() {
        let store = CollaborationStore::in_memory(CollaborationOptions::default());
        let mut peer = caller();
        peer.agent_kind = AgentKind::Codex;
        peer.agent_session_id = "busy-worker".into();
        peer.pane = "%2".into();
        peer.roles = vec!["reviewer".into()];
        peer.state = AgentState::Working;
        peer.launch_purpose = LaunchPurpose::Worker;
        assert!(
            matches!(store.acquire_worker_spawn(&caller(), origin(), spec(None), &[peer.clone()], &[]).await.unwrap(), WorkerSpawnAcquisition::Reuse { peer:p } if p.agent_session_id == "busy-worker")
        );
        peer.launch_purpose = LaunchPurpose::Primary;
        assert!(matches!(
            store
                .acquire_worker_spawn(&caller(), origin(), spec(None), &[peer], &[])
                .await
                .unwrap(),
            WorkerSpawnAcquisition::LaunchToken { .. }
        ));
    }

    #[tokio::test]
    async fn only_the_owner_in_the_same_room_can_begin_or_renew() {
        let store = CollaborationStore::in_memory(CollaborationOptions::default());
        let first = ticket(acquire(&store, None).await);
        let mut stranger = caller();
        stranger.agent_session_id = "stranger".into();
        assert!(store
            .update_worker_spawn(&stranger, &first.launch_id, WorkerSpawnAction::Begin, &[])
            .await
            .is_err());
        let mut moved = caller();
        moved.room.window_id = "@2".into();
        assert!(store
            .update_worker_spawn(&moved, &first.launch_id, WorkerSpawnAction::Renew, &[])
            .await
            .is_err());
    }

    #[cfg(target_os = "linux")]
    struct Child(std::process::Child);
    #[cfg(target_os = "linux")]
    impl Drop for Child {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    #[cfg(target_os = "linux")]
    fn worker_pane(id: &str) -> (Child, PaneInfo) {
        let child = Child(
            std::process::Command::new("bash")
                .args(["-c", "exec -a 'codex --no-daemon' sleep 60"])
                .spawn()
                .unwrap(),
        );
        let pane = serde_json::from_value(serde_json::json!({
            "pane_id":"%2", "session":"main", "window_id":"@1", "window_index":"0", "pane_index":"1",
            "tty":"", "current_command":"codex", "title":"", "pane_pid":child.0.id(), "socket":"default",
            "agent_program":"codex", "agent_role":"reviewer", "worker_launch_id":id
        })).unwrap();
        // Some tests inspect an uncommitted launch directly, without the
        // registration path's own startup wait. Synchronize the fixture's exec.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
        while ProcessFence::observe(&pane, AgentKind::Codex).is_none() {
            assert!(
                std::time::Instant::now() < deadline,
                "worker fixture did not exec"
            );
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        (child, pane)
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn a_saved_request_binds_after_restart_only_with_the_committed_grant() {
        use crate::collaboration::{CollaborationQuery, MailboxScope, NewRequest, RequestMailbox};
        let dir = tempfile::tempdir().unwrap();
        let options = CollaborationOptions {
            path: Some(dir.path().join("launch.sqlite3")),
            ..Default::default()
        };
        let store = CollaborationStore::load(options.clone()).await.unwrap();
        let owner = caller();
        let first = ticket(acquire(&store, None).await);
        let virtual_recipient = store
            .reserved_worker_recipient(&owner, &first.launch_id)
            .await
            .unwrap();
        let input = NewRequest {
            body: "saved before physical start".into(),
            dispatch_id: Some(uuid::Uuid::new_v4().to_string()),
            ..Default::default()
        };
        let saved = store
            .create(owner.clone(), virtual_recipient.clone(), input.clone())
            .await
            .unwrap();
        store
            .update_worker_spawn(&owner, &first.launch_id, WorkerSpawnAction::Begin, &[])
            .await
            .unwrap();
        let (_child, pane) = worker_pane(&first.launch_id);
        let panes = [pane.clone()];
        let mut replacement = pane_participant(&pane, pane.socket.clone(), None);
        replacement.agent_session_id = "other-worker".into();
        replacement.verified_launch_id = Some(first.launch_id.clone());
        assert!(store.claim_by_id(&replacement, &saved.id).await.is_err());
        assert!(store
            .query_for(
                &replacement,
                RequestMailbox::Incoming,
                MailboxScope::Caller,
                &CollaborationQuery::default()
            )
            .await
            .unwrap()
            .requests
            .is_empty());
        store.enrich_launch_purposes(&mut Vec::new(), &panes).await;
        assert!(store
            .peek_for(&owner, &saved.id)
            .await
            .unwrap()
            .to
            .pane
            .is_empty());
        store
            .update_worker_spawn(
                &owner,
                &first.launch_id,
                WorkerSpawnAction::Observe {
                    pane: pane.pane_id.clone(),
                    socket: pane.socket.clone(),
                },
                &panes,
            )
            .await
            .unwrap();
        drop(store);

        let store = CollaborationStore::load(options).await.unwrap();
        store.enrich_launch_purposes(&mut Vec::new(), &panes).await;
        let bound = store.peek_for(&owner, &saved.id).await.unwrap();
        assert_eq!(bound.to.pane, pane.pane_id);
        assert_eq!(bound.to.verified_launch_id, Some(first.launch_id));
        let replay = store.create(owner, virtual_recipient, input).await.unwrap();
        assert_eq!(replay.id, saved.id);
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn worker_exit_before_delivery_reports_closure_and_never_resends() {
        use crate::collaboration::{NewRequest, RequestStatus};
        let store = CollaborationStore::in_memory(CollaborationOptions::default());
        let owner = caller();
        let launch = ticket(acquire(&store, None).await);
        let target = store
            .reserved_worker_recipient(&owner, &launch.launch_id)
            .await
            .unwrap();
        let input = NewRequest {
            body: "saved before the worker exits".into(),
            dispatch_id: Some(uuid::Uuid::new_v4().to_string()),
            ..Default::default()
        };
        let saved = store
            .create(owner.clone(), target.clone(), input.clone())
            .await
            .unwrap();
        store
            .update_worker_spawn(&owner, &launch.launch_id, WorkerSpawnAction::Begin, &[])
            .await
            .unwrap();
        let (child, pane) = worker_pane(&launch.launch_id);
        let panes = [pane.clone()];
        store
            .update_worker_spawn(
                &owner,
                &launch.launch_id,
                WorkerSpawnAction::Observe {
                    pane: pane.pane_id.clone(),
                    socket: pane.socket.clone(),
                },
                &panes,
            )
            .await
            .unwrap();
        drop(child);
        store.reconcile_saved_worker_requests().await.unwrap();

        let closed = store.peek_for(&owner, &saved.id).await.unwrap();
        assert_eq!(closed.status, RequestStatus::Expired);
        assert!(closed.notified_at.is_none() && closed.claimed_at.is_none());
        let closure = closed.worker_launch_closure().expect("launch closure");
        assert_eq!(closure.reason, WorkerLaunchCloseReason::ProcessExited);
        assert_eq!(closure.launch_id, launch.launch_id);
        assert!(!closure.delivered && !closure.resubmitted);
        assert!(closure.next_action.contains("process_exited"));
        assert!(closure.next_action.contains("new dispatch_id"));
        let view = store
            .worker_spawn_records()
            .await
            .into_iter()
            .find(|r| r.launch_id == launch.launch_id)
            .unwrap();
        assert_eq!(view.phase, WorkerSpawnPhase::Failed);
        assert_eq!(
            WorkerLaunchClosure::from_view(&view, &saved.id).reason,
            WorkerLaunchCloseReason::ProcessExited
        );
        // A retry with the same dispatch id returns the closed request: no
        // duplicate is created and nothing is resubmitted.
        let replay = store.create(owner.clone(), target, input).await.unwrap();
        assert_eq!(replay.id, saved.id);
        assert_eq!(replay.status, RequestStatus::Expired);
        // Repeated reconciliation leaves exactly one closure update.
        store.reconcile_saved_worker_requests().await.unwrap();
        let again = store.peek_for(&owner, &saved.id).await.unwrap();
        assert_eq!(again.updates.len(), closed.updates.len());
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn stamped_pane_without_grant_never_mints_permission_during_recovery() {
        let store = CollaborationStore::in_memory(CollaborationOptions::default());
        let first = ticket(acquire(&store, None).await);
        store
            .update_worker_spawn(&caller(), &first.launch_id, WorkerSpawnAction::Begin, &[])
            .await
            .unwrap();
        let (_child, pane) = worker_pane(&first.launch_id);
        let result = store
            .acquire_worker_spawn(&caller(), origin(), spec(None), &[], &[pane])
            .await
            .unwrap();
        assert!(matches!(
            result,
            WorkerSpawnAcquisition::Pending {
                phase: WorkerSpawnPhase::Uncertain,
                peer: None,
                ..
            }
        ));
        assert!(store.worker_launch_fence(&first.launch_id).await.is_none());
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn observed_pane_bootstraps_before_hook_but_never_promotes_paneless_or_new_sessions() {
        let store = CollaborationStore::in_memory(CollaborationOptions::default());
        let first = ticket(acquire(&store, None).await);
        store
            .update_worker_spawn(&caller(), &first.launch_id, WorkerSpawnAction::Begin, &[])
            .await
            .unwrap();
        let (_child, pane) = worker_pane(&first.launch_id);
        let panes = [pane.clone()];
        store
            .update_worker_spawn(
                &caller(),
                &first.launch_id,
                WorkerSpawnAction::Observe {
                    pane: pane.pane_id.clone(),
                    socket: pane.socket.clone(),
                },
                &panes,
            )
            .await
            .unwrap();
        expire(&store).await;
        let pending = store
            .acquire_worker_spawn(&caller(), origin(), spec(Some("reviewer")), &[], &panes)
            .await
            .unwrap();
        assert!(
            matches!(pending, WorkerSpawnAcquisition::Pending { peer:Some(p), phase:WorkerSpawnPhase::PaneObserved, .. } if is_pending_session(&p.agent_session_id) && p.launch_purpose == LaunchPurpose::Worker)
        );
        let mut misattributed = caller();
        misattributed.pane = "%2".into();
        misattributed.agent_kind = AgentKind::Codex;
        misattributed.agent_session_id = "paneless-human".into();
        let mut peers = vec![misattributed];
        store.enrich_launch_purposes(&mut peers, &panes).await;
        assert_eq!(peers[0].launch_purpose, LaunchPurpose::Primary);
        assert!(matches!(
            store
                .acquire_worker_spawn(&caller(), origin(), spec(None), &peers, &panes)
                .await
                .unwrap(),
            WorkerSpawnAcquisition::Pending { peer: None, .. }
        ));
        let mut hook = crate::event::AgentId {
            kind: AgentKind::Codex,
            session_id: "actual-worker".into(),
            surface: None,
            pane: Some("%2".into()),
            tmux_socket: Some("default".into()),
            cwd: None,
        };
        store.observe_worker_hook(&hook).await.unwrap();
        assert!(matches!(
            store
                .acquire_worker_spawn(&caller(), origin(), spec(None), &[], &panes)
                .await
                .unwrap(),
            WorkerSpawnAcquisition::Pending { peer: None, .. }
        ));
        peers[0].agent_session_id = "actual-worker".into();
        store.enrich_launch_purposes(&mut peers, &panes).await;
        assert_eq!(peers[0].launch_purpose, LaunchPurpose::Worker);
        assert!(matches!(
            store
                .acquire_worker_spawn(&caller(), origin(), spec(None), &peers, &panes)
                .await
                .unwrap(),
            WorkerSpawnAcquisition::Reuse { .. }
        ));
        hook.session_id = "new-conversation".into();
        store.observe_worker_hook(&hook).await.unwrap();
        peers[0].agent_session_id = hook.session_id;
        store.enrich_launch_purposes(&mut peers, &panes).await;
        assert_eq!(peers[0].launch_purpose, LaunchPurpose::Primary);
        assert!(matches!(
            store
                .acquire_worker_spawn(&caller(), origin(), spec(None), &peers, &panes)
                .await
                .unwrap(),
            WorkerSpawnAcquisition::Pending { peer: None, .. }
        ));
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn grant_commit_crash_reconciles_and_dead_fence_allows_replacement() {
        let dir = tempfile::tempdir().unwrap();
        let opts = CollaborationOptions {
            path: Some(dir.path().join("recovery.sqlite3")),
            ..Default::default()
        };
        let store = CollaborationStore::load(opts.clone()).await.unwrap();
        let first = ticket(acquire(&store, None).await);
        store
            .update_worker_spawn(&caller(), &first.launch_id, WorkerSpawnAction::Begin, &[])
            .await
            .unwrap();
        let (mut child, pane) = worker_pane(&first.launch_id);
        store
            .register_worker_launch(first.launch_id.clone(), pane.clone(), AgentKind::Codex)
            .await
            .unwrap();
        // Grant committed, but the launch record's PaneObserved write did not.
        drop(store);
        let store = CollaborationStore::load(opts).await.unwrap();
        assert!(matches!(
            store
                .acquire_worker_spawn(
                    &caller(),
                    origin(),
                    spec(None),
                    &[],
                    std::slice::from_ref(&pane)
                )
                .await
                .unwrap(),
            WorkerSpawnAcquisition::Pending { peer: Some(_), .. }
        ));
        child.0.kill().unwrap();
        child.0.wait().unwrap();
        assert!(
            matches!(store.acquire_worker_spawn(&caller(), origin(), spec(None), &[], &[pane]).await.unwrap(), WorkerSpawnAcquisition::LaunchToken { ticket } if ticket.launch_id != first.launch_id)
        );
    }
    #[tokio::test]
    async fn pre_begin_failure_closes_capacity_and_fences_late_begin() {
        let store = CollaborationStore::in_memory(CollaborationOptions::default());
        let first = ticket(acquire(&store, None).await);
        store
            .update_worker_spawn(
                &caller(),
                &first.launch_id,
                WorkerSpawnAction::Uncertain {
                    detail: "unsupported host / invalid account / prepare_launch failed".into(),
                },
                &[],
            )
            .await
            .unwrap();
        assert_eq!(
            store.worker_spawn_records().await[0].phase,
            WorkerSpawnPhase::Failed
        );
        assert!(store
            .update_worker_spawn(&caller(), &first.launch_id, WorkerSpawnAction::Begin, &[])
            .await
            .is_err());
        assert!(
            matches!(acquire(&store, None).await, WorkerSpawnAcquisition::LaunchToken { ticket } if ticket.launch_id != first.launch_id)
        );
    }

    #[tokio::test]
    async fn rejected_mux_create_closes_capacity_even_after_begin() {
        for lease_expired in [false, true] {
            let store = CollaborationStore::in_memory(CollaborationOptions::default());
            let first = ticket(acquire(&store, None).await);
            store
                .update_worker_spawn(&caller(), &first.launch_id, WorkerSpawnAction::Begin, &[])
                .await
                .unwrap();
            if lease_expired {
                expire(&store).await;
                let _ = acquire(&store, None).await;
                assert_eq!(
                    store.worker_spawn_records().await[0].phase,
                    WorkerSpawnPhase::Uncertain
                );
            }
            store
                .update_worker_spawn(
                    &caller(),
                    &first.launch_id,
                    WorkerSpawnAction::CreateRejected {
                        detail: "target pane vanished; command returned 1 without pane id".into(),
                    },
                    &[],
                )
                .await
                .unwrap();
            // The MCP's generic error report must not reopen a known failure.
            store
                .update_worker_spawn(
                    &caller(),
                    &first.launch_id,
                    WorkerSpawnAction::Uncertain {
                        detail: "spawn_peer returned an error".into(),
                    },
                    &[],
                )
                .await
                .unwrap();
            assert_eq!(
                store.worker_spawn_records().await[0].phase,
                WorkerSpawnPhase::Failed
            );
            assert!(matches!(
                acquire(&store, None).await,
                WorkerSpawnAcquisition::LaunchToken { .. }
            ));
        }
    }

    #[cfg(target_os = "linux")]
    async fn observed_worker() -> (
        std::sync::Arc<CollaborationStore>,
        WorkerSpawnTicket,
        Child,
        PaneInfo,
    ) {
        let store = CollaborationStore::in_memory(CollaborationOptions::default());
        let first = ticket(acquire(&store, None).await);
        store
            .update_worker_spawn(&caller(), &first.launch_id, WorkerSpawnAction::Begin, &[])
            .await
            .unwrap();
        let (child, pane) = worker_pane(&first.launch_id);
        store
            .update_worker_spawn(
                &caller(),
                &first.launch_id,
                WorkerSpawnAction::Observe {
                    pane: pane.pane_id.clone(),
                    socket: pane.socket.clone(),
                },
                std::slice::from_ref(&pane),
            )
            .await
            .unwrap();
        (store, first, child, pane)
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn an_unreaped_zombie_worker_releases_launch_capacity() {
        let (store, first, mut child, pane) = observed_worker().await;
        let panes = [pane];
        assert!(matches!(
            store
                .acquire_worker_spawn(&caller(), origin(), spec(None), &[], &panes)
                .await
                .unwrap(),
            WorkerSpawnAcquisition::Pending { .. }
        ));
        child.0.kill().unwrap();
        super::super::purpose::wait_for_zombie(child.0.id());
        // Nothing reaps the child until its guard drops.
        assert!(
            matches!(store.acquire_worker_spawn(&caller(), origin(), spec(None), &[], &panes).await.unwrap(), WorkerSpawnAcquisition::LaunchToken { ticket } if ticket.launch_id != first.launch_id)
        );
        assert!(store
            .worker_spawn_records()
            .await
            .iter()
            .any(|r| r.launch_id == first.launch_id
                && r.phase == WorkerSpawnPhase::Failed
                && r.detail.as_deref() == Some("observed worker process exited")));
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn positively_moved_live_worker_releases_original_capacity() {
        for change_room in [true, false] {
            let (store, first, _child, mut pane) = observed_worker().await;
            if change_room {
                pane.window_id = "@2".into();
            } else {
                pane.pane_id = "%9".into();
            }
            // Process fence stays identical: the worker moved, it did not die.
            assert!(
                matches!(store.acquire_worker_spawn(&caller(), origin(), spec(None), &[], &[pane]).await.unwrap(), WorkerSpawnAcquisition::LaunchToken { ticket } if ticket.launch_id != first.launch_id)
            );
            assert!(store
                .worker_spawn_records()
                .await
                .iter()
                .any(|r| r.launch_id == first.launch_id
                    && r.phase == WorkerSpawnPhase::Failed
                    && r.detail.as_ref().is_some_and(|d| d.contains("moved"))));
        }
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn uncertain_release_checks_ownership_and_live_process_then_allows_recovery() {
        let (store, first, mut child, pane) = observed_worker().await;
        // An incomplete inventory makes this Uncertain, not dead.
        assert!(matches!(
            acquire(&store, None).await,
            WorkerSpawnAcquisition::Pending {
                phase: WorkerSpawnPhase::Uncertain,
                ..
            }
        ));
        let action = || WorkerSpawnAction::Release {
            reason: "inspected the launch and stopped its launcher".into(),
        };
        assert!(
            store
                .update_worker_spawn(
                    &caller(),
                    &first.launch_id,
                    action(),
                    std::slice::from_ref(&pane)
                )
                .await
                .is_err(),
            "a matching live fence must block release"
        );
        assert!(
            store
                .update_worker_spawn(&caller(), &first.launch_id, action(), &[])
                .await
                .is_err(),
            "missing inventory is not proof of death"
        );
        let mut stranger = caller();
        stranger.agent_session_id = "stranger".into();
        assert!(store
            .update_worker_spawn(&stranger, &first.launch_id, action(), &[])
            .await
            .is_err());
        child.0.kill().unwrap();
        child.0.wait().unwrap();
        store
            .update_worker_spawn(&caller(), &first.launch_id, action(), &[pane])
            .await
            .unwrap();
        assert!(matches!(
            acquire(&store, None).await,
            WorkerSpawnAcquisition::LaunchToken { .. }
        ));
        assert!(store
            .update_worker_spawn(&caller(), &first.launch_id, WorkerSpawnAction::Begin, &[])
            .await
            .is_err());
    }

    #[tokio::test]
    async fn operator_can_release_unknown_effects_but_not_an_active_launch() {
        let store = CollaborationStore::in_memory(CollaborationOptions::default());
        let first = ticket(acquire(&store, None).await);
        store
            .update_worker_spawn(&caller(), &first.launch_id, WorkerSpawnAction::Begin, &[])
            .await
            .unwrap();
        let console = Participant::console(caller().room);
        assert!(store
            .release_worker_spawn(
                &console,
                &first.launch_id,
                "confirmed old launcher stopped",
                &[]
            )
            .await
            .is_err());
        expire(&store).await;
        let _ = acquire(&store, None).await;
        assert!(store
            .release_worker_spawn(&console, &first.launch_id, " ", &[])
            .await
            .is_err());
        store
            .release_worker_spawn(
                &console,
                &first.launch_id,
                "confirmed old launcher stopped; no worker process exists",
                &[],
            )
            .await
            .unwrap();
        assert_eq!(
            store.worker_spawn_records().await[0].phase,
            WorkerSpawnPhase::Failed
        );
        assert!(matches!(
            acquire(&store, None).await,
            WorkerSpawnAcquisition::LaunchToken { .. }
        ));
    }

    #[tokio::test]
    async fn old_closed_records_are_pruned_but_unknown_effects_survive_restart() {
        let dir = tempfile::tempdir().unwrap();
        let opts = CollaborationOptions {
            path: Some(dir.path().join("retention.sqlite3")),
            ..Default::default()
        };
        let store = CollaborationStore::load(opts.clone()).await.unwrap();
        let old = ticket(acquire(&store, None).await);
        store
            .update_worker_spawn(
                &caller(),
                &old.launch_id,
                WorkerSpawnAction::Uncertain {
                    detail: "failed before Begin".into(),
                },
                &[],
            )
            .await
            .unwrap();
        {
            let mut records = store.worker_spawns.lock().await;
            records[0].closed_at =
                Some(OffsetDateTime::now_utc() - time::Duration::days(CLOSED_RETENTION_DAYS + 1));
            store.persist_spawn(&records[0]).unwrap();
        }
        let pending = ticket(acquire(&store, None).await);
        assert!(store
            .worker_spawn_records()
            .await
            .iter()
            .all(|r| r.launch_id != old.launch_id));
        store
            .update_worker_spawn(&caller(), &pending.launch_id, WorkerSpawnAction::Begin, &[])
            .await
            .unwrap();
        {
            let mut records = store.worker_spawns.lock().await;
            records[0].phase = WorkerSpawnPhase::Uncertain;
            records[0].lease_until = OffsetDateTime::now_utc() - time::Duration::days(365);
            store.persist_spawn(&records[0]).unwrap();
        }
        {
            // Also exercise load-time retention, independent of acquire's
            // in-memory cleanup. Unknown effects remain alongside this tombstone.
            let mut closed = store.worker_spawns.lock().await[0].clone();
            closed.launch_id = uuid::Uuid::new_v4().to_string();
            closed.close("historical failure".into());
            closed.closed_at =
                Some(OffsetDateTime::now_utc() - time::Duration::days(CLOSED_RETENTION_DAYS + 1));
            store.persist_spawn(&closed).unwrap();
        }
        drop(store);
        let store = CollaborationStore::load(opts).await.unwrap();
        assert_eq!(store.worker_spawn_records().await.len(), 1);
        assert!(
            matches!(acquire(&store, None).await, WorkerSpawnAcquisition::Pending { launch_id, .. } if launch_id == pending.launch_id)
        );
        assert!(store
            .update_worker_spawn(&caller(), &old.launch_id, WorkerSpawnAction::Begin, &[])
            .await
            .is_err());
    }
    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn release_cannot_ignore_a_stamped_live_process_without_a_committed_grant() {
        let store = CollaborationStore::in_memory(CollaborationOptions::default());
        let first = ticket(acquire(&store, None).await);
        store
            .update_worker_spawn(&caller(), &first.launch_id, WorkerSpawnAction::Begin, &[])
            .await
            .unwrap();
        let (mut child, pane) = worker_pane(&first.launch_id);
        store
            .update_worker_spawn(
                &caller(),
                &first.launch_id,
                WorkerSpawnAction::Uncertain {
                    detail: "crashed after stamp".into(),
                },
                &[],
            )
            .await
            .unwrap();
        assert!(store
            .release_worker_spawn(
                &caller(),
                &first.launch_id,
                "investigated",
                std::slice::from_ref(&pane)
            )
            .await
            .is_err());
        assert!(
            store.worker_launch_fence(&first.launch_id).await.is_none(),
            "release must not mint a grant to inspect a stamp"
        );
        child.0.kill().unwrap();
        child.0.wait().unwrap();
        store
            .release_worker_spawn(
                &caller(),
                &first.launch_id,
                "stamped process was stopped",
                &[pane],
            )
            .await
            .unwrap();
        assert!(matches!(
            acquire(&store, None).await,
            WorkerSpawnAcquisition::LaunchToken { .. }
        ));
    }
    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn committed_grant_with_missing_record_endpoint_can_still_follow_a_move() {
        let (store, first, _child, mut pane) = observed_worker().await;
        {
            // Crash after the grant write but before the launch record write.
            let mut records = store.worker_spawns.lock().await;
            records[0].fence = None;
            records[0].pane = None;
            records[0].socket = None;
            records[0].phase = WorkerSpawnPhase::Launching;
        }
        pane.window_id = "@moved".into();
        assert!(
            matches!(store.acquire_worker_spawn(&caller(), origin(), spec(None), &[], &[pane]).await.unwrap(), WorkerSpawnAcquisition::LaunchToken { ticket } if ticket.launch_id != first.launch_id)
        );
    }
}
