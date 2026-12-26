//! Append-only audit ledger for collaboration IPC calls.
//!
//! The durable mailbox records the request lifecycle and message bodies. This
//! ledger answers a different question: which local process invoked which
//! collaboration operation while representing which pane agent? Bodies are
//! deliberately excluded so the audit trail does not become a second message
//! store.

use crate::collaboration::{
    CollaborationOrigin, CollaborationProvenance, ExternalCards, MailboxScope, Participant,
    RequestMailbox, RequestStatus,
};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use time::OffsetDateTime;
use tokio::fs::OpenOptions;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::sync::Mutex;

#[cfg(unix)]
const COLLABORATION_AUDIT_FILE_MODE: u32 = 0o600;

pub const COLLABORATION_AUDIT_SCHEMA_VERSION: u32 = 1;

/// Default size at which the live ledger is rotated to `<file>.1`. One
/// previous generation is kept, so the ledger never uses more than about
/// twice this on disk. Read-only calls (`list`, `inbox`, `wait`) dominate the
/// ledger, so an unbounded file grew by ~0.5 MB a day under normal use.
pub const DEFAULT_COLLABORATION_AUDIT_MAX_BYTES: u64 = 8 * 1024 * 1024;

/// Identical successful decision reads by the operator console (a controller
/// polling `decision_queue` every few seconds) within this window become one
/// ledger line carrying a count and summed bytes, so they cannot rotate agent
/// collaboration records out of the ledger. The line is written when a later
/// audit append or [`CollaborationAuditLog::flush_expired`] finds the window
/// over, or on [`CollaborationAuditLog::flush`] at shutdown; a crash loses at
/// most one window of console reads, never an agent record or a failure.
pub const CONSOLE_READ_COALESCE_WINDOW: time::Duration = time::Duration::minutes(5);

/// Distinct console read shapes held open at once. Beyond this the oldest is
/// written early, so a caller cycling pids or limits cannot grow memory.
const MAX_PENDING_CONSOLE_READS: usize = 64;

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum CollaborationAuditOperation {
    Context,
    SetIdentity,
    Send,
    Inbox,
    List,
    Counts,
    Reply,
    Update,
    Get,
    Peek,
    Wait,
    Cancel,
    Retire,
    /// `collaboration_hold_release`: an operator released one reviewed
    /// execute reservation (or previewed it).
    ReleaseHold,
    /// `collaboration_close_orphans`: an operator closed the reports of
    /// senders that are gone (or previewed it).
    CloseOrphans,
    PromotePurpose,
    WorkerSpawnRelease,
    WorkerDrainPlan,
    WorkerDrainAcquire,
    WorkerDrainRenew,
    WorkerDrainStop,
    WorkerDrainFinish,
    WorkerDrains,
    WithdrawReplyWakes,
    /// `system_ask_cleanup` with `apply`: tendd's own items closed.
    SystemAskCleanup,
    /// `decision_keep`: a person kept an unanswerable question.
    DecisionKeep,
    /// `decision_seen`: a person saw an FYI.
    DecisionSeen,
    /// `person_cleanup_attested` for a question waiting outside Tend.
    DecisionOutside,
    /// `decision_close_unanswerable`: a person closed unanswerable
    /// questions.
    DecisionCloseUnanswerable,
    /// `decision_decline`: a person declined one open question.
    DecisionDecline,
    /// Read-only inspection of an external participant's event feed
    /// (`external_participant_v1`). The mutating external operations are not on
    /// the socket, so they have no audit variant here.
    ExternalEvents,
    /// A local agent's outbound proposal to an external participant.
    ExternalPropose,
    /// `decision_queue` read by the operator console. Repeated identical
    /// reads are coalesced into one line (see [`CONSOLE_READ_COALESCE_WINDOW`]).
    DecisionQueue,
    /// `decision_history` read by the operator console, coalesced like
    /// [`CollaborationAuditOperation::DecisionQueue`].
    DecisionHistory,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct CollaborationAuditEntry {
    #[serde(default)]
    pub v: u32,
    #[serde(with = "time::serde::rfc3339")]
    pub at: OffsetDateTime,
    pub operation: CollaborationAuditOperation,
    /// OS-observed caller plus its relationship to `represented_origin`.
    pub actor: CollaborationProvenance,
    /// Pane identity supplied by the caller and resolved as the represented
    /// agent. This remains advisory authority, not caller authentication.
    pub represented_origin: CollaborationOrigin,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub represented_session_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub represented_session_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mailbox: Option<RequestMailbox>,
    /// How far past the caller's own mailbox the listing reached. Absent on
    /// operations that never widen, and on the default caller-only listing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope: Option<MailboxScope>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<RequestStatus>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message_bytes: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub read_view: Option<crate::collaboration::CollaborationReadView>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub query_limit: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result_count: Option<usize>,
    /// Exact agent sessions an operator purpose change named, granted or not.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub target_sessions: Vec<String>,
    /// The purpose an operator purpose change asked for.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub purpose: Option<crate::collaboration::LaunchPurpose>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub release_reason: Option<String>,
    /// A decision another host's controller sent over Fleet: who took it
    /// there, from which surface, through which controller.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub via_fleet: Option<FleetVia>,
    /// This daemon verified the hub's signature for `via_fleet`; without it,
    /// `via_fleet` is only what the relay's caller said.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attested: Option<FleetAttested>,
    /// Audit-only route hint on a console decision read: the caller said it
    /// is `tend relay` answering a Fleet controller. Caller-declared and
    /// unverified (any local client can send it); it grants nothing, names
    /// no one, and is never Fleet attribution (`via_fleet`). Absent means
    /// untagged, not proof of a local caller.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub decision_relay: bool,
    /// Which external cards a console `decision_queue` read asked for,
    /// `include` (the wire default) written out. Absent on every other
    /// operation; on a `decision_queue` line, absent means unknown (written
    /// before the field existed), never `include`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decision_filter: Option<ExternalCards>,
    /// Encoded daemon IPC response size, including its newline; not model tokens.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub response_bytes: Option<usize>,
    /// Complete received IPC line, including whitespace and its delimiter.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request_bytes: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub response_body_bytes: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub response_body_json_bytes: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub response_unique_body_bytes: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub response_duplicate_body_bytes: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub response_extra_unique_bytes: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub response_extra_bytes: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub response_structure_bytes: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub response_escape_bytes: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub conditional_unchanged: Option<bool>,
    /// Request elapsed time through encoding (including waits), excluding audit IO and socket writes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub elapsed_us: Option<u64>,
    /// Present only on a line that stands for several identical successful
    /// operator-console decision reads within [`CONSOLE_READ_COALESCE_WINDOW`]:
    /// how many reads it stands for. On such a line `at` is the last read,
    /// `first_at` the first, `result_count` the last read's, and every byte
    /// counter and `elapsed_us` is the sum over all of them. Absent means one
    /// call.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub coalesced_reads: Option<u64>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "time::serde::rfc3339::option"
    )]
    pub first_at: Option<OffsetDateTime>,
    /// Largest single `response_bytes` among the coalesced reads.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_response_bytes: Option<usize>,
    /// How many of the coalesced reads recorded a `conditional_unchanged`
    /// flag (which itself keeps only the last read's). Present, possibly `0`,
    /// on every coalesced line written since the counter existed; absent on a
    /// coalesced line means unknown, and on a single read means use the flag.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub conditional_samples: Option<u64>,
    /// How many of `conditional_samples` were unchanged; present with it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub conditional_hits: Option<u64>,
    pub ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Debug, Clone)]
