//! Explicit session purposes and single-use, process-fenced worker launches.
use super::{
    is_pending_session, pane_participant, pane_room, unique_pane, CollaborationError,
    CollaborationStore, Participant, RoomId,
};
use crate::{event::AgentKind, tmux::PaneInfo};
use rusqlite::{params, Connection};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;

pub const HUMAN_PRIORITY_CAPABILITY: &str = "collaboration_human_priority_v1";

/// `hello` capability: the operator may set the purpose of exact live agent
/// sessions it names, from a terminal that is not itself an agent pane.
pub const PURPOSE_PROMOTE_CAPABILITY: &str = "collaboration_purpose_promote_v1";

/// `hello` capability: the daemon keeps a pipeline agent's `purpose` when a
/// Run is registered. An older daemon drops the field and hands back primary
/// claims, so a client must not register worker agents without it.
pub const PIPELINE_PURPOSE_CAPABILITY: &str = "pipeline_purpose_v1";

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum LaunchPurpose {
    #[default]
    Primary,
    Worker,
}

impl std::str::FromStr for LaunchPurpose {
    type Err = String;
    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value {
            "primary" => Ok(Self::Primary),
            "worker" => Ok(Self::Worker),
            _ => Err("purpose must be primary or worker".into()),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ProcessFence {
    pub pid: u32,
    pub birth: String,
}

impl ProcessFence {
    /// Check that this exact provider process still occupies the pane.
    #[must_use]
    pub fn matches_worker_pane(&self, pane: &PaneInfo, kind: AgentKind) -> bool {
        Self::observe(pane, kind).as_ref() == Some(self)
    }

    /// A launch-scoped process identity, including macOS and Windows births.
    pub fn capture(pid: u32) -> Option<Self> {
        Some(Self {
            pid,
            birth: process_birth(pid)?,
        })
    }

    /// Unknown liveness is not permission to type into a reused pane.
    pub fn is_current(&self) -> bool {
        self.exited_status() == Some(false)
    }

    /// `None` when the process could not be observed: neither live nor exited.
    pub(crate) fn exited_status(&self) -> Option<bool> {
        match observe_process(self.pid) {
            Some(process) => Some(process.exited || process.birth != self.birth),
            None => self.pid_is_gone().then_some(true),
        }
    }

    /// Only positive evidence counts: a reaped or reused pid, or a zombie
    /// with no thread left to run.
    pub(crate) fn definitely_exited(&self) -> bool {
        self.exited_status() == Some(true)
    }

    /// Missing birth data alone can mean an observation failure, not exit.
    fn pid_is_gone(&self) -> bool {
        #[cfg(target_os = "linux")]
        {
            matches!(
                std::path::Path::new(&format!("/proc/{}", self.pid)).try_exists(),
                Ok(false)
            )
        }
        #[cfg(all(unix, not(target_os = "linux")))]
        {
            pid_gone(self.pid)
        }
        #[cfg(windows)]
        {
            !crate::process_snapshot::pid_exists(self.pid)
        }
        #[cfg(not(any(unix, windows)))]
        {
            false
        }
    }

    pub(crate) fn observe(pane: &PaneInfo, kind: AgentKind) -> Option<Self> {
        let probe = FenceProbe::read();
        let pid = probe.agent_pid(pane, kind)?;
        Some(Self {
            pid,
            birth: process_birth(pid)?,
        })
    }

    /// Whether each `(pane, kind, fence)` still holds, from one process-table
    /// read and one birth query for the whole batch.
    ///
    /// Every participant discovery verifies the fence of every live worker.
    /// On macOS each [`Self::observe`] used to cost up to three full `ps -axo`
    /// reads plus a `ps -p`, so a dozen workers made every collaboration
    /// request (and every `tend watch` open) wait about a second.
    pub(crate) fn verify_many(checks: &[(&PaneInfo, AgentKind, &Self)]) -> Vec<bool> {
        if checks.is_empty() {
            return Vec::new();
        }
        let probe = FenceProbe::read();
        // The pid comparison is free; only a fence whose pid still runs the
        // agent in its pane needs its birth read.
        let observed: Vec<bool> = checks
            .iter()
            .map(|(pane, kind, fence)| probe.agent_pid(pane, *kind) == Some(fence.pid))
            .collect();
        let pids: Vec<u32> = checks
            .iter()
            .zip(&observed)
            .filter(|(_, observed)| **observed)
            .map(|((_, _, fence), _)| fence.pid)
            .collect();
        let births = process_births(&pids);
        checks
            .iter()
            .zip(observed)
            .map(|((_, _, fence), observed)| {
                observed && births.get(&fence.pid) == Some(&fence.birth)
            })
            .collect()
    }
}

/// One snapshot of the process table, shared by every fence check of a
/// request. Linux reads `/proc` per process, which is already cheap.
struct FenceProbe {
    #[cfg(not(target_os = "linux"))]
    table: crate::process_snapshot::ProcessTable,
}

impl FenceProbe {
    fn read() -> Self {
        Self {
            #[cfg(not(target_os = "linux"))]
            table: crate::process_snapshot::read_current_process_table(),
        }
    }

    /// The pid of the `kind` agent occupying `pane`, if one does.
    fn agent_pid(&self, pane: &PaneInfo, kind: AgentKind) -> Option<u32> {
        let root = self.process(pane.pane_pid);
        let pid = if root
            .as_ref()
            .is_some_and(|root| crate::pane_process::is_agent_process(root, kind))
        {
            pane.pane_pid
        } else {
            let processes = self.descendants(pane.pane_pid);
            crate::pane_process::find_agent(&processes, pane.pane_pid, kind)?.pid
        };
        if kind == AgentKind::Codex
            && !self
                .process(pid)?
                .cmdline
                .split_whitespace()
                .any(|arg| arg == "--no-daemon")
        {
            return None;
        }
        Some(pid)
    }

    #[cfg(target_os = "linux")]
    #[allow(clippy::unused_self)] // the table-backed variant needs it
    fn process(&self, pid: u32) -> Option<crate::process_snapshot::ProcessInfo> {
        crate::process_tree::read_proc(pid, 0)
    }

    #[cfg(not(target_os = "linux"))]
    fn process(&self, pid: u32) -> Option<crate::process_snapshot::ProcessInfo> {
        self.table.get(pid).cloned()
    }

    #[cfg(target_os = "linux")]
    #[allow(clippy::unused_self)] // the table-backed variant needs it
    fn descendants(&self, root: u32) -> Vec<crate::process_snapshot::ProcessInfo> {
        crate::process_tree::read_descendants(root)
    }

    #[cfg(not(target_os = "linux"))]
    fn descendants(&self, root: u32) -> Vec<crate::process_snapshot::ProcessInfo> {
        crate::process_tree::descendants_in(&self.table, root)
    }
}

/// [`process_birth`] of many pids. macOS/BSD answer them with one `ps`
/// instead of one spawn per pid; a pid that batch does not answer is asked
/// alone, so a failed batch only costs the per-pid queries it replaced.
fn process_births(pids: &[u32]) -> std::collections::HashMap<u32, String> {
    let mut births = std::collections::HashMap::new();
    // Not `-p a,b,c`: macOS `ps` takes ~300 ms for any multi-pid list, while
    // the whole table's start times come back in ~20 ms.
    #[cfg(all(unix, not(target_os = "linux")))]
    if pids.len() > 1 {
        if let Ok(output) = std::process::Command::new("ps")
            .args(["-axo", "pid=,lstart="])
            .stdin(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .output()
        {
            births = parse_births(&String::from_utf8_lossy(&output.stdout));
            births.retain(|pid, _| pids.contains(pid));
        }
    }
    for pid in pids {
        if !births.contains_key(pid) {
            if let Some(birth) = process_birth(*pid) {
                births.insert(*pid, birth);
            }
        }
    }
    births
}

/// `ps -o pid=,lstart=` lines, keyed by pid, each birth trimmed exactly as
/// [`process_birth`] trims its single-pid answer.
#[cfg_attr(not(all(unix, not(target_os = "linux"))), allow(dead_code))]
fn parse_births(stdout: &str) -> std::collections::HashMap<u32, String> {
    stdout
        .lines()
        .filter_map(|line| {
            let line = line.trim_start();
            let (pid, birth) = line.split_once(char::is_whitespace)?;
            let birth = birth.trim();
            (!birth.is_empty()).then(|| Some((pid.parse().ok()?, birth.to_owned())))?
        })
        .collect()
}

#[cfg(all(unix, not(target_os = "linux")))]
use crate::pid_liveness::pid_gone;

struct ProcessObservation {
    birth: String,
    /// Proven to have no live thread although its pid still exists. Only
    /// Linux reports this; elsewhere it is always false.
    exited: bool,
}

fn process_birth(pid: u32) -> Option<String> {
    observe_process(pid).map(|process| process.birth)
}

/// Start ticks and proven exit from one `/proc/<pid>/stat` read, so both
/// describe the same process even if the pid is reused.
///
/// An unreaped process keeps its pid and start time. State alone does not
/// prove exit: a leader is also `Z` while its other threads still run, and an
/// `exec` from another thread briefly shows the old leader with 0 threads.
#[cfg(target_os = "linux")]
fn parse_proc_stat(stat: &str) -> Option<(&str, bool)> {
    // The command name may itself contain spaces and parentheses.
    let mut fields = stat.rsplit_once(')')?.1.split_whitespace();
    let state = fields.next()?;
    let threads: u64 = fields.nth(16)?.parse().ok()?;
    let ticks = fields.nth(1)?;
    Some((ticks, matches!(state, "Z" | "X") && threads == 1))
}

fn observe_process(pid: u32) -> Option<ProcessObservation> {
    if pid == 0 {
        return None;
    }
    #[cfg(target_os = "linux")]
    {
        let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
        let (ticks, exited) = parse_proc_stat(&stat)?;
        let boot = std::fs::read_to_string("/proc/sys/kernel/random/boot_id").ok()?;
        Some(ProcessObservation {
            birth: format!("{}:{ticks}", boot.trim()),
            exited,
        })
    }
    #[cfg(all(unix, not(target_os = "linux")))]
    {
        let output = std::process::Command::new("ps")
            .args(["-p", &pid.to_string(), "-o", "lstart="])
            .output()
            .ok()?;
        let birth = String::from_utf8(output.stdout).ok()?;
        (output.status.success() && !birth.trim().is_empty()).then(|| ProcessObservation {
            birth: birth.trim().to_owned(),
            exited: false,
        })
    }
    #[cfg(windows)]
    {
        crate::process_snapshot::start_time(pid).map(|value| ProcessObservation {
            birth: value.to_string(),
            exited: false,
        })
    }
    #[cfg(not(any(unix, windows)))]
    {
        None
    }
}

/// Wait for a killed, deliberately unreaped child to become a zombie. Reads
/// the state directly so tests do not rely on the code they check.
#[cfg(all(test, target_os = "linux"))]
pub(super) fn wait_for_zombie(pid: u32) {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).unwrap();
        if stat.contains(") Z ") {
            return;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "child did not become a zombie: {stat}"
        );
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub(super) struct PurposeGrant {
    id: String,
    room: RoomId,
    pane: String,
    socket: Option<String>,
    kind: AgentKind,
    purpose: LaunchPurpose,
    fence: Option<ProcessFence>,
    consumed_by: Option<String>,
}

impl PurposeGrant {
    pub(super) fn confirms_worker(
        &self,
        id: &str,
        fence: &ProcessFence,
        room: &RoomId,
        kind: AgentKind,
        pane: &str,
        socket: Option<&str>,
    ) -> bool {
        self.id == id
            && self.fence.as_ref() == Some(fence)
            && &self.room == room
            && self.kind == kind
            && self.pane == pane
            && self.socket.as_deref() == socket
            && self.purpose == LaunchPurpose::Worker
            && self
                .consumed_by
                .as_deref()
                .is_some_and(|s| !s.is_empty() && !is_pending_session(s))
    }

    fn owns_session(&self, participant: &Participant) -> bool {
        self.consumed_by.as_deref() == Some(&participant.agent_session_id)
            && self.room.host == participant.room.host
            && self.socket == participant.socket
            && self.kind == participant.agent_kind
    }

    fn owns_launch(&self, launch_id: &str, participant: &Participant) -> bool {
        self.id == launch_id
            && self.purpose == LaunchPurpose::Worker
            && self.room == participant.room
            && self.pane == participant.pane
            && self.socket == participant.socket
            && self.kind == participant.agent_kind
            && match &self.consumed_by {
                Some(session) => session == &participant.agent_session_id,
                None => is_pending_session(&participant.agent_session_id),
            }
    }
}

pub(super) fn load_purposes(
    connection: &Connection,
) -> Result<Vec<PurposeGrant>, CollaborationError> {
    let mut statement =
        connection.prepare("SELECT payload FROM collaboration_purposes ORDER BY rowid")?;
    let rows = statement.query_map([], |row| row.get::<_, String>(0))?;
    rows.map(|row| Ok(serde_json::from_str(&row?)?)).collect()
}

fn verify_pending_grants(
    pending: Vec<PurposeGrant>,
    observed_panes: &[PaneInfo],
) -> (HashSet<String>, HashSet<String>) {
    let fence_pids: Vec<u32> = pending
        .iter()
        .filter_map(|grant| grant.fence.as_ref().map(|fence| fence.pid))
        .collect();
    let births = process_births(&fence_pids);
    let (pending, expired): (Vec<_>, Vec<_>) = pending.into_iter().partition(|grant| {
        grant
            .fence
            .as_ref()
            .is_some_and(|fence| births.get(&fence.pid) == Some(&fence.birth))
    });
    // A live fence makes `fence` present for every grant left in `pending`.
    let placed: Vec<_> = pending
        .iter()
        .filter_map(|grant| {
            let pane = unique_pane(&grant.pane, grant.socket.as_deref(), observed_panes)?;
            let fence = grant.fence.as_ref()?;
            (pane_room(&pane.pane_id, pane, pane.socket.clone()) == grant.room)
                .then_some((pane, grant.kind, fence, &grant.id))
        })
        .collect();
    let checks: Vec<_> = placed
        .iter()
        .map(|(pane, kind, fence, _)| (*pane, *kind, *fence))
        .collect();
    let verified = ProcessFence::verify_many(&checks)
        .into_iter()
        .zip(&placed)
        .filter(|(holds, _)| *holds)
        .map(|(_, (_, _, _, id))| (*id).clone())
        .collect::<HashSet<_>>();
    (
        verified,
        expired
            .into_iter()
            .map(|grant| grant.id)
            .collect::<HashSet<_>>(),
    )
}

impl CollaborationStore {
    pub async fn worker_observation_fence(
        &self,
        participant: &Participant,
    ) -> Option<ProcessFence> {
        let launch_id = participant.verified_launch_id.as_deref()?;
        self.purposes
            .read()
            .await
            .iter()
            .find(|grant| grant.owns_launch(launch_id, participant))
            .and_then(|grant| grant.fence.clone())
    }

    /// Recheck the known launch after the terminal input guard is acquired.
    /// The periodic routing snapshot may be older than the current process.
    pub async fn launch_address_is_current(
        &self,
        to: &Participant,
        recipient: &Participant,
        backend: Option<crate::SharedBackend>,
    ) -> bool {
        let Some(launch_id) = to
            .agent_session_id
            .strip_prefix(super::PENDING_LAUNCH_PREFIX)
        else {
            return true;
        };
        if !super::addresses(to, recipient) {
            return false;
        }
        let fence = self
            .purposes
            .read()
            .await
            .iter()
            .find(|grant| grant.owns_launch(launch_id, recipient))
            .and_then(|grant| grant.fence.clone());
        let (Some(fence), Some(backend)) = (fence, backend) else {
            return false;
        };
        let target = to.clone();
        let launch_id = launch_id.to_owned();
        tokio::task::spawn_blocking(move || {
            backend.resolve_pane(&target.pane).is_some_and(|pane| {
                pane.worker_launch_id.as_deref() == Some(launch_id.as_str())
                    && (!crate::worker_startup::has_startup_probe(target.agent_kind)
                        || pane.worker_input_readiness.as_deref() == Some("ready"))
                    && pane.socket == target.socket
                    && pane_room(&pane.pane_id, &pane, pane.socket.clone()) == target.room
                    && ProcessFence::observe(&pane, target.agent_kind).as_ref() == Some(&fence)
            })
        })
        .await
        .unwrap_or(false)
    }

    pub(crate) async fn effective_worker(&self, participant: &Participant) -> bool {
        self.purposes
            .read()
            .await
            .iter()
            .rev()
            .find(|g| g.owns_session(participant))
            .is_some_and(|g| g.purpose == LaunchPurpose::Worker)
    }
    /// An exact pending recipient may already have a worker launch grant
    /// before its first hook. Ordinary worker wake still rechecks the full
    /// pane and process binding in `enrich_launch_purposes`.
    pub(super) async fn has_live_pending_worker_grant(&self, recipient: &Participant) -> bool {
        if !is_pending_session(&recipient.agent_session_id) {
            return false;
        }
        let fences: Vec<_> = self
            .purposes
            .read()
            .await
            .iter()
            .filter(|grant| {
                grant.consumed_by.is_none()
                    && grant.purpose == LaunchPurpose::Worker
                    && recipient
                        .verified_launch_id
                        .as_ref()
                        .is_none_or(|id| id == &grant.id)
                    && grant.room == recipient.room
                    && grant.pane == recipient.pane
                    && grant.socket == recipient.socket
                    && grant.kind == recipient.agent_kind
            })
            .filter_map(|grant| grant.fence.clone())
            .collect();
        if fences.is_empty() {
            return false;
        }
        tokio::task::spawn_blocking(move || fences.iter().any(ProcessFence::is_current))
            .await
            .unwrap_or(false)
    }

    pub(super) async fn worker_launch_binding(&self, id: &str) -> Option<String> {
        self.purposes
            .read()
            .await
            .iter()
            .find(|g| g.id == id)
            .and_then(|g| g.consumed_by.clone())
    }

    pub(super) async fn worker_launch_fence(&self, id: &str) -> Option<ProcessFence> {
        self.purposes
            .read()
            .await
            .iter()
            .find(|g| g.id == id)
            .and_then(|g| g.fence.clone())
    }

    fn persist_purposes(
        &self,
        grants: &[PurposeGrant],
        previous: &[PurposeGrant],
    ) -> Result<(), CollaborationError> {
        let Some(database) = &self.database else {
            return Ok(());
        };
        database.with_connection(|connection| {
            let tx = connection.transaction()?;
            for old in previous
                .iter()
                .filter(|old| !grants.iter().any(|grant| grant.id == old.id))
            {
                tx.execute(
                    "DELETE FROM collaboration_purposes WHERE id = ?1",
                    [&old.id],
                )?;
            }
            for grant in grants.iter().filter(|grant| !previous.contains(grant)) {
                tx.execute(
                    "INSERT OR REPLACE INTO collaboration_purposes(id,payload) VALUES (?1,?2)",
                    params![grant.id, serde_json::to_string(grant)?],
                )?;
            }
            tx.commit()?;
            Ok(())
        })
    }

    /// Register an explicit worker launch, observing its actual CLI process.
    /// A retry with the same id is idempotent and cannot grant a second session.
    pub async fn register_worker_launch(
        &self,
        id: String,
        pane: PaneInfo,
        kind: AgentKind,
    ) -> Result<(), CollaborationError> {
        self.ensure_enabled()?;
        uuid::Uuid::parse_str(&id).map_err(|_| {
            CollaborationError::UnknownTarget("worker launch id must be a UUID".into())
        })?;
        let observed = pane.clone();
        let fence = tokio::task::spawn_blocking(move || {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
            loop {
                if let Some(fence) = ProcessFence::observe(&observed, kind) {
                    return Some(fence);
                }
                if std::time::Instant::now() >= deadline {
                    return None;
                }
                std::thread::sleep(std::time::Duration::from_millis(100));
            }
        })
        .await
        .ok()
        .flatten()
        .ok_or_else(|| {
            CollaborationError::UnknownTarget(
                "worker CLI process is not observable yet; no worker permission granted".into(),
            )
        })?;
        let _transaction = self.transaction_lock.lock().await;
        let mut grants = self.purposes.write().await;
        if let Some(existing) = grants.iter().find(|grant| grant.id == id) {
            return if existing.pane == pane.pane_id
                && existing.socket == pane.socket
                && existing.fence.as_ref() == Some(&fence)
                && existing.kind == kind
            {
                Ok(())
            } else {
                Err(CollaborationError::DispatchConflict(id))
            };
        }
        let previous = grants.clone();
        grants.push(PurposeGrant {
            id,
            room: pane_room(&pane.pane_id, &pane, pane.socket.clone()),
            pane: pane.pane_id,
            socket: pane.socket,
            kind,
            purpose: LaunchPurpose::Worker,
            fence: Some(fence),
            consumed_by: None,
        });
        if let Err(error) = self.persist_purposes(&grants, &previous) {
            *grants = previous;
            return Err(error);
        }
        drop(grants);
        self.publish_change();
        Ok(())
    }

    /// Sessions whose current purpose is worker: the latest consumed
    /// (process-fenced) grant for each session decides, as
    /// [`Self::enrich_launch_purposes`] reads it. Everything else is a
    /// protected primary.
    pub async fn worker_sessions(&self) -> HashSet<String> {
        let grants = self.purposes.read().await;
        let mut latest: std::collections::HashMap<&str, LaunchPurpose> =
            std::collections::HashMap::new();
        for grant in grants.iter() {
            if let Some(session) = grant.consumed_by.as_deref() {
                latest.insert(session, grant.purpose);
            }
        }
        latest
            .into_iter()
            .filter(|(_, purpose)| *purpose == LaunchPurpose::Worker)
            .map(|(session, _)| session.to_string())
            .collect()
    }

    /// Explicit self-session purpose changes never affect a later /new session.
    pub async fn set_purpose(
        &self,
        caller: &Participant,
        purpose: LaunchPurpose,
    ) -> Result<(), CollaborationError> {
        self.set_purposes(std::slice::from_ref(caller), purpose)
            .await
    }

    /// Set the purpose of each listed live agent session in one write. The
    /// caller decides who may do this: an agent for its own session, or the
    /// operator for exact sessions it named (see
    /// [`PURPOSE_PROMOTE_CAPABILITY`]).
    pub async fn set_purposes(
        &self,
        sessions: &[Participant],
        purpose: LaunchPurpose,
    ) -> Result<(), CollaborationError> {
        self.ensure_enabled()?;
        if sessions
            .iter()
            .any(|session| session.console || is_pending_session(&session.agent_session_id))
        {
            return Err(CollaborationError::ConsoleIdentity);
        }
        let mut panes = sessions.iter().map(|p| p.pane.clone()).collect::<Vec<_>>();
        panes.sort();
        panes.dedup();
        let mut action_guards = Vec::new();
        for pane in panes {
            action_guards.push(self.worker_action_guard(&pane).await);
        }
        let _transaction = self.transaction_lock.lock().await;
        let mut grants = self.purposes.write().await;
        let previous = grants.clone();
        for caller in sessions {
            grants.retain(|grant| {
                !(grant.owns_session(caller)
                    || grant.consumed_by.is_none()
                        && grant.pane == caller.pane
                        && grant.socket == caller.socket)
            });
            grants.push(PurposeGrant {
                id: uuid::Uuid::new_v4().to_string(),
                room: caller.room.clone(),
                pane: caller.pane.clone(),
                socket: caller.socket.clone(),
                kind: caller.agent_kind,
                purpose,
                fence: None,
                consumed_by: Some(caller.agent_session_id.clone()),
            });
        }
        if let Err(error) = self.persist_purposes(&grants, &previous) {
            *grants = previous;
            return Err(error);
        }
        drop(grants);
        self.publish_change();
        Ok(())
    }

    /// Only an isolated Codex CLI's raw pane-bearing hook can consume its
    /// launch grant. A paneless thread assigned by cwd elimination cannot.
    pub async fn observe_worker_hook(
        &self,
        id: &crate::event::AgentId,
    ) -> Result<(), CollaborationError> {
        let (Some(pane), Some(socket)) = (&id.pane, &id.tmux_socket) else {
            return Ok(());
        };
        if id.kind != AgentKind::Codex
            || id.session_id.is_empty()
            || is_pending_session(&id.session_id)
            || id
                .session_id
                .starts_with(crate::state::SYNTHETIC_SESSION_PREFIX)
        {
            return Ok(());
        }
        let candidates: Vec<_> = self
            .purposes
            .read()
            .await
            .iter()
            .filter(|grant| {
                grant.consumed_by.is_none()
                    && grant.kind == id.kind
                    && grant.pane == *pane
                    && grant.socket.as_deref().is_some_and(|endpoint| {
                        crate::backend::pane_endpoints_match(Some(pane), endpoint, socket)
                    })
            })
            .cloned()
            .collect();
        if candidates.is_empty() {
            return Ok(());
        }
        let valid = tokio::task::spawn_blocking(move || {
            candidates
                .into_iter()
                .filter(|grant| {
                    grant.fence.as_ref().is_some_and(|fence| {
                        process_birth(fence.pid).as_ref() == Some(&fence.birth)
                    })
                })
                .map(|grant| grant.id)
                .collect::<HashSet<_>>()
        })
        .await
        .unwrap_or_default();
        let _transaction = self.transaction_lock.lock().await;
        let mut grants = self.purposes.write().await;
        let previous = grants.clone();
        if let Some(grant) = grants
            .iter_mut()
            .find(|grant| grant.consumed_by.is_none() && valid.contains(&grant.id))
        {
            grant.consumed_by = Some(id.session_id.clone());
            if let Err(error) = self.persist_purposes(&grants, &previous) {
                *grants = previous;
                return Err(error);
            }
            drop(grants);
            self.publish_change();
        }
        Ok(())
    }

    // Only the Linux-only restart test asks.
    #[cfg(all(test, target_os = "linux"))]
    async fn has_pending_worker_launches(&self) -> bool {
        self.purposes
            .read()
            .await
            .iter()
            .any(|grant| grant.consumed_by.is_none())
    }

    pub async fn enrich_launch_purposes(
        &self,
        participants: &mut Vec<Participant>,
        panes: &[PaneInfo],
    ) {
        Box::pin(self.bind_launch_purposes(participants, panes)).await;
        self.enrich_worker_launch_ids(participants, panes).await;
        self.bind_reserved_worker_requests(participants).await;
    }

    async fn bind_launch_purposes(&self, participants: &mut Vec<Participant>, panes: &[PaneInfo]) {
        // Probe only unconsumed launch grants, outside the store transaction.
        let pending: Vec<_> = self
            .purposes
            .read()
            .await
            .iter()
            .filter(|grant| grant.consumed_by.is_none())
            .cloned()
            .collect();
        if pending.is_empty() {
            let grants = self.purposes.read().await;
            for participant in participants {
                participant.launch_purpose = grants
                    .iter()
                    .rev()
                    .find(|grant| grant.owns_session(participant))
                    .map_or(LaunchPurpose::Primary, |grant| grant.purpose);
            }
            return;
        }
        let observed_panes = panes.to_vec();
        let (verified, expired) =
            tokio::task::spawn_blocking(move || verify_pending_grants(pending, &observed_panes))
                .await
                .unwrap_or_default();
        let _transaction = self.transaction_lock.lock().await;
        let mut grants = self.purposes.write().await;
        let previous = grants.clone();
        grants.retain(|grant| !expired.contains(&grant.id));
        let mut changed = !expired.is_empty();
        // The process-fenced launch itself is sufficient evidence for a pending
        // worker, even before ordinary discovery has classified a slow wrapper.
        for grant in grants
            .iter()
            .filter(|grant| grant.consumed_by.is_none() && verified.contains(&grant.id))
        {
            if !participants
                .iter()
                .any(|p| p.pane == grant.pane && p.socket == grant.socket)
            {
                if let Some(pane) = unique_pane(&grant.pane, grant.socket.as_deref(), panes) {
                    let mut pending = pane_participant(pane, pane.socket.clone(), None);
                    pending.agent_kind = grant.kind;
                    participants.push(pending);
                }
            }
        }
        for participant in participants.iter_mut() {
            participant.launch_purpose = LaunchPurpose::Primary;
            if let Some(grant) = grants
                .iter()
                .rev()
                .find(|grant| grant.owns_session(participant))
            {
                participant.launch_purpose = grant.purpose;
                continue;
            }
            if let Some(grant) = grants.iter_mut().find(|grant| {
                grant.consumed_by.is_none()
                    && verified.contains(&grant.id)
                    && grant.pane == participant.pane
                    && grant.socket == participant.socket
                    && grant.room == participant.room
                    && grant.kind == participant.agent_kind
            }) {
                if grant.kind == AgentKind::Codex
                    && !is_pending_session(&participant.agent_session_id)
                {
                    continue;
                }
                participant.launch_purpose = LaunchPurpose::Worker;
                if !is_pending_session(&participant.agent_session_id)
                    && !participant
                        .agent_session_id
                        .starts_with(crate::state::SYNTHETIC_SESSION_PREFIX)
                {
                    grant.consumed_by = Some(participant.agent_session_id.clone());
                    changed = true;
                }
            }
        }
        if changed {
            if let Err(error) = self.persist_purposes(&grants, &previous) {
                *grants = previous;
                for participant in participants {
                    participant.launch_purpose = LaunchPurpose::Primary;
                }
                tracing::warn!(%error, "worker session binding failed; keeping sessions protected");
            }
        }
    }

    /// A launch marker names the candidate grant. Only a grant whose fenced
    /// process still occupies the exact pane can prove launch ownership.
    async fn enrich_worker_launch_ids(&self, participants: &mut [Participant], panes: &[PaneInfo]) {
        for participant in &mut *participants {
            participant.verified_launch_id = None;
        }
        let grants = self.purposes.read().await;
        let candidates: Vec<_> = participants
            .iter()
            .enumerate()
            .filter_map(|(index, participant)| {
                if participant.launch_purpose != LaunchPurpose::Worker || participant.console {
                    return None;
                }
                let pane = unique_pane(&participant.pane, participant.socket.as_deref(), panes)?;
                let launch_id = pane.worker_launch_id.as_deref()?;
                let grant = grants.iter().find(|grant| {
                    grant.owns_launch(launch_id, participant) && grant.socket == pane.socket
                })?;
                Some((index, pane.clone(), grant.clone()))
            })
            .collect();
        drop(grants);
        if candidates.is_empty() {
            return;
        }
        let verified = tokio::task::spawn_blocking(move || {
            let fenced: Vec<_> = candidates
                .iter()
                .filter_map(|(index, pane, grant)| {
                    Some((*index, pane, grant.kind, grant.fence.as_ref()?, &grant.id))
                })
                .collect();
            let checks: Vec<_> = fenced
                .iter()
                .map(|(_, pane, kind, fence, _)| (*pane, *kind, *fence))
                .collect();
            ProcessFence::verify_many(&checks)
                .into_iter()
                .zip(&fenced)
                .filter(|(holds, _)| *holds)
                .map(|(_, (index, _, _, _, id))| (*index, (*id).clone()))
                .collect::<Vec<_>>()
        })
        .await
        .unwrap_or_default();
        for (index, launch_id) in verified {
            participants[index].verified_launch_id = Some(launch_id);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::collaboration::{CollaborationOptions, NewRequest, RequestStatus};

    #[cfg(unix)]
    #[test]
    fn a_reaped_process_is_definitely_exited_and_a_live_one_is_not() {
        let mut child = std::process::Command::new("sleep")
            .arg("30")
            .spawn()
            .unwrap();
        let pid = child.id();
        let birth = process_birth(pid).expect("a running child has a birth");
        let fence = ProcessFence { pid, birth };
        assert!(!fence.definitely_exited());
        assert_eq!(fence.exited_status(), Some(false));
        child.kill().unwrap();
        child.wait().unwrap();
        // The pane closed and the pid is gone: release must be able to prove it.
        assert!(fence.definitely_exited());
        assert_eq!(fence.exited_status(), Some(true));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn an_unreaped_zombie_is_definitely_exited() {
        struct Child(std::process::Child);
        impl Drop for Child {
            fn drop(&mut self) {
                let _ = self.0.kill();
                let _ = self.0.wait();
            }
        }
        let mut child = Child(
            std::process::Command::new("sleep")
                .arg("30")
                .spawn()
                .unwrap(),
        );
        let fence = ProcessFence::capture(child.0.id()).expect("a running child has a birth");
        assert!(fence.is_current());
        assert!(!fence.definitely_exited());
        child.0.kill().unwrap();
        wait_for_zombie(fence.pid);
        // The pid and birth are still there; only the state shows the exit.
        assert_eq!(process_birth(fence.pid).as_ref(), Some(&fence.birth));
        assert!(fence.definitely_exited());
        assert_eq!(fence.exited_status(), Some(true));
        assert!(!fence.is_current());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn proc_stat_proves_exit_only_for_a_dead_leader_without_other_threads() {
        let stat = |state: &str, threads: &str| {
            format!(
                "42 (a) Z 1 (b) {state} 1 42 42 0 -1 0 0 0 0 0 0 0 0 0 20 0 {threads} 0 777 0 0"
            )
        };
        for (state, threads, exited) in [
            ("Z", "1", true),
            ("X", "1", true),
            // The leader called pthread_exit; other threads still run.
            ("Z", "2", false),
            ("X", "2", false),
            // The old leader during another thread's exec.
            ("X", "0", false),
            ("Z", "0", false),
            ("S", "1", false),
            ("R", "8", false),
        ] {
            assert_eq!(
                parse_proc_stat(&stat(state, threads)),
                Some(("777", exited)),
                "{state} with {threads} threads"
            );
        }
        // Unreadable evidence is unknown, never an exit.
        assert_eq!(parse_proc_stat(&stat("Z", "?")), None);
        assert_eq!(parse_proc_stat("42 (sleep) Z 1 42"), None);
        assert_eq!(parse_proc_stat(""), None);
    }

    #[cfg(all(unix, not(target_os = "linux")))]
    #[test]
    fn pid_gone_never_mistakes_groups_or_live_pids_for_exits() {
        assert!(!pid_gone(0));
        assert!(!pid_gone(u32::MAX));
        assert!(!pid_gone(std::process::id()));
        // pid 1 belongs to root: EPERM is a live process, not an exit.
        assert!(!pid_gone(1));
    }

    fn participant(session: &str) -> Participant {
        serde_json::from_value(serde_json::json!({
            "agent_kind":"codex", "agent_session_id":session, "pane":"%2",
            "socket":"default", "room":{"host":"tmux","socket":"default","window_id":"@1"},
            "state":"idle"
        }))
        .unwrap()
    }

    #[tokio::test]
    async fn purpose_survives_restart_but_never_a_new_session() {
        let dir = tempfile::tempdir().unwrap();
        let options = CollaborationOptions {
            path: Some(dir.path().join("mail.sqlite3")),
            ..Default::default()
        };
        let store = CollaborationStore::load(options.clone()).await.unwrap();
        let current = participant("worker-session");
        store
            .set_purpose(&current, LaunchPurpose::Worker)
            .await
            .unwrap();
        drop(store);
        let store = CollaborationStore::load(options).await.unwrap();
        let mut moved = current.clone();
        moved.pane = "%9".into();
        moved.room.window_id = "@99".into();
        let mut participants = vec![moved, participant("new-session")];
        store.enrich_launch_purposes(&mut participants, &[]).await;
        assert_eq!(participants[0].launch_purpose, LaunchPurpose::Worker);
        assert_eq!(participants[1].launch_purpose, LaunchPurpose::Primary);
        store
            .set_purpose(&current, LaunchPurpose::Primary)
            .await
            .unwrap();
        store.enrich_launch_purposes(&mut participants, &[]).await;
        assert!(participants
            .iter()
            .all(|p| p.launch_purpose == LaunchPurpose::Primary));
    }

    #[tokio::test]
    async fn protected_inbox_requires_exact_acceptance_and_keeps_claimed_work() {
        let store = CollaborationStore::in_memory(CollaborationOptions::default());
        let sender = participant("sender");
        let recipient = participant("recipient");
        let first = store
            .create(
                sender.clone(),
                recipient.clone(),
                NewRequest {
                    body: "first".into(),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        let second = store
            .create(
                sender,
                recipient.clone(),
                NewRequest {
                    body: "second".into(),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        assert!(store.claim_for(&recipient).await.unwrap().is_empty());
        assert!(store
            .prepare_direct_wake(&recipient, &first.id)
            .await
            .unwrap()
            .is_none());
        let claimed = store.claim_by_id(&recipient, &first.id).await.unwrap();
        assert_eq!(claimed.status, RequestStatus::Claimed);
        let inbox = store.claim_for(&recipient).await.unwrap();
        assert_eq!(inbox.len(), 1);
        assert_eq!(inbox[0].id, first.id);
        assert_eq!(
            store.peek_for(&recipient, &second.id).await.unwrap().status,
            RequestStatus::Queued
        );
        assert!(store
            .claim_by_id(&participant("stranger"), &second.id)
            .await
            .is_err());
    }

    #[tokio::test]
    async fn console_work_remains_deliverable_to_primary() {
        let store = CollaborationStore::in_memory(CollaborationOptions::default());
        let recipient = participant("recipient");
        let sender = Participant::console(recipient.room.clone());
        let request = store
            .create(
                sender,
                recipient.clone(),
                NewRequest {
                    body: "human task".into(),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        assert_eq!(store.claim_for(&recipient).await.unwrap()[0].id, request.id);
    }

    #[tokio::test]
    async fn user_authorized_agent_work_reaches_a_primary_without_acceptance() {
        let store = CollaborationStore::in_memory(CollaborationOptions::default());
        let sender = participant("sender");
        let recipient = participant("recipient");
        let unauthorized = store
            .create(
                sender.clone(),
                recipient.clone(),
                NewRequest {
                    body: "held".into(),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        let authorized = store
            .create(
                sender,
                recipient.clone(),
                NewRequest {
                    body: "the user asked for this".into(),
                    user_authorized: true,
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        assert!(authorized.user_authorized);
        assert!(authorized.bypasses_primary_protection());
        assert!(!unauthorized.bypasses_primary_protection());
        // Never typed into the human's terminal; its hook claims it at the
        // next turn boundary instead.
        assert!(store
            .prepare_direct_wake(&recipient, &authorized.id)
            .await
            .unwrap()
            .is_none());
        let inbox = store.claim_for(&recipient).await.unwrap();
        assert_eq!(inbox.len(), 1);
        assert_eq!(inbox[0].id, authorized.id);
        assert_eq!(
            store
                .peek_for(&recipient, &unauthorized.id)
                .await
                .unwrap()
                .status,
            RequestStatus::Queued
        );
    }

    #[cfg(unix)]
    #[test]
    fn batched_births_match_single_births() {
        let own = std::process::id();
        let parent = std::os::unix::process::parent_id();
        let births = process_births(&[own, parent, u32::MAX]);
        assert_eq!(births.get(&own), process_birth(own).as_ref());
        assert_eq!(births.get(&parent), process_birth(parent).as_ref());
        assert!(!births.contains_key(&u32::MAX));
        assert!(process_births(&[]).is_empty());
    }

    #[test]
    fn births_parse_padded_ps_lines() {
        let births = parse_births(
            "  123 Wed Dec  9 14:15:36 2026    \n    1 Wed Nov 11 14:04:30 2026\n\n9\n",
        );
        assert_eq!(births.len(), 2);
        assert_eq!(births[&123], "Wed Dec  9 14:15:36 2026");
        assert_eq!(births[&1], "Wed Nov 11 14:04:30 2026");
    }

    #[cfg(unix)]
    #[test]
    fn a_fence_check_batch_refuses_panes_without_the_agent() {
        let mut pane = crate::agent_locator::tests::pane("default", "main", "work");
        pane.pane_pid = std::process::id();
        let fence = ProcessFence::capture(std::process::id()).expect("own birth");
        // The test binary is no Claude, so its own fence never verifies.
        assert_eq!(
            ProcessFence::verify_many(&[(&pane, AgentKind::ClaudeCode, &fence)]),
            vec![false]
        );
        assert!(ProcessFence::verify_many(&[]).is_empty());
    }

    #[test]
    fn process_identity_is_stable_and_missing_process_has_no_grant() {
        assert!(process_birth(0).is_none());
        assert!(process_birth(u32::MAX).is_none());
        assert_eq!(
            process_birth(std::process::id()),
            process_birth(std::process::id())
        );
        assert!(process_birth(std::process::id()).is_some());
    }
    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn delayed_worker_is_pending_then_binds_once_across_restart() {
        struct Child(std::process::Child);
        impl Drop for Child {
            fn drop(&mut self) {
                let _ = self.0.kill();
                let _ = self.0.wait();
            }
        }
        let child = Child(
            std::process::Command::new("bash")
                .args(["-c", "sleep 0.3; exec -a 'codex --no-daemon' sleep 30"])
                .spawn()
                .unwrap(),
        );
        let mut pane: PaneInfo = serde_json::from_value(serde_json::json!({
            "pane_id":"%2", "session":"main", "window_id":"@1", "window_index":"0",
            "pane_index":"1", "tty":"", "current_command":"bash", "title":"",
            "pane_pid":child.0.id(), "socket":"default", "agent_program":"codex"
        }))
        .unwrap();
        let dir = tempfile::tempdir().unwrap();
        let options = CollaborationOptions {
            path: Some(dir.path().join("purpose.sqlite3")),
            ..Default::default()
        };
        let store = CollaborationStore::load(options.clone()).await.unwrap();
        let id = uuid::Uuid::new_v4().to_string();
        pane.worker_launch_id = Some(id.clone());
        store
            .register_worker_launch(id.clone(), pane.clone(), AgentKind::Codex)
            .await
            .unwrap();
        drop(store);
        let store = CollaborationStore::load(options.clone()).await.unwrap();
        let mut pending = Vec::new();
        store
            .enrich_launch_purposes(&mut pending, std::slice::from_ref(&pane))
            .await;
        assert_eq!(
            pending.len(),
            1,
            "a launch grant works before ordinary discovery"
        );
        assert!(is_pending_session(&pending[0].agent_session_id));
        assert_eq!(pending[0].launch_purpose, LaunchPurpose::Worker);
        assert_eq!(pending[0].verified_launch_id.as_ref(), Some(&id));
        let mut sessions = vec![participant("human-paneless-session")];
        sessions[0].verified_launch_id = Some(id.clone());
        store
            .enrich_launch_purposes(&mut sessions, std::slice::from_ref(&pane))
            .await;
        assert_eq!(
            sessions[0].launch_purpose,
            LaunchPurpose::Primary,
            "cwd attribution cannot consume a worker grant"
        );
        assert!(sessions[0].verified_launch_id.is_none());
        let mut hook = crate::event::AgentId {
            kind: AgentKind::Codex,
            session_id: "human-paneless-session".into(),
            surface: None,
            pane: None,
            tmux_socket: Some("default".into()),
            cwd: None,
        };
        store.observe_worker_hook(&hook).await.unwrap();
        assert!(store.has_pending_worker_launches().await);
        hook.pane = Some("%2".into());
        hook.session_id = "first-session".into();
        store.observe_worker_hook(&hook).await.unwrap();
        let mut sessions = vec![participant("first-session")];
        store
            .enrich_launch_purposes(&mut sessions, std::slice::from_ref(&pane))
            .await;
        assert_eq!(sessions[0].launch_purpose, LaunchPurpose::Worker);
        assert_eq!(sessions[0].verified_launch_id.as_ref(), Some(&id));
        assert!(!store.has_pending_worker_launches().await);
        // Replaying a successful launch registration cannot create a second grant.
        store
            .register_worker_launch(id, pane.clone(), AgentKind::Codex)
            .await
            .unwrap();
        drop(store);
        let store = CollaborationStore::load(options).await.unwrap();
        let mut sessions = vec![participant("first-session"), participant("new-session")];
        store
            .enrich_launch_purposes(&mut sessions, std::slice::from_ref(&pane))
            .await;
        assert_eq!(sessions[0].launch_purpose, LaunchPurpose::Worker);
        assert_eq!(sessions[1].launch_purpose, LaunchPurpose::Primary);
    }
}