pub struct CollaborationAuditContext {
    pub operation: CollaborationAuditOperation,
    pub represented_origin: CollaborationOrigin,
    pub target: Option<String>,
    pub request_id: Option<String>,
    pub mailbox: Option<RequestMailbox>,
    pub scope: Option<MailboxScope>,
    pub status: Option<RequestStatus>,
    pub message_bytes: Option<usize>,
    pub read_view: Option<crate::collaboration::CollaborationReadView>,
    pub query_limit: Option<usize>,
    pub target_sessions: Vec<String>,
    pub purpose: Option<crate::collaboration::LaunchPurpose>,
    pub release_reason: Option<String>,
    pub via_fleet: Option<FleetVia>,
    /// See [`CollaborationAuditEntry::attested`].
    pub attested: Option<FleetAttested>,
    /// See [`CollaborationAuditEntry::decision_relay`].
    pub decision_relay: bool,
    /// See [`CollaborationAuditEntry::decision_filter`].
    pub decision_filter: Option<ExternalCards>,
}

/// Where a Fleet decision came from (`docs/proposals/FLEET_UNANSWERABLE.md`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FleetVia {
    /// The controller's machine name (its own Fleet alias is always
    /// `local`).
    pub controller: String,
    /// The person, as the controller authenticated them.
    pub actor: String,
    /// The surface they used.
    pub surface: String,
    /// The controller says a paired device decided (not the surface's
    /// label, which an operator may also use).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub device: bool,
}

/// The hub signature a Fleet decision was verified under
/// (`docs/design/fleet-person-cleanup.md`). Set only by the daemon.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FleetAttested {
    pub hub_node: crate::fleet::NodeId,
    pub attestation_id: String,
    pub credential: crate::collaboration::ApprovalCredential,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device_id: Option<String>,
}

/// The surface a paired device's decisions carry (`ios`), on this host and
/// through a Fleet controller.
pub const DEVICE_SURFACE: &str = "ios";

impl FleetVia {
    /// Whether the controller relayed a paired device's decision (its
    /// explicit `device`, never the surface label). Never trusted for
    /// authority, only to take some away: such a decision reads an external
    /// participant's card as an unknown id, as the device's own host does.
    #[must_use]
    pub fn from_device(via: Option<&Self>) -> bool {
        via.is_some_and(|via| via.device)
    }
}

impl CollaborationAuditContext {
    pub fn new(
        operation: CollaborationAuditOperation,
        represented_origin: CollaborationOrigin,
    ) -> Self {
        Self {
            operation,
            represented_origin,
            target: None,
            request_id: None,
            mailbox: None,
            scope: None,
            status: None,
            message_bytes: None,
            read_view: None,
            query_limit: None,
            target_sessions: Vec::new(),
            purpose: None,
            release_reason: None,
            via_fleet: None,
            attested: None,
            decision_relay: false,
            decision_filter: None,
        }
    }

    pub fn finish(
        self,
        actor: CollaborationProvenance,
        represented: Option<&Participant>,
        response_request_id: Option<&str>,
        result_count: Option<usize>,
        error: Option<&str>,
    ) -> CollaborationAuditEntry {
        CollaborationAuditEntry {
            v: COLLABORATION_AUDIT_SCHEMA_VERSION,
            at: OffsetDateTime::now_utc(),
            operation: self.operation,
            actor,
            represented_origin: self.represented_origin,
            represented_session_id: represented.map(|p| p.agent_session_id.clone()),
            represented_session_name: represented.and_then(|p| p.tmux_session_name.clone()),
            target: self.target,
            request_id: self
                .request_id
                .or_else(|| response_request_id.map(str::to_string)),
            mailbox: self.mailbox,
            scope: self.scope,
            status: self.status,
            message_bytes: self.message_bytes,
            read_view: self.read_view,
            query_limit: self.query_limit,
            result_count,
            target_sessions: self.target_sessions,
            purpose: self.purpose,
            release_reason: self.release_reason,
            via_fleet: self.via_fleet,
            attested: self.attested,
            decision_relay: self.decision_relay,
            decision_filter: self.decision_filter,
            response_bytes: None,
            request_bytes: None,
            response_body_bytes: None,
            response_body_json_bytes: None,
            response_unique_body_bytes: None,
            response_duplicate_body_bytes: None,
            response_extra_unique_bytes: None,

            response_extra_bytes: None,
            response_structure_bytes: None,
            response_escape_bytes: None,
            conditional_unchanged: None,

            elapsed_us: None,
            coalesced_reads: None,
            first_at: None,
            max_response_bytes: None,
            conditional_samples: None,
            conditional_hits: None,
            ok: error.is_none(),
            error: error.map(str::to_string),
        }
    }
}

/// Serialized appender. Audit persistence is deliberately best-effort: a
/// full or unavailable data directory must never reduce collaboration
/// authority or make a message send fail.
#[derive(Debug)]
pub struct CollaborationAuditLog {
    path: Option<PathBuf>,
    /// Rotate once the live file would grow past this many bytes; `0`
    /// disables rotation.
    max_bytes: u64,
    /// Serializes appends and caches the live file's size, so rotation needs
    /// one `stat` per daemon lifetime rather than one per append.
    append_lock: Mutex<Option<u64>>,
    /// Console decision reads whose coalescing window is still open; each is
    /// the merged line it will be written as.
    pending_reads: Mutex<Vec<CollaborationAuditEntry>>,
    memory: Mutex<Vec<CollaborationAuditEntry>>,
}

impl CollaborationAuditLog {
    pub fn in_memory() -> Arc<Self> {
        Arc::new(Self {
            path: None,
            max_bytes: 0,
            append_lock: Mutex::new(None),
            pending_reads: Mutex::new(Vec::new()),
            memory: Mutex::new(Vec::new()),
        })
    }

    pub fn at_path(path: PathBuf) -> Arc<Self> {
        Self::at_path_with_max_bytes(path, DEFAULT_COLLABORATION_AUDIT_MAX_BYTES)
    }

    /// A file-backed ledger rotated to `<file>.1` at `max_bytes` (`0` keeps
    /// one ever-growing file).
    pub fn at_path_with_max_bytes(path: PathBuf, max_bytes: u64) -> Arc<Self> {
        Arc::new(Self {
            path: Some(path),
            max_bytes,
            append_lock: Mutex::new(None),
            pending_reads: Mutex::new(Vec::new()),
            memory: Mutex::new(Vec::new()),
        })
    }

    pub fn path(&self) -> Option<&Path> {
        self.path.as_deref()
    }

    /// Record one operation. A successful operator-console decision read is
    /// held and merged with identical reads for [`CONSOLE_READ_COALESCE_WINDOW`];
    /// everything else (agent operations and every failure) is written now.
    pub async fn append(&self, entry: CollaborationAuditEntry) {
        let now = entry.at;
        let due = {
            let mut pending = self.pending_reads.lock().await;
            let mut due = take_expired(&mut pending, now);
            if is_coalesced_read(&entry) {
                if let Some(open) = pending.iter_mut().find(|open| same_read(open, &entry)) {
                    merge_read(open, &entry);
                } else {
                    if pending.len() >= MAX_PENDING_CONSOLE_READS {
                        due.push(finish_read(pending.remove(0)));
                    }
                    pending.push(open_read(entry));
                }
            } else {
                due.push(entry);
            }
            due
        };
        for entry in due {
            self.write(entry).await;
        }
    }

    /// Write every coalesced console read whose window has closed. tendd calls
    /// this periodically so an idle console's last window is not held until
    /// the next append.
    pub async fn flush_expired(&self) {
        let due = take_expired(
            &mut *self.pending_reads.lock().await,
            OffsetDateTime::now_utc(),
        );
        for entry in due {
            self.write(entry).await;
        }
    }

    /// Write every held console read now, whatever its window. Called on
    /// daemon shutdown once IPC has drained.
    pub async fn flush(&self) {
        let due: Vec<_> = self
            .pending_reads
            .lock()
            .await
            .drain(..)
            .map(finish_read)
            .collect();
        for entry in due {
            self.write(entry).await;
        }
    }

    async fn write(&self, entry: CollaborationAuditEntry) {
        let mut size = self.append_lock.lock().await;
        let Some(path) = self.path.as_deref() else {
            self.memory.lock().await.push(entry);
            return;
        };
        let bytes = match encode_entry(&entry) {
            Ok(bytes) => bytes,
            Err(error) => {
                tracing::warn!(%error, "collaboration audit entry could not be encoded");
                return;
            }
        };
        if self.max_bytes > 0 {
            let current = match *size {
                Some(current) => current,
                None => tokio::fs::metadata(path).await.map_or(0, |meta| meta.len()),
            };
            let current = if current > 0
                && current.saturating_add(bytes.len() as u64) > self.max_bytes
            {
                match rotate(path).await {
                    Ok(()) => 0,
                    Err(error) => {
                        tracing::warn!(%error, path = %path.display(), "collaboration audit rotation failed");
                        current
                    }
                }
            } else {
                current
            };
            *size = Some(current);
        }
        match append_bytes(path, &bytes).await {
            Ok(()) => {
                if let Some(current) = size.as_mut() {
                    *current = current.saturating_add(bytes.len() as u64);
                }
            }
            Err(error) => {
                // The cached size may now be wrong; re-read it next time.
                *size = None;
                tracing::warn!(%error, path = %path.display(), "collaboration audit append failed");
            }
        }
    }

    #[cfg(test)]
    pub async fn entries(&self) -> Vec<CollaborationAuditEntry> {
        self.memory.lock().await.clone()
    }
}

fn is_coalesced_read(entry: &CollaborationAuditEntry) -> bool {
    entry.ok
        && entry.represented_origin.console
        && matches!(
            entry.operation,
            CollaborationAuditOperation::DecisionQueue
                | CollaborationAuditOperation::DecisionHistory
        )
}

/// Two reads are the same poll when only their timing, size and result
/// differ: same operation, caller process, represented console and query
/// shape.
fn same_read(open: &CollaborationAuditEntry, entry: &CollaborationAuditEntry) -> bool {
    open.operation == entry.operation
        && open.actor == entry.actor
        && open.represented_origin == entry.represented_origin
        && open.represented_session_id == entry.represented_session_id
        && open.represented_session_name == entry.represented_session_name
        && open.target == entry.target
        && open.request_id == entry.request_id
        && open.mailbox == entry.mailbox
        && open.scope == entry.scope
        && open.status == entry.status
        && open.read_view == entry.read_view
        && open.query_limit == entry.query_limit
        && open.via_fleet == entry.via_fleet
        && open.decision_relay == entry.decision_relay
        && open.decision_filter == entry.decision_filter
        && open.ok == entry.ok
}

fn open_read(mut entry: CollaborationAuditEntry) -> CollaborationAuditEntry {
    entry.coalesced_reads = Some(1);
    entry.first_at = Some(entry.at);
    entry.max_response_bytes = entry.response_bytes;
    let (samples, hits) = conditional_counts(&entry);
    entry.conditional_samples = Some(samples);
    entry.conditional_hits = Some(hits);
    entry
}

/// One read's contribution to `conditional_samples` and `conditional_hits`.
fn conditional_counts(read: &CollaborationAuditEntry) -> (u64, u64) {
    (
        u64::from(read.conditional_unchanged.is_some()),
        u64::from(read.conditional_unchanged == Some(true)),
    )
}

fn merge_read(open: &mut CollaborationAuditEntry, entry: &CollaborationAuditEntry) {
    fn sum<T: std::ops::Add<Output = T> + Copy>(total: &mut Option<T>, value: Option<T>) {
        *total = match (*total, value) {
            (Some(total), Some(value)) => Some(total + value),
            (total, value) => total.or(value),
        };
    }
    open.coalesced_reads = Some(open.coalesced_reads.unwrap_or(1) + 1);
    open.at = open.at.max(entry.at);
    open.result_count = entry.result_count;
    open.conditional_unchanged = entry.conditional_unchanged;
    let (samples, hits) = conditional_counts(entry);
    sum(&mut open.conditional_samples, Some(samples));
    sum(&mut open.conditional_hits, Some(hits));
    open.max_response_bytes = open.max_response_bytes.max(entry.response_bytes);
    sum(&mut open.response_bytes, entry.response_bytes);
    sum(&mut open.request_bytes, entry.request_bytes);
    sum(&mut open.response_body_bytes, entry.response_body_bytes);
    sum(
        &mut open.response_body_json_bytes,
        entry.response_body_json_bytes,
    );
    sum(
        &mut open.response_unique_body_bytes,
        entry.response_unique_body_bytes,
    );
    sum(
        &mut open.response_duplicate_body_bytes,
        entry.response_duplicate_body_bytes,
    );
    sum(
        &mut open.response_extra_unique_bytes,
        entry.response_extra_unique_bytes,
    );
    sum(&mut open.response_extra_bytes, entry.response_extra_bytes);
    sum(
        &mut open.response_structure_bytes,
        entry.response_structure_bytes,
    );
    sum(&mut open.response_escape_bytes, entry.response_escape_bytes);
    sum(&mut open.elapsed_us, entry.elapsed_us);
}

/// The line a held read is written as: a single read stays an ordinary
/// entry, so the coalescing fields only ever mean "more than one".
fn finish_read(mut entry: CollaborationAuditEntry) -> CollaborationAuditEntry {
    if entry.coalesced_reads.unwrap_or(1) <= 1 {
        entry.coalesced_reads = None;
        entry.first_at = None;
        entry.max_response_bytes = None;
        entry.conditional_samples = None;
        entry.conditional_hits = None;
    }
    entry
}

fn take_expired(
    pending: &mut Vec<CollaborationAuditEntry>,
    now: OffsetDateTime,
) -> Vec<CollaborationAuditEntry> {
    let mut due = Vec::new();
    let mut index = 0;
    while index < pending.len() {
        let first = pending[index].first_at.unwrap_or(pending[index].at);
        if now - first >= CONSOLE_READ_COALESCE_WINDOW {
            due.push(finish_read(pending.remove(index)));
        } else {
            index += 1;
        }
    }
    due
}

pub async fn load(path: &Path) -> std::io::Result<Vec<CollaborationAuditEntry>> {
    let file = match tokio::fs::File::open(path).await {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error),
    };
    let mut reader = BufReader::new(file);
    let mut entries = Vec::new();
    let mut line = String::new();
    loop {
        line.clear();
        if reader.read_line(&mut line).await? == 0 {
            break;
        }
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if let Ok(entry) = serde_json::from_str::<CollaborationAuditEntry>(trimmed) {
            if entry.v == COLLABORATION_AUDIT_SCHEMA_VERSION {
                entries.push(entry);
            }
        }
    }
    Ok(entries)
}

/// The previous generation of a rotated ledger: `<file>.1`.
pub fn rotated_path(path: &Path) -> PathBuf {
    let mut name = path.as_os_str().to_os_string();
    name.push(".1");
    PathBuf::from(name)
}

async fn rotate(path: &Path) -> std::io::Result<()> {
    // `rename` replaces the older generation atomically on Unix; Windows
    // refuses to replace, so clear it first there.
    let previous = rotated_path(path);
    #[cfg(windows)]
    match tokio::fs::remove_file(&previous).await {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(error),
    }
    tokio::fs::rename(path, &previous).await
}

fn encode_entry(entry: &CollaborationAuditEntry) -> std::io::Result<Vec<u8>> {
    let mut bytes = serde_json::to_vec(entry)
        .map_err(|error| std::io::Error::new(std::io::ErrorKind::InvalidData, error))?;
    bytes.push(b'\n');
    Ok(bytes)
}

async fn append_bytes(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            tokio::fs::create_dir_all(parent).await?;
        }
    }
    let mut options = OpenOptions::new();
    options.create(true).append(true);
    #[cfg(unix)]
    options.mode(COLLABORATION_AUDIT_FILE_MODE);
    let mut file = options.open(path).await?;
    file.write_all(bytes).await?;
    file.flush().await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::collaboration::{
        CollaborationClientKind, CollaborationOriginMatch, CollaborationPaneEvidence,
        CollaborationProvenance,
    };

    fn entry() -> CollaborationAuditEntry {
        CollaborationAuditContext::new(
            CollaborationAuditOperation::Send,
            CollaborationOrigin {
                exact_session: false,
                pane: "%3".into(),
                socket: Some("default".into()),
                console: false,
                agent_session_id: None,
            },
        )
        .finish(
            CollaborationProvenance {
                client_kind: CollaborationClientKind::Watch,
                caller_pid: Some(123),
                caller_uid: Some(1000),
                caller_gid: Some(1000),
                executable: Some("tend".into()),
                observed_pane: Some("%3".into()),
                pane_evidence: Some(CollaborationPaneEvidence::ProcessAncestry),
                origin_match: CollaborationOriginMatch::Matched,
                owner: None,
            },
            None,
            Some("req_1"),
            Some(1),
            None,
        )
    }

    /// One successful console `decision_queue` read at `at`, `bytes` long.
    fn console_read(at: OffsetDateTime, limit: usize, bytes: usize) -> CollaborationAuditEntry {
        let mut context = CollaborationAuditContext::new(
            CollaborationAuditOperation::DecisionQueue,
            crate::decision_queue::operator_origin(),
        );
        context.scope = Some(MailboxScope::All);
        context.read_view = Some(crate::collaboration::CollaborationReadView::Full);
        context.query_limit = Some(limit);
        let mut read = context.finish(entry().actor, None, None, Some(4), None);
        read.at = at;
        read.response_bytes = Some(bytes);
        read.request_bytes = Some(80);
        read.elapsed_us = Some(10);
        read
    }

    fn agent_record(at: OffsetDateTime, request_id: &str) -> CollaborationAuditEntry {
        let mut record = entry();
        record.at = at;
        record.request_id = Some(request_id.into());
        record
    }

    fn t0() -> OffsetDateTime {
        OffsetDateTime::from_unix_timestamp(1_800_000_000).unwrap()
    }

    #[tokio::test]
    async fn console_polls_within_a_window_become_one_line_per_shape() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("collaboration-audit.ndjson");
        let log = CollaborationAuditLog::at_path(path.clone());
        for i in 0..30_usize {
            let at = t0() + time::Duration::seconds(5 * i64::try_from(i).unwrap());
            log.append(console_read(at, 100, 1_000 + i)).await;
            log.append(console_read(at, 500, 5_000)).await;
        }
        log.append(agent_record(
            t0() + time::Duration::seconds(60),
            "req_agent",
        ))
        .await;
        // Only the agent record is on disk while the window is open.
        let written = load(&path).await.unwrap();
        assert_eq!(written.len(), 1, "{written:?}");
        assert_eq!(written[0].request_id.as_deref(), Some("req_agent"));

        // The next append after the window closes writes both shapes.
        log.append(agent_record(
            t0() + CONSOLE_READ_COALESCE_WINDOW,
            "req_late",
        ))
        .await;
        let written = load(&path).await.unwrap();
        assert_eq!(written.len(), 4, "{written:?}");
        let small = written.iter().find(|e| e.query_limit == Some(100)).unwrap();
        assert_eq!(small.operation, CollaborationAuditOperation::DecisionQueue);
        assert_eq!(small.coalesced_reads, Some(30));
        assert_eq!(small.first_at, Some(t0()));
        assert_eq!(small.at, t0() + time::Duration::seconds(145));
        assert_eq!(small.response_bytes, Some((0..30).map(|i| 1_000 + i).sum()));
        assert_eq!(small.max_response_bytes, Some(1_029));
        assert_eq!(small.request_bytes, Some(30 * 80));
        assert_eq!(small.elapsed_us, Some(300));
        assert_eq!(small.result_count, Some(4));
        let large = written.iter().find(|e| e.query_limit == Some(500)).unwrap();
        assert_eq!(large.coalesced_reads, Some(30));
        assert_eq!(large.response_bytes, Some(30 * 5_000));
    }

    #[tokio::test]
    async fn console_reads_never_rotate_out_agent_records() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("collaboration-audit.ndjson");
        // A day of coalesced polls fits; a day of single reads (~25 MB) does not.
        let log = CollaborationAuditLog::at_path_with_max_bytes(path.clone(), 1024 * 1024);
        log.append(agent_record(t0(), "req_agent")).await;
        // A day of a controller polling two limits every 4 seconds.
        for i in 0..21_600 {
            let at = t0() + time::Duration::seconds(i * 4);
            log.append(console_read(at, 100, 40_000)).await;
            log.append(console_read(at, 500, 90_000)).await;
        }
        log.flush().await;
        let mut kept = load(&rotated_path(&path)).await.unwrap();
        kept.extend(load(&path).await.unwrap());
        assert!(
            kept.iter()
                .any(|e| e.request_id.as_deref() == Some("req_agent")),
            "the agent record was rotated away"
        );
        let reads: u64 = kept
            .iter()
            .filter(|e| e.operation == CollaborationAuditOperation::DecisionQueue)
            .map(|e| e.coalesced_reads.unwrap_or(1))
            .sum();
        assert_eq!(reads, 43_200, "every poll is still counted");
    }

    #[tokio::test]
    async fn failures_and_other_callers_are_written_at_once() {
        let log = CollaborationAuditLog::in_memory();
        let mut failed = console_read(t0(), 100, 50);
        failed.ok = false;
        failed.error = Some("collaboration unavailable".into());
        log.append(failed.clone()).await;
        log.append(failed).await;
        let mut agent = console_read(t0(), 100, 50);
        agent.represented_origin.console = false;
        log.append(agent).await;
        let mut list = console_read(t0(), 100, 50);
        list.operation = CollaborationAuditOperation::List;
        log.append(list).await;
        let entries = log.entries().await;
        assert_eq!(entries.len(), 4, "{entries:?}");
        assert!(entries.iter().all(|e| e.coalesced_reads.is_none()));
    }

    #[tokio::test]
    async fn a_new_caller_or_window_starts_a_new_line() {
        let log = CollaborationAuditLog::in_memory();
        log.append(console_read(t0(), 100, 10)).await;
        let mut other = console_read(t0(), 100, 10);
        other.actor.caller_pid = Some(999);
        log.append(other).await;
        log.append(console_read(t0() + time::Duration::seconds(1), 100, 10))
            .await;
        // The window is measured from the first read.
        log.append(console_read(t0() + CONSOLE_READ_COALESCE_WINDOW, 100, 10))
            .await;
        let entries = log.entries().await;
        assert_eq!(entries.len(), 2, "{entries:?}");
        let mine = entries
            .iter()
            .find(|e| e.actor.caller_pid == Some(123))
            .unwrap();
        assert_eq!(mine.coalesced_reads, Some(2));
        let theirs = entries
            .iter()
            .find(|e| e.actor.caller_pid == Some(999))
            .unwrap();
        assert_eq!(
            theirs.coalesced_reads, None,
            "a single read is a plain line"
        );
        assert_eq!(theirs.first_at, None);
        log.flush().await;
        let entries = log.entries().await;
        assert_eq!(entries.len(), 3);
        assert_eq!(entries[2].coalesced_reads, None);
        assert_eq!(entries[2].response_bytes, Some(10));
    }

    #[tokio::test]
    async fn relay_and_untagged_reads_coalesce_apart() {
        let log = CollaborationAuditLog::in_memory();
        for i in 0..3_i64 {
            let at = t0() + time::Duration::seconds(i);
            log.append(console_read(at, 100, 10)).await;
            let mut relayed = console_read(at, 100, 10);
            relayed.decision_relay = true;
            log.append(relayed).await;
        }
        log.flush().await;
        let entries = log.entries().await;
        assert_eq!(entries.len(), 2, "{entries:?}");
        for relay in [false, true] {
            let line = entries.iter().find(|e| e.decision_relay == relay).unwrap();
            assert_eq!(line.coalesced_reads, Some(3), "relay={relay}");
            assert_eq!(
                line.via_fleet, None,
                "a relay read is not Fleet attribution"
            );
        }
    }

    #[test]
    fn decision_relay_is_written_only_when_set() {
        let plain = serde_json::to_value(console_read(t0(), 100, 10)).unwrap();
        assert!(plain.get("decision_relay").is_none(), "{plain}");
        let mut relayed = console_read(t0(), 100, 10);
        relayed.decision_relay = true;
        let encoded = serde_json::to_value(&relayed).unwrap();
        assert_eq!(encoded["decision_relay"], serde_json::json!(true));
        assert!(encoded.get("via_fleet").is_none(), "{encoded}");
        let decoded: CollaborationAuditEntry = serde_json::from_value(encoded).unwrap();
        assert!(decoded.decision_relay);
        // Lines written before the hint existed read as untagged.
        let old: CollaborationAuditEntry = serde_json::from_value(plain).unwrap();
        assert!(!old.decision_relay);
    }

    /// Every filter a read can carry, and the unknown one of an old line.
    const FILTERS: [Option<ExternalCards>; 5] = [
        None,
        Some(ExternalCards::Include),
        Some(ExternalCards::Hide),
        Some(ExternalCards::Only),
        Some(ExternalCards::Ordinary),
    ];

    #[tokio::test]
    async fn each_decision_filter_coalesces_and_counts_apart() {
        let log = CollaborationAuditLog::in_memory();
        // Interleaved polls; the filter at `index` is unchanged `index` times.
        for second in 0..5_usize {
            for (index, filter) in FILTERS.into_iter().enumerate() {
                let at = t0() + time::Duration::seconds(i64::try_from(second).unwrap());
                let mut read = console_read(at, 100, 10);
                read.decision_filter = filter;
                read.conditional_unchanged = Some(second < index);
                log.append(read).await;
            }
        }
        log.flush().await;
        let entries = log.entries().await;
        assert_eq!(entries.len(), FILTERS.len(), "{entries:?}");
        for (index, filter) in FILTERS.into_iter().enumerate() {
            let line = entries
                .iter()
                .find(|e| e.decision_filter == filter)
                .unwrap();
            assert_eq!(line.coalesced_reads, Some(5), "{filter:?}");
            assert_eq!(line.conditional_samples, Some(5), "{filter:?}");
            assert_eq!(line.conditional_hits, Some(index as u64), "{filter:?}");
        }
    }

    #[tokio::test]
    async fn filtered_read_shapes_stay_within_the_pending_bound() {
        let log = CollaborationAuditLog::in_memory();
        let mut appended = 0;
        for limit in 1..=MAX_PENDING_CONSOLE_READS {
            for filter in FILTERS {
                let mut read = console_read(t0(), limit, 10);
                read.decision_filter = filter;
                log.append(read).await;
                appended += 1;
                assert!(log.pending_reads.lock().await.len() <= MAX_PENDING_CONSOLE_READS);
            }
        }
        log.flush().await;
        assert_eq!(log.entries().await.len(), appended, "no read is lost");
    }

    #[test]
    fn decision_filter_is_additive_and_absent_stays_unknown() {
        /// A reader built before the field: it must ignore the new key.
        #[derive(Deserialize)]
        struct OldReader {
            operation: CollaborationAuditOperation,
            ok: bool,
        }
        for (filter, wire) in [
            (ExternalCards::Include, "include"),
            (ExternalCards::Hide, "hide"),
            (ExternalCards::Only, "only"),
            (ExternalCards::Ordinary, "ordinary"),
        ] {
            let mut read = console_read(t0(), 100, 10);
            read.decision_filter = Some(filter);
            let encoded = serde_json::to_value(&read).unwrap();
            assert_eq!(encoded["decision_filter"], serde_json::json!(wire));
            let decoded: CollaborationAuditEntry = serde_json::from_value(encoded.clone()).unwrap();
            assert_eq!(decoded, read);
            let old: OldReader = serde_json::from_value(encoded).unwrap();
            assert_eq!(old.operation, CollaborationAuditOperation::DecisionQueue);
            assert!(old.ok);
        }
        // A line without the key is unknown, not `include`, and is written
        // back without it.
        let old = serde_json::to_value(console_read(t0(), 100, 10)).unwrap();
        assert!(old.get("decision_filter").is_none(), "{old}");
        let decoded: CollaborationAuditEntry = serde_json::from_value(old.clone()).unwrap();
        assert_eq!(decoded.decision_filter, None);
        assert_eq!(serde_json::to_value(decoded).unwrap(), old);
    }

    #[test]
    fn coalesced_lines_round_trip_and_old_lines_still_parse() {
        let mut line = console_read(t0(), 100, 10);
        line = open_read(line);
        merge_read(
            &mut line,
            &console_read(t0() + time::Duration::seconds(3), 100, 20),
        );
        let encoded = serde_json::to_string(&line).unwrap();
        assert!(
            encoded.contains(r#""operation":"decision_queue""#),
            "{encoded}"
        );
        assert!(encoded.contains(r#""coalesced_reads":2"#), "{encoded}");
        let decoded: CollaborationAuditEntry = serde_json::from_str(&encoded).unwrap();
        assert_eq!(decoded, line);

        let old = serde_json::to_value(entry()).unwrap();
        let old: CollaborationAuditEntry = serde_json::from_value(old).unwrap();
        assert_eq!(old.coalesced_reads, None);
        assert_eq!(old.first_at, None);
        assert_eq!(old.max_response_bytes, None);
        assert!(!serde_json::to_string(&old).unwrap().contains("coalesced"));
    }

    #[tokio::test]
    async fn coalesced_reads_count_every_conditional_outcome() {
        let conditional = |second: i64, unchanged: Option<bool>| {
            let mut read = console_read(t0() + time::Duration::seconds(second), 100, 10);
            read.conditional_unchanged = unchanged;
            read
        };
        // The last flag alone cannot give these totals.
        for (flags, samples, hits) in [
            (vec![Some(true), Some(true), Some(false)], 3, 2),
            (vec![Some(false), None, Some(true)], 2, 1),
            (vec![Some(true), None], 1, 1),
            (vec![None, None], 0, 0),
        ] {
            let log = CollaborationAuditLog::in_memory();
            for (second, flag) in (0_i64..).zip(&flags) {
                log.append(conditional(second, *flag)).await;
            }
            log.flush().await;
            let entries = log.entries().await;
            assert_eq!(entries.len(), 1, "{entries:?}");
            let line = &entries[0];
            assert_eq!(line.coalesced_reads, Some(flags.len() as u64));
            assert_eq!(line.conditional_samples, Some(samples), "{flags:?}");
            assert_eq!(line.conditional_hits, Some(hits), "{flags:?}");
            assert_eq!(
                line.conditional_unchanged,
                flags[flags.len() - 1],
                "the flag stays the last read's"
            );
            let encoded = serde_json::to_value(line).unwrap();
            assert_eq!(encoded["conditional_samples"], serde_json::json!(samples));
            assert_eq!(encoded["conditional_hits"], serde_json::json!(hits));
            let decoded: CollaborationAuditEntry = serde_json::from_value(encoded).unwrap();
            assert_eq!(&decoded, line);
        }
    }

    #[tokio::test]
    async fn conditional_counters_are_absent_on_single_reads_and_old_lines() {
        let log = CollaborationAuditLog::in_memory();
        let mut single = console_read(t0(), 100, 10);
        single.conditional_unchanged = Some(true);
        log.append(single.clone()).await;
        log.flush().await;
        assert_eq!(log.entries().await, vec![single.clone()]);
        let encoded = serde_json::to_value(&single).unwrap();
        assert_eq!(encoded["conditional_unchanged"], serde_json::json!(true));
        assert!(encoded.get("conditional_samples").is_none(), "{encoded}");
        assert!(encoded.get("conditional_hits").is_none(), "{encoded}");

        // A coalesced line written before the counters existed: unknown, not 0.
        let mut old = encoded;
        old["coalesced_reads"] = serde_json::json!(7);
        let old: CollaborationAuditEntry = serde_json::from_value(old).unwrap();
        assert_eq!(old.coalesced_reads, Some(7));
        assert_eq!(old.conditional_unchanged, Some(true));
        assert_eq!(old.conditional_samples, None);
        assert_eq!(old.conditional_hits, None);
    }

    #[tokio::test]
    async fn appends_private_ndjson_without_message_body() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("collaboration-audit.ndjson");
        let log = CollaborationAuditLog::at_path(path.clone());
        log.append(entry()).await;

        let raw = tokio::fs::read_to_string(&path).await.unwrap();
        assert!(raw.contains("req_1"));
        assert!(!raw.contains("message body"));
        let loaded = load(&path).await.unwrap();
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded[0].operation, CollaborationAuditOperation::Send);
        assert_eq!(loaded[0].request_id.as_deref(), Some("req_1"));

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                tokio::fs::metadata(&path)
                    .await
                    .unwrap()
                    .permissions()
                    .mode()
                    & 0o777,
                0o600
            );
        }
    }

    #[tokio::test]
    async fn rotates_to_one_previous_generation_at_the_size_cap() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("collaboration-audit.ndjson");
        // One fixed entry: `at` is "now", and its encoded length varies.
        let fixed = entry();
        let line = encode_entry(&fixed).unwrap().len() as u64;
        // Room for two entries per generation.
        let log = CollaborationAuditLog::at_path_with_max_bytes(path.clone(), line * 2);
        for _ in 0..5 {
            log.append(fixed.clone()).await;
        }
        assert_eq!(load(&path).await.unwrap().len(), 1);
        assert_eq!(load(&rotated_path(&path)).await.unwrap().len(), 2);
        assert!(!dir.path().join("collaboration-audit.ndjson.1.1").exists());
    }

    #[tokio::test]
    async fn rotation_counts_a_preexisting_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("collaboration-audit.ndjson");
        let fixed = entry();
        let line = encode_entry(&fixed).unwrap().len();
        tokio::fs::write(&path, vec![b'x'; line * 2]).await.unwrap();
        let log = CollaborationAuditLog::at_path_with_max_bytes(path.clone(), line as u64 * 2);
        log.append(fixed).await;
        assert_eq!(load(&path).await.unwrap().len(), 1);
        assert!(rotated_path(&path).exists());
    }

    #[tokio::test]
    async fn zero_cap_never_rotates() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("collaboration-audit.ndjson");
        let log = CollaborationAuditLog::at_path_with_max_bytes(path.clone(), 0);
        for _ in 0..3 {
            log.append(entry()).await;
        }
        assert_eq!(load(&path).await.unwrap().len(), 3);
        assert!(!rotated_path(&path).exists());
    }
}
