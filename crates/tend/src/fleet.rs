//! Remote-host fleet model shared by tendd, the SSH relay, and clients.
//!
//! A fleet host is a physical machine. This is deliberately distinct from
//! [`crate::backend::HostKind`], whose historical name describes a local
//! multiplexer backend (tmux/rmux/zellij/herdr). Every remote target is keyed
//! by [`NodeId`] first, then by its backend endpoint and native topology ids.

use std::collections::{BTreeMap, HashSet};
use std::fmt;
use std::path::Path;
use std::str::FromStr;
use std::sync::Arc;
use std::time::Duration;

use base64::{engine::general_purpose::STANDARD as BASE64_STANDARD, Engine as _};
use serde::{Deserialize, Serialize};
use time::OffsetDateTime;
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncRead, AsyncReadExt};
use tokio::sync::{broadcast, mpsc, oneshot, RwLock};
use uuid::Uuid;

use crate::backend::{BackendCaps, HostKind};
use crate::collaboration::{CollaborationRequest, NewRequest, RequestStatus};
use crate::event::AgentState;
use crate::ipc::SendPromptOutcome;
use crate::state::{Agent, Transition};
use crate::tmux::layout::PaneGeometry;
use crate::tmux::{PaneInfo, SessionInfo};
use crate::topology::{PaneKey, WindowKey};
use crate::work_control::WorkCommandOutput;

mod chat;
mod snapshot_delta;
pub use chat::{ChatEvent, ChatRead};
pub use snapshot_delta::{
    as_received, DeltaItem, RemoteSnapshotDelta, SnapshotBases, SNAPSHOT_BASES,
};

/// This machine's name: `/etc/hostname`, then `$HOSTNAME`, then Windows'
/// `%COMPUTERNAME%`, then the operating system's own (`/proc/sys/kernel/hostname`, or
/// `gethostname` through sysinfo). A
/// macOS daemon under launchd has neither the file nor the variables.
#[must_use]
pub fn local_hostname() -> Option<String> {
    let named = |value: String| {
        let value = value.trim().to_string();
        (!value.is_empty()).then_some(value)
    };
    std::fs::read_to_string("/etc/hostname")
        .ok()
        .and_then(named)
        .or_else(|| std::env::var("HOSTNAME").ok().and_then(named))
        .or_else(|| std::env::var("COMPUTERNAME").ok().and_then(named))
        .or_else(|| os_hostname().and_then(named))
}

#[cfg(target_os = "linux")]
fn os_hostname() -> Option<String> {
    std::fs::read_to_string("/proc/sys/kernel/hostname").ok()
}

#[cfg(not(target_os = "linux"))]
fn os_hostname() -> Option<String> {
    sysinfo::System::host_name()
}

/// An id that is stable for one boot of this machine: the kernel's boot id
/// on Linux, the boot time on Windows. `None` where neither is readable.
#[must_use]
pub fn local_boot_id() -> Option<String> {
    let linux = std::fs::read_to_string("/proc/sys/kernel/random/boot_id")
        .ok()
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty());
    #[cfg(windows)]
    let linux = linux.or_else(|| Some(format!("boot-{}", sysinfo::System::boot_time())));
    linux
}

/// When this machine last started, or `None` where that cannot be read. The
/// wall clock can move it a little, so compare it with room to spare.
#[must_use]
pub fn local_boot_time() -> Option<time::OffsetDateTime> {
    #[cfg(target_os = "linux")]
    let seconds = std::fs::read_to_string("/proc/stat")
        .ok()?
        .lines()
        .find_map(|line| line.strip_prefix("btime "))?
        .trim()
        .parse::<i64>()
        .ok()?;
    #[cfg(not(target_os = "linux"))]
    let seconds = i64::try_from(sysinfo::System::boot_time()).ok()?;
    (seconds > 0)
        .then(|| time::OffsetDateTime::from_unix_timestamp(seconds).ok())
        .flatten()
}

pub const FLEET_PROTOCOL_VERSION: u32 = 1;
pub const FLEET_MIN_PROTOCOL_VERSION: u32 = 1;
/// Reserved inventory alias for the daemon's own physical node.
pub const LOCAL_HOST_ALIAS: &str = "local";
/// Truth-bearing labels populated by tendd for the controller node. Users may
/// add metadata alongside these keys but cannot override them.
pub const LOCAL_MANAGED_LABELS: &[&str] = &[
    "tend.io/local",
    "tend.io/transport",
    "kubernetes.io/hostname",
    "kubernetes.io/os",
    "kubernetes.io/arch",
];
pub const FLEET_MAX_FRAME_BYTES: usize = 8 * 1024 * 1024;
pub const FLEET_MAX_DIAGNOSTIC_BYTES: usize = 1024;
/// Keep each Fleet mailbox tab comfortably below the relay frame ceiling even
/// when every request carries maximum-sized text and artifact lists.
pub const FLEET_MAILBOX_REQUEST_LIMIT: usize = 32;
pub const FLEET_MAX_CAPTURE_BYTES: usize = 256 * 1024;
/// Relay capability: the remote node runs an allowlisted `tend work …` argv
/// with its own binary. A controller falls back to a one-shot OpenSSH
/// command for a relay that does not advertise it.
pub const FLEET_WORK_COMMAND_CAPABILITY: &str = "work_command";
/// The remote attach endpoint can fit a pane using its host's socket inventory.
pub const FLEET_ATTACH_FIT_CAPABILITY: &str = "attach_fit_v1";
pub const FLEET_MAILBOX_WATCH_CAPABILITY: &str = "mailbox_watch";
/// Relay capability: a claim changes at most [`FLEET_MAILBOX_REQUEST_LIMIT`]
/// requests. An older relay claims the whole inbox and then truncates the
/// reply, leaving the overflow claimed but never shown.
pub const FLEET_BOUNDED_CLAIM_CAPABILITY: &str = "collaboration_claim_bounded_v1";
/// Relay capability: the relay takes [`RelayRequest::SendKeys`]. An older
/// relay cannot read the request and answers without its id, so the
/// controller refuses before sending instead of waiting out a timeout.
pub const FLEET_SEND_KEYS_CAPABILITY: &str = "send_keys_v1";
/// The relay accepts Space to reconcile a checkbox selection in one batch.
pub const FLEET_MULTISELECT_CAPABILITY: &str = "multiselect_keys_v1";
/// Relay capability: the relay answers [`RelayRequest::WorktreeInventory`].
pub const FLEET_WORKTREE_INVENTORY_CAPABILITY: &str = "worktree_inventory_v1";
/// Relay capability: the relay applies [`RelayRequest::WorktreeChange`].
pub const FLEET_WORKTREE_CHANGE_CAPABILITY: &str = "worktree_change_v1";
/// Relay capability: the relay answers [`RelayRequest::ServerInventory`].
pub const FLEET_SERVER_INVENTORY_CAPABILITY: &str = "server_inventory_v1";
/// Relay capability: the relay answers [`RelayRequest::DecisionQueue`] with
/// its host's whole decision queue, read as the operator console.
pub const FLEET_DECISION_QUEUE_CAPABILITY: &str = "fleet_decision_queue_v1";
/// Relay capability: the relay applies [`RelayRequest::ReviewDispose`] to
/// one of its host's review items, exactly or not at all.
pub const FLEET_REVIEW_DISPOSE_CAPABILITY: &str = "fleet_review_dispose_v1";
/// Relay capability (`decision_submission_v1` over Fleet): the relay
/// applies [`RelayRequest::DecisionAnswer`], and a [`FleetReviewDispose`]'s
/// `generation` and `submission`, in its host's own store transaction.
pub const FLEET_DECISION_SUBMISSION_CAPABILITY: &str = "fleet_decision_submission_v1";
/// Relay capability: the relay answers [`RelayRequest::DecisionHistory`]
/// with its host's past decisions, read as the operator console.
pub const FLEET_DECISION_HISTORY_CAPABILITY: &str = "fleet_decision_history_v1";
/// Relay capability: [`RelayRequest::DecisionQueue`] takes `external` and
/// [`RelayRequest::DecisionHistory`] takes `hide_external`, and passes them
/// to its host's daemon, so a paired device's read of that host leaves
/// external participants' cards out at the source. The controller sends
/// them only to a relay that advertises this; for any other it strips those
/// cards after the read (they can then still take page slots there).
pub const FLEET_DECISION_EXTERNAL_FILTER_CAPABILITY: &str = "fleet_decision_external_filter_v1";
/// Relay capability: [`RelayRequest::DecisionQueue`] takes `external:
/// "ordinary"` and passes it to its host's daemon
/// ([`crate::decision_queue::DECISION_ORDINARY_CAPABILITY`]), so the
/// operator's board reads that host's ordinary cards without external ones
/// taking page slots. Advertised only over such a daemon; the controller
/// sends `ordinary` only to a relay that advertises this, and reads any
/// other host as before.
pub const FLEET_DECISION_ORDINARY_CAPABILITY: &str = "fleet_decision_ordinary_v1";
/// Relay capability: the relay answers [`RelayRequest::DecisionQueues`]. It
/// says nothing about the filters: each read in a batch still needs the
/// capabilities its own [`RelayRequest::DecisionQueue`] would.
pub const FLEET_DECISION_BATCH_CAPABILITY: &str = "fleet_decision_batch_v1";
/// Relay capability: its daemon redacts the device reads it answers and
/// classifies their text at the source
/// ([`crate::collaboration::redact::DEVICE_REDACTION_CAPABILITY`]).
/// Advertised only over such a daemon. A paired device reads a host's
/// decisions, history and Older titles only from a relay with this and
/// [`FLEET_DECISION_EXTERNAL_FILTER_CAPABILITY`] in its live hello; the
/// Fleet manager refuses a device-flagged read to any other at dispatch.
pub const FLEET_DEVICE_REDACTION_CAPABILITY: &str = "fleet_device_redaction_v3";
/// Relay capability: a paired device's decisions are safe to send to this
/// host. Its relay answers [`RelayRequest::CollaborationGet`] with `peek`
/// without marking a reply read, and its daemon reads a relayed device
/// decision (`via_fleet.surface: "ios"`) on an external participant's card
/// as an unknown id ([`crate::decision_queue::DEVICE_DECISIONS_CAPABILITY`]).
/// The controller sends a device's answer, Seen, Keep, Close all and
/// receipt check only to a host that advertises it, and answers a device as
/// for an unknown id otherwise.
pub const FLEET_DEVICE_DECISIONS_CAPABILITY: &str = "fleet_device_decisions_v2";
/// How a Fleet manager's refusal of a device decision to a relay without
/// [`FLEET_DEVICE_DECISIONS_CAPABILITY`] begins.
pub const DEVICE_DECISION_REFUSED: &str = "device decision refused";
/// Relay capability: [`RelayRequest::DecisionHistory`] takes
/// `include_closures` and passes it to its host's daemon.
pub const FLEET_DECISION_HISTORY_CLOSURES_CAPABILITY: &str = "fleet_decision_history_closures_v1";
/// Relay capability: the relay applies [`RelayRequest::DecisionKeep`] on its
/// host, whose daemon folds unanswerable questions (`subject_check_v1`).
pub const FLEET_DECISION_UNANSWERABLE_CAPABILITY: &str = "fleet_decision_unanswerable_v1";
/// Relay capability: the relay applies
/// [`RelayRequest::DecisionCloseUnanswerable`], advertised only while its
/// host's `[review] close_unanswerable` is on (`close_unanswerable_v1`).
pub const FLEET_CLOSE_UNANSWERABLE_CAPABILITY: &str = "fleet_close_unanswerable_v1";
/// The relay carries Older requests bound to the owning daemon's node ID.
pub const FLEET_DECISION_OLDER_CAPABILITY: &str = "fleet_decision_older_v2";
/// Relay capability: the relay applies [`RelayRequest::DecisionSeen`] on
/// its host, whose daemon records Seen on an FYI
/// ([`crate::collaboration::fyi::FYI_CAPABILITY`]).
pub const FLEET_DECISION_SEEN_CAPABILITY: &str = "fleet_decision_seen_v1";
/// The relay (and, in a daemon's own hello, the controller) carries
/// `SendPrompt.force` end to end and enforces it through the destination
/// daemon's guarded `send_prompt`. Distinct from the local
/// `send_prompt_state_gate_v1`, which older controllers already had.
pub const FLEET_SEND_PROMPT_GATE_CAPABILITY: &str = "fleet_send_prompt_gate_v1";
/// The relay (and a daemon's own hello) honours `CollaborationSend.session`:
/// the request is addressed to that exact agent session, so a pane whose
/// session was replaced refuses it instead of handing it to the successor.
pub const FLEET_COLLABORATION_SESSION_CAPABILITY: &str = "fleet_collaboration_session_v1";
/// Relay capability: the relay applies [`RelayRequest::CollaborationCancel`]
/// on its host, whose daemon checks it was sent from the named node
/// ([`crate::collaboration::sender_cancel::SENDER_CANCEL_CAPABILITY`]).
pub const FLEET_SENDER_CANCEL_CAPABILITY: &str = "fleet_sender_cancel_v1";
/// Relay capability: every change to the host's decisions, reviews included,
/// arrives as a [`RelayFrame::Keepalive`] with an opaque `mailbox_revision`.
/// Holds for one connection: a relay that loses the daemon stream behind it
/// sends [`RelayFrame::ResyncRequired`], and only a new `hello` claims it again.
///
/// Not in [`FLEET_CAPABILITIES`], which a controller also lists for its own
/// host: only a relay that already holds the daemon stream adds it.
pub const FLEET_DECISION_EVENTS_CAPABILITY: &str = "fleet_decision_events_v1";
pub const FLEET_CAPABILITIES: &[&str] = &[
    FLEET_SENDER_CANCEL_CAPABILITY,
    "snapshot_watch",
    "capture",
    "window_capture",
    "send_prompt",
    FLEET_SEND_PROMPT_GATE_CAPABILITY,
    "collaboration",
    FLEET_COLLABORATION_SESSION_CAPABILITY,
    "collaboration_get",
    "collaboration_dispatch_v1",
    crate::collaboration::TASK_CONTRACT_CAPABILITY,
    "collaboration_update",
    FLEET_MAILBOX_WATCH_CAPABILITY,
    FLEET_BOUNDED_CLAIM_CAPABILITY,
    "exact_pane_ref",
    "labels_v1",
    "orchestration_v1",
    "raw_capture_base64",
    FLEET_WORK_COMMAND_CAPABILITY,
    FLEET_ATTACH_FIT_CAPABILITY,
    FLEET_SEND_KEYS_CAPABILITY,
    FLEET_MULTISELECT_CAPABILITY,
    FLEET_WORKTREE_INVENTORY_CAPABILITY,
    FLEET_WORKTREE_CHANGE_CAPABILITY,
    FLEET_SERVER_INVENTORY_CAPABILITY,
    FLEET_DECISION_QUEUE_CAPABILITY,
    FLEET_REVIEW_DISPOSE_CAPABILITY,
    crate::task_control::FINISH_CAPABILITY,
    FLEET_DECISION_SUBMISSION_CAPABILITY,
    crate::decision::SUBMISSION_CHECK_CAPABILITY,
    crate::collaboration::start_failed::START_RECOVERY_CAPABILITY,
    crate::review_evidence::CAPABILITY,
    FLEET_DECISION_HISTORY_CAPABILITY,
    FLEET_DECISION_HISTORY_CLOSURES_CAPABILITY,
    FLEET_DECISION_EXTERNAL_FILTER_CAPABILITY,
    FLEET_DECISION_ORDINARY_CAPABILITY,
    FLEET_DECISION_BATCH_CAPABILITY,
    FLEET_DEVICE_REDACTION_CAPABILITY,
    FLEET_DEVICE_DECISIONS_CAPABILITY,
    FLEET_AGENT_PUBLIC_VIEW_CAPABILITY,
    FLEET_SNAPSHOT_DELTA_CAPABILITY,
    FLEET_DECISION_UNANSWERABLE_CAPABILITY,
    FLEET_CLOSE_UNANSWERABLE_CAPABILITY,
    FLEET_DECISION_SEEN_CAPABILITY,
    FLEET_DECISION_OLDER_CAPABILITY,
    crate::collaboration::outside::CAPABILITY,
    crate::owner_attestation::FLEET_FOLLOWUP_CAPABILITY,
    crate::owner_attestation::FLEET_APPROVAL_CAPABILITY,
    crate::owner_attestation::person::FLEET_CAPABILITY,
];

/// Read one UTF-8 line without allowing a peer that withholds `\n` to grow
/// memory past `limit`. The terminator is retained, matching `read_line`.
///
/// Not cancel safe: a dropped call loses the bytes it consumed. Use
/// [`read_bounded_line_resumable`] in a `select!` loop.
pub async fn read_bounded_line<R>(
    reader: &mut R,
    line: &mut String,
    limit: usize,
) -> std::io::Result<usize>
where
    R: AsyncBufRead + Unpin,
{
    read_bounded_line_resumable(reader, &mut Vec::new(), line, limit).await
}

/// [`read_bounded_line`] that is cancel safe: the bytes of an unfinished line
/// stay in `bytes`, and the next call with the same buffer continues it.
/// `limit` covers the whole line, however many calls it takes. `line` is
/// written, and `bytes` emptied, only once the line is complete.
pub async fn read_bounded_line_resumable<R>(
    reader: &mut R,
    bytes: &mut Vec<u8>,
    line: &mut String,
    limit: usize,
) -> std::io::Result<usize>
where
    R: AsyncBufRead + Unpin,
{
    loop {
        // The only await: nothing is consumed before it is kept in `bytes`.
        let available = reader.fill_buf().await?;
        if available.is_empty() {
            if bytes.is_empty() {
                return Ok(0);
            }
            break;
        }
        let take = available
            .iter()
            .position(|byte| *byte == b'\n')
            .map_or(available.len(), |position| position + 1);
        if bytes.len().saturating_add(take) > limit {
            return Err(std::io::Error::other(format!(
                "fleet frame exceeds {limit} bytes"
            )));
        }
        bytes.extend_from_slice(&available[..take]);
        reader.consume(take);
        if bytes.last() == Some(&b'\n') {
            break;
        }
    }
    *line = String::from_utf8(std::mem::take(bytes))
        .map_err(|error| std::io::Error::new(std::io::ErrorKind::InvalidData, error))?;
    Ok(line.len())
}

/// Drain a stream to EOF so the child process cannot block on a full pipe,
/// retaining at most `limit` bytes for diagnostics.
pub async fn drain_bounded<R>(reader: &mut R, limit: usize) -> std::io::Result<Vec<u8>>
where
    R: AsyncRead + Unpin,
{
    let mut retained = Vec::with_capacity(limit.min(4096));
    let mut chunk = [0_u8; 4096];
    loop {
        let read = reader.read(&mut chunk).await?;
        if read == 0 {
            break;
        }
        let remaining = limit.saturating_sub(retained.len());
        retained.extend_from_slice(&chunk[..read.min(remaining)]);
    }
    Ok(retained)
}

/// Remove terminal control sequences from data that may originate on a
/// compromised remote node before rendering it in a trusted terminal.
#[must_use]
pub fn sanitize_terminal_text(value: &str) -> String {
    #[derive(Clone, Copy)]
    enum Escape {
        Text,
        Esc,
        Csi,
        Osc,
        OscEsc,
    }
    let mut state = Escape::Text;
    let mut output = String::with_capacity(value.len());
    for character in value.chars() {
        state = match state {
            Escape::Text if character == '\u{1b}' => Escape::Esc,
            Escape::Text => {
                if !character.is_control() || matches!(character, '\n' | '\t') {
                    output.push(character);
                }
                Escape::Text
            }
            Escape::Esc if character == '[' => Escape::Csi,
            Escape::Esc if character == ']' => Escape::Osc,
            Escape::Esc => Escape::Text,
            Escape::Csi if ('@'..='~').contains(&character) => Escape::Text,
            Escape::Csi => Escape::Csi,
            Escape::Osc if character == '\u{7}' => Escape::Text,
            Escape::Osc if character == '\u{1b}' => Escape::OscEsc,
            Escape::OscEsc if character == '\\' => Escape::Text,
            Escape::Osc | Escape::OscEsc => Escape::Osc,
        };
    }
    output
}

/// Sanitize and retain only the newest bounded portion of a terminal capture.
#[must_use]
pub fn sanitize_capture_text(value: String) -> String {
    let mut text = sanitize_terminal_text(&value);
    if text.len() <= FLEET_MAX_CAPTURE_BYTES {
        return text;
    }
    let mut start = text.len() - FLEET_MAX_CAPTURE_BYTES;
    while !text.is_char_boundary(start) {
        start += 1;
    }
    text.drain(..start);
    text
}

/// Encode the newest bounded portion of a pane capture without interpreting
/// terminal control sequences. Base64 keeps hostile CSI/OSC bytes inert while
/// an authorized UI can still expose an escaped diagnostic view.
#[must_use]
pub fn raw_capture_base64(value: &str) -> String {
    let mut start = value.len().saturating_sub(FLEET_MAX_CAPTURE_BYTES);
    while !value.is_char_boundary(start) {
        start += 1;
    }
    BASE64_STANDARD.encode(&value.as_bytes()[start..])
}

/// Revalidate an untrusted relay's raw capture and reapply the byte bound.
/// Invalid base64 is dropped instead of being forwarded to a UI.
#[must_use]
pub fn sanitize_raw_capture_base64(value: String) -> Option<String> {
    let decoded = BASE64_STANDARD.decode(value).ok()?;
    let start = decoded.len().saturating_sub(FLEET_MAX_CAPTURE_BYTES);
    Some(BASE64_STANDARD.encode(&decoded[start..]))
}

/// Durable UUID belonging to a physical machine.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct NodeId(String);

impl NodeId {
    #[must_use]
    pub fn generate() -> Self {
        Self(Uuid::new_v4().to_string())
    }

    pub fn parse(value: impl Into<String>) -> Result<Self, String> {
        let value = value.into();
        Uuid::parse_str(&value).map_err(|error| format!("invalid node id: {error}"))?;
        Ok(Self(value))
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for NodeId {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(formatter)
    }
}

impl FromStr for NodeId {
    type Err = String;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        Self::parse(value)
    }
}

/// Read a node id, or atomically create an owner-only identity file.
pub fn load_or_create_node_id(path: &Path) -> std::io::Result<NodeId> {
    match std::fs::read_to_string(path) {
        Ok(value) => NodeId::parse(value.trim()).map_err(std::io::Error::other),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            if let Some(parent) = path
                .parent()
                .filter(|parent| !parent.as_os_str().is_empty())
            {
                std::fs::create_dir_all(parent)?;
            }
            let generated = NodeId::generate();
            let mut options = std::fs::OpenOptions::new();
            options.write(true).create_new(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                options.mode(0o600);
            }
            match options.open(path) {
                Ok(mut file) => {
                    use std::io::Write as _;
                    writeln!(file, "{generated}")?;
                    file.sync_all()?;
                    Ok(generated)
                }
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                    let value = std::fs::read_to_string(path)?;
                    NodeId::parse(value.trim()).map_err(std::io::Error::other)
                }
                Err(error) => Err(error),
            }
        }
        Err(error) => Err(error),
    }
}

/// Per-host authorization at the central manager.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HostAccessMode {
    #[default]
    Observe,
    Control,
}

/// Complete collision-free pane address across physical nodes and local
/// multiplexer endpoints.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GlobalPaneRef {
    pub node_id: NodeId,
    pub pane: PaneKey,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_session_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FleetCapturedWindowPane {
    pub geometry: PaneGeometry,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FleetWindowCapture {
    pub window: WindowKey,
    pub panes: Vec<FleetCapturedWindowPane>,
    pub zoomed: bool,
    #[serde(with = "time::serde::rfc3339")]
    pub observed_at: OffsetDateTime,
}

/// Serializable subset of backend capabilities advertised by a relay.
#[allow(clippy::struct_excessive_bools)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FleetBackendInfo {
    pub kind: HostKind,
    pub current_command: bool,
    pub pane_pid_map: bool,
    pub capture_pane: bool,
    pub focus_pane: bool,
    pub send_text: bool,
}

impl FleetBackendInfo {
    #[must_use]
    pub fn new(kind: HostKind, caps: BackendCaps) -> Self {
        Self {
            kind,
            current_command: caps.current_command,
            pane_pid_map: caps.pane_pid_map,
            capture_pane: caps.capture_pane,
            focus_pane: caps.focus_pane,
            send_text: caps.send_text,
        }
    }
}

/// One coherent remote observation. Detailed terminal contents and retained
/// prompt history are intentionally absent; callers fetch a selected capture
/// on demand instead of centralizing every PTY.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RemoteSnapshot {
    pub revision: u64,
    #[serde(with = "time::serde::rfc3339")]
    pub observed_at: OffsetDateTime,
    pub agents: Vec<Agent>,
    pub panes: Vec<PaneInfo>,
    pub sessions: Vec<SessionInfo>,
    pub backends: Vec<FleetBackendInfo>,
    /// The host's own durable Runs: each names a
    /// Work whose record that host's tendd holds, so a client knows the
    /// owning host after every pane of the task is gone. Empty from an
    /// older relay.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pipeline_runs: Vec<crate::pipeline_run::PipelineRun>,
    /// Tasks whose Work record this host holds and whose result was
    /// accepted lately ([`accepted_tasks`]): the owner of a task started
    /// without a Run (`tend new`, Start a task) after its panes are gone.
    /// Empty from an older relay.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub owned_tasks: Vec<crate::work::WorkIdentity>,
    /// Local-only observations used by Home project triage.
    #[serde(
        default,
        skip_serializing_if = "crate::home_board::ProjectObservation::is_empty"
    )]
    pub projects: crate::home_board::ProjectObservation,
}

/// `hello` capability: every agent record the relay sends (its snapshot's
/// and each transition's) carries, inside the record, the fields of that
/// record a reader other than the operator never gets
/// ([`crate::state::Agent::public_omit`], classified by that host's own
/// tendd from that record: its external wake prompts and any field naming
/// one of its external rows). Advertised only over a daemon with
/// [`crate::collaboration::AGENT_PUBLIC_VIEW_CAPABILITY`].
pub const FLEET_AGENT_PUBLIC_VIEW_CAPABILITY: &str = "fleet_agent_public_view_v1";

/// `hello` capability: a `snapshot` request with `delta` gets a token with
/// its snapshot, and one that also names a `basis` this relay process sent
/// may be answered with a `snapshot_delta` frame: only the list items that
/// changed since that snapshot ([`RemoteSnapshotDelta`]). A controller polls
/// the whole snapshot every `refresh_secs`; on a busy host that is hundreds
/// of kilobytes, nearly all of it unchanged.
pub const FLEET_SNAPSHOT_DELTA_CAPABILITY: &str = "fleet_snapshot_delta_v1";

/// The fields of a Fleet host's agent row that carry no text an agent or a
/// participant wrote: what a reader other than the operator gets of an agent
/// on a host that does not classify its own ([`public_remote_agents`]).
const STRUCTURAL_AGENT_FIELDS: &[&str] = &[
    "kind",
    "agent_session_id",
    "surface",
    "pane",
    "tmux_socket",
    "tmux_session",
    "cwd",
    "pid",
    "state",
    "model",
    "context_used_pct",
    "last_input",
    "background",
    "rate_limited_until",
    "rate_limit_scope",
    "started_at",
    "last_activity_at",
    "state_entered_at",
    "last_event_at",
    "last_prompt_at",
    "last_response_at",
    "working_unverified_since",
];

/// `agent` with only [`STRUCTURAL_AGENT_FIELDS`]: no text an agent or a
/// participant wrote.
#[must_use]
pub fn structural_agent(agent: &serde_json::Value) -> serde_json::Value {
    let mut row = agent.clone();
    if let Some(fields) = row.as_object_mut() {
        keep_structural(fields);
    }
    row
}

fn keep_structural(row: &mut serde_json::Map<String, serde_json::Value>) {
    row.retain(|field, _| STRUCTURAL_AGENT_FIELDS.contains(&field.as_str()));
    for (field, known) in [
        ("last_input", crate::state::LAST_INPUT_FIELDS),
        ("background", crate::state::BACKGROUND_FIELDS),
    ] {
        let Some(value) = row.get_mut(field) else {
            continue;
        };
        match value.as_object_mut() {
            Some(fields) => fields.retain(|field, _| known.contains(&field.as_str())),
            None => *value = serde_json::Value::Null,
        }
    }
}

/// A serialized Fleet snapshot (its `hosts`), or one host, as a reader other
/// than the operator gets its other hosts' agents: from a host that
/// classifies its own ([`FLEET_AGENT_PUBLIC_VIEW_CAPABILITY`]), each agent
/// without the fields its own record lists
/// ([`crate::state::Agent::public_omit`]); a record that carries no list of
/// its own, or any agent from another host, without any free text
/// ([`STRUCTURAL_AGENT_FIELDS`] only). No list ever applies to a record but
/// the one carrying it. This host's own row is left to its own scrub. The
/// lists are taken out either way.
pub fn public_remote_agents(value: &mut serde_json::Value) {
    if let Some(hosts) = value
        .get_mut("hosts")
        .and_then(serde_json::Value::as_array_mut)
    {
        hosts.iter_mut().for_each(public_remote_agents);
        return;
    }
    let Some(host) = value.as_object_mut() else {
        return;
    };
    let capable = host
        .get("capabilities")
        .and_then(serde_json::Value::as_array)
        .is_some_and(|caps| {
            caps.iter()
                .any(|c| c.as_str() == Some(FLEET_AGENT_PUBLIC_VIEW_CAPABILITY))
        });
    let local = host.get("local") == Some(&serde_json::Value::Bool(true));
    let Some(remote) = host
        .get_mut("remote")
        .and_then(serde_json::Value::as_object_mut)
    else {
        return;
    };
    for agent in remote
        .get_mut("agents")
        .and_then(serde_json::Value::as_array_mut)
        .into_iter()
        .flatten()
    {
        let Some(row) = agent.as_object_mut() else {
            continue;
        };
        let listed = row.remove("public_omit");
        if local {
            continue;
        }
        match listed.as_ref().and_then(serde_json::Value::as_array) {
            Some(fields) if capable => {
                for field in fields.iter().filter_map(serde_json::Value::as_str) {
                    row.remove(field);
                }
            }
            _ => keep_structural(row),
        }
    }
}

/// How long an accepted task stays in [`RemoteSnapshot::owned_tasks`]:
/// Home's "Earlier" cut for finished units.
pub const OWNED_TASK_WINDOW: time::Duration = time::Duration::days(7);

/// The tasks among `records` a client may still finish here: started as a
/// task (a recorded checkout), accepted (stage Done), and changed within
/// [`OWNED_TASK_WINDOW`] of `now`.
#[must_use]
pub fn accepted_tasks(
    records: &[crate::work::WorkRecord],
    now: OffsetDateTime,
) -> Vec<crate::work::WorkIdentity> {
    records
        .iter()
        .filter(|record| {
            record.metadata.stage == crate::work::WorkStage::Done
                && record
                    .plan
                    .as_ref()
                    .is_some_and(|plan| plan.checkout.is_some())
                && now - record.metadata.updated_at <= OWNED_TASK_WINDOW
        })
        .map(|record| record.identity.clone())
        .collect()
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FleetHostState {
    Disabled,
    #[default]
    Connecting,
    Online,
    Degraded,
    Offline,
    AuthFailed,
    VersionSkew,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FleetHostSnapshot {
    pub alias: String,
    /// True for the controller node itself. The local node is always present
    /// and never traverses SSH, even when remote Fleet connections are
    /// disabled.
    #[serde(default)]
    pub local: bool,
    pub ssh_target: String,
    pub labels: BTreeMap<String, String>,
    pub annotations: BTreeMap<String, String>,
    pub mode: HostAccessMode,
    pub state: FleetHostState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub node_id: Option<NodeId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hostname: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub os: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub arch: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tend_version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub protocol: Option<u32>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub capabilities: Vec<String>,
    /// [`RelayHello::trusted_hubs`] from the host's last hello.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub trusted_hubs: Vec<NodeId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub daemon_generation: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub boot_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub latency_ms: Option<u64>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "time::serde::rfc3339::option"
    )]
    pub last_seen_at: Option<OffsetDateTime>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "time::serde::rfc3339::option"
    )]
    pub received_at: Option<OffsetDateTime>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote: Option<RemoteSnapshot>,
}

impl FleetHostSnapshot {
    #[must_use]
    pub fn agent_count(&self) -> usize {
        self.remote.as_ref().map_or(0, |remote| remote.agents.len())
    }

    #[must_use]
    pub fn pane_count(&self) -> usize {
        // Physical panes: a grouped session lists each once per `~view~`.
        self.remote.as_ref().map_or(0, |remote| {
            crate::tmux::canonical_panes(&remote.panes).len()
        })
    }

    #[must_use]
    pub fn needs_attention(&self) -> usize {
        self.remote.as_ref().map_or(0, |remote| {
            remote
                .agents
                .iter()
                .filter(|agent| {
                    matches!(
                        agent.state,
                        AgentState::WaitingInput | AgentState::WaitingChoice | AgentState::Error
                    )
                })
                .count()
        })
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FleetSnapshot {
    #[serde(with = "time::serde::rfc3339")]
    pub generated_at: OffsetDateTime,
    pub hosts: Vec<FleetHostSnapshot>,
}

impl FleetSnapshot {
    #[must_use]
    pub fn select(mut self, selector: Option<&LabelSelector>) -> Self {
        if let Some(selector) = selector {
            self.hosts.retain(|host| selector.matches(&host.labels));
        }
        self
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RelayHello {
    pub fleet_protocol: u32,
    pub min_fleet_protocol: u32,
    pub node_id: NodeId,
    pub hostname: String,
    pub os: String,
    pub arch: String,
    pub tend_version: String,
    pub capabilities: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub daemon_generation: Option<u64>,
    pub boot_id: String,
    pub backends: Vec<FleetBackendInfo>,
    #[serde(with = "time::serde::rfc3339")]
    pub server_time: OffsetDateTime,
    /// The Fleet hubs this host accepts owner attestations from
    /// (`trusted-hubs.json`), so a hub sends an attested follow-up only
    /// where it would be verified. Public: node ids, no keys.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub trusted_hubs: Vec<NodeId>,
}

/// One queue read of a [`RelayRequest::DecisionQueues`]: a
/// [`RelayRequest::DecisionQueue`] with its own id and token.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DecisionQueueBatchRead {
    pub request_id: String,
    pub limit: usize,
    /// Always written, and never `include` ([`validate_decision_batch`]).
    pub external: crate::collaboration::ExternalCards,
    /// As for [`RelayRequest::DecisionQueue`], for this read's filter only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub if_unchanged: Option<String>,
}

/// The answer to one [`DecisionQueueBatchRead`], named by its `request_id`.
/// One read's error leaves the others' results standing.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DecisionQueueBatchResult {
    pub request_id: String,
    pub external: crate::collaboration::ExternalCards,
    /// `{"Ok": result}` or `{"Err": message}` on the wire.
    pub result: Result<Box<FleetCommandResult>, String>,
}

/// Check a [`RelayRequest::DecisionQueues`]: two or three reads with unique,
/// nonempty ids, one shared limit and distinct filters other than `Include`,
/// under the first read's id.
///
/// # Errors
///
/// Says which rule the batch breaks.
pub fn validate_decision_batch(
    request_id: &str,
    reads: &[DecisionQueueBatchRead],
) -> Result<(), String> {
    if !(2..=3).contains(&reads.len()) {
        return Err(format!(
            "a decision batch takes 2 or 3 reads, not {}",
            reads.len()
        ));
    }
    if reads[0].request_id != request_id {
        return Err("a decision batch must carry its first read's request id".into());
    }
    for (index, read) in reads.iter().enumerate() {
        let earlier = &reads[..index];
        if read.request_id.is_empty() {
            return Err("a decision batch read has an empty request id".into());
        }
        if read.external.is_include() {
            return Err("a decision batch read cannot use the include filter".into());
        }
        if read.limit != reads[0].limit {
            return Err("decision batch reads must share one limit".into());
        }
        if earlier.iter().any(|e| e.request_id == read.request_id) {
            return Err("decision batch reads must have unique request ids".into());
        }
        if earlier.iter().any(|e| e.external == read.external) {
            return Err("decision batch reads must have distinct filters".into());
        }
    }
    Ok(())
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum RelayRequest {
    Snapshot {
        request_id: String,
        /// The controller takes [`RelayFrame::SnapshotDelta`] and tokens
        /// ([`FLEET_SNAPSHOT_DELTA_CAPABILITY`]); absent from older ones.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        delta: bool,
        /// The token of the newest snapshot the controller holds from this
        /// connection, for the relay to answer with the changes from it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        basis: Option<String>,
    },
    Ping {
        request_id: String,
    },
    Capture {
        request_id: String,
        pane: PaneKey,
        /// A paired device's read: the relay answers it only over a daemon
        /// with [`crate::collaboration::redact::DEVICE_REDACTION_CAPABILITY`]
        /// on that very connection, redacted with that host's external row
        /// ids ([`FLEET_DEVICE_REDACTION_CAPABILITY`]). Never sent as `false`.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        device: bool,
    },
    CaptureWindow {
        request_id: String,
        window: WindowKey,
    },
    SendPrompt {
        request_id: String,
        pane: PaneKey,
        text: String,
        submit: bool,
        /// Who asked for it; absent from older controllers.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        origin: Option<crate::PromptOrigin>,
        /// `send_prompt_state_gate_v1`: `Some(false)` refuses unless the
        /// pane's agent is Idle; absent from older controllers (no gate).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        force: Option<bool>,
    },
    /// Navigation keys for a choice dialog, sent as raw key bytes.
    SendKeys {
        request_id: String,
        pane: PaneKey,
        keys: Vec<FleetKey>,
    },
    /// The relay host's receipted worktrees; read-only.
    WorktreeInventory {
        request_id: String,
    },
    /// Set aside, restore or delete some of the relay host's worktrees.
    WorktreeChange {
        request_id: String,
        change: crate::worktree_change::ChangeRequest,
    },
    /// The relay host's TCP listeners associated with tend; read-only.
    ServerInventory {
        request_id: String,
    },
    /// The relay host's decision queue as its operator sees it; read-only.
    DecisionQueue {
        request_id: String,
        limit: usize,
        /// The token of the queue the controller already holds: a relay
        /// that still reads the same queue answers `decision_queue_unchanged`
        /// without it. An older relay ignores this and sends the queue.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        if_unchanged: Option<String>,
        /// [`FLEET_DECISION_EXTERNAL_FILTER_CAPABILITY`] (`ordinary`:
        /// [`FLEET_DECISION_ORDINARY_CAPABILITY`]); never sent as
        /// `include`, so an older relay sees the request it knows.
        #[serde(
            default,
            skip_serializing_if = "crate::collaboration::ExternalCards::is_include"
        )]
        external: crate::collaboration::ExternalCards,
    },
    /// Several filters' reads of the relay host's decision queue at once
    /// ([`FLEET_DECISION_BATCH_CAPABILITY`]); read-only. `request_id` is the
    /// first read's; both ends check [`validate_decision_batch`].
    DecisionQueues {
        request_id: String,
        reads: Vec<DecisionQueueBatchRead>,
    },
    /// Read the diff bound to one of the relay host's review items.
    ReviewEvidenceDiff {
        request_id: String,
        review_id: String,
    },
    ReviewSubmissionCheck {
        request_id: String,
        check: crate::decision::ReviewSubmissionCheck,
        /// A paired device's read: the relay answers it only over a daemon
        /// with [`crate::collaboration::redact::DEVICE_REDACTION_CAPABILITY`]
        /// on that very connection, redacted with that host's external row
        /// ids ([`FLEET_DEVICE_REDACTION_CAPABILITY`]). Never sent as `false`.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        device: bool,
    },
    StartRecovery {
        request_id: String,
        recovery: crate::collaboration::start_failed::StartRecovery,
        target: NodeId,
    },
    TaskFinish {
        request_id: String,
        request: crate::task_control::FinishRequest,
        target: NodeId,
    },
    /// Decide one of the relay host's review items as the operator.
    ReviewDispose {
        request_id: String,
        dispose: FleetReviewDispose,
    },
    /// Keep one of the relay host's unanswerable questions, as its operator.
    DecisionKeep {
        request_id: String,
        keep: FleetDecisionKeep,
    },
    /// Close the relay host's unanswerable questions on this list, as its
    /// operator.
    DecisionOutside {
        request_id: String,
        action: crate::collaboration::outside::OnHost,
    },
    DecisionOlder {
        request_id: String,
        action: crate::collaboration::older::OnHost,
    },
    DecisionCloseUnanswerable {
        request_id: String,
        close: FleetCloseUnanswerable,
    },
    /// Record that the person saw one of the relay host's FYIs.
    DecisionSeen {
        request_id: String,
        seen: FleetDecisionSeen,
    },
    /// The relay host's past decisions as its operator sees them; read-only.
    DecisionHistory {
        request_id: String,
        limit: usize,
        /// `fleet_decision_history_closures_v1`; never sent as `false`, so
        /// an older relay sees the request it knows.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        include_closures: bool,
        /// [`FLEET_DECISION_EXTERNAL_FILTER_CAPABILITY`]; never sent as
        /// `false`.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        hide_external: bool,
    },
    CollaborationSend {
        request_id: String,
        pane: PaneKey,
        request: Box<NewRequest>,
        /// [`FLEET_COLLABORATION_SESSION_CAPABILITY`]: address exactly this
        /// agent session (`session:<id>`) instead of whoever holds `pane`,
        /// so a session replaced in that pane is refused, never reached.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        session: Option<String>,
    },
    CollaborationSendContract {
        request_id: String,
        pane: PaneKey,
        request: Box<NewRequest>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        session: Option<String>,
    },
    /// [`crate::owner_attestation::FLEET_FOLLOWUP_CAPABILITY`]: a paired
    /// device's follow-up as its hub signed it; the host's daemon verifies
    /// it and builds the request.
    CollaborationFollowupAttested {
        request_id: String,
        pane: PaneKey,
        input: crate::owner_attestation::FollowupInput,
        attestation: crate::owner_attestation::Attestation,
    },
    /// [`crate::owner_attestation::FLEET_APPROVAL_CAPABILITY`]: a paired
    /// device's approval decision as its hub signed it; the host's daemon
    /// verifies it and records it.
    DecisionApprovalAttested {
        request_id: String,
        input: crate::owner_attestation::ApprovalInput,
        attestation: crate::owner_attestation::Attestation,
    },
    /// [`crate::owner_attestation::person::FLEET_CAPABILITY`]: a person's
    /// Seen or "waiting outside" as the hub signed it. `action` is the exact
    /// text signed; the host's daemon verifies and parses it.
    PersonCleanupAttested {
        request_id: String,
        action: String,
        attestation: crate::owner_attestation::Attestation,
    },
    CollaborationMailbox {
        request_id: String,
        pane: PaneKey,
        /// Console-only reads do not require this pane to host an agent.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        operator_only: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        if_unchanged: Option<String>,
    },
    CollaborationGet {
        request_id: String,
        pane: PaneKey,
        collaboration_request_id: String,
        /// As for [`FleetOperation::CollaborationGet`].
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        peek: bool,
        /// A paired device's read: the relay answers it only over a daemon
        /// with [`crate::collaboration::redact::DEVICE_REDACTION_CAPABILITY`]
        /// on that very connection, redacted with that host's external row
        /// ids ([`FLEET_DEVICE_REDACTION_CAPABILITY`]). Never sent as `false`.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        device: bool,
    },
    CollaborationClaim {
        request_id: String,
        pane: PaneKey,
    },
    CollaborationUpdate {
        request_id: String,
        pane: PaneKey,
        collaboration_request_id: String,
        body: String,
    },
    /// The sender on the controller's host takes back its own request
    /// ([`FLEET_SENDER_CANCEL_CAPABILITY`]).
    CollaborationCancel {
        request_id: String,
        collaboration_request_id: String,
        sender: crate::collaboration::sender_cancel::SenderCancel,
    },
    CollaborationReply {
        request_id: String,
        pane: PaneKey,
        collaboration_request_id: String,
        status: RequestStatus,
        body: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[serde(deserialize_with = "crate::collaboration::deserialize_report_input")]
        report: Option<crate::collaboration::TaskReport>,
        /// A paired device's answer ([`FLEET_DEVICE_DECISIONS_CAPABILITY`]
        /// relays only): the daemon refuses it on an external row as on an
        /// unknown id, decided under its transaction lock.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        device: bool,
    },
    CollaborationReplyContract {
        request_id: String,
        pane: PaneKey,
        collaboration_request_id: String,
        status: RequestStatus,
        body: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[serde(deserialize_with = "crate::collaboration::deserialize_report_input")]
        report: Option<crate::collaboration::TaskReport>,
        /// A paired device's answer ([`FLEET_DEVICE_DECISIONS_CAPABILITY`]
        /// relays only): the daemon refuses it on an external row as on an
        /// unknown id, decided under its transaction lock.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        device: bool,
    },
    /// A person's answer to a question addressed to this host's operator
    /// console, checked against `generation` and recorded under
    /// `submission` in the reply's own transaction
    /// ([`FLEET_DECISION_SUBMISSION_CAPABILITY`]).
    DecisionAnswer {
        request_id: String,
        collaboration_request_id: String,
        status: RequestStatus,
        body: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        generation: Option<u64>,
        submission: crate::decision::Submission,
        /// A paired device's answer ([`FLEET_DEVICE_DECISIONS_CAPABILITY`]
        /// relays only): the daemon refuses it on an external row as on an
        /// unknown id, decided under its transaction lock.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        device: bool,
    },
    /// Run an allowlisted `tend work …` argv on the remote node with its own
    /// binary. Advertised by [`FLEET_WORK_COMMAND_CAPABILITY`].
    WorkCommand {
        request_id: String,
        args: Vec<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        stdin: Option<String>,
    },
}

impl RelayRequest {
    #[must_use]
    pub fn request_id(&self) -> &str {
        match self {
            Self::Snapshot { request_id, .. }
            | Self::Ping { request_id }
            | Self::Capture { request_id, .. }
            | Self::CaptureWindow { request_id, .. }
            | Self::SendPrompt { request_id, .. }
            | Self::SendKeys { request_id, .. }
            | Self::WorktreeInventory { request_id }
            | Self::WorktreeChange { request_id, .. }
            | Self::ServerInventory { request_id }
            | Self::DecisionQueue { request_id, .. }
            | Self::DecisionQueues { request_id, .. }
            | Self::ReviewEvidenceDiff { request_id, .. }
            | Self::ReviewSubmissionCheck { request_id, .. }
            | Self::StartRecovery { request_id, .. }
            | Self::TaskFinish { request_id, .. }
            | Self::ReviewDispose { request_id, .. }
            | Self::DecisionKeep { request_id, .. }
            | Self::DecisionOutside { request_id, .. }
            | Self::DecisionOlder { request_id, .. }
            | Self::DecisionCloseUnanswerable { request_id, .. }
            | Self::DecisionSeen { request_id, .. }
            | Self::DecisionHistory { request_id, .. }
            | Self::CollaborationSend { request_id, .. }
            | Self::CollaborationMailbox { request_id, .. }
            | Self::CollaborationGet { request_id, .. }
            | Self::CollaborationUpdate { request_id, .. }
            | Self::CollaborationCancel { request_id, .. }
            | Self::CollaborationClaim { request_id, .. }
            | Self::CollaborationReply { request_id, .. }
            | Self::CollaborationSendContract { request_id, .. }
            | Self::CollaborationFollowupAttested { request_id, .. }
            | Self::DecisionApprovalAttested { request_id, .. }
            | Self::PersonCleanupAttested { request_id, .. }
            | Self::CollaborationReplyContract { request_id, .. }
            | Self::DecisionAnswer { request_id, .. }
            | Self::WorkCommand { request_id, .. } => request_id,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum RelayFrame {
    Hello {
        hello: RelayHello,
    },
    Snapshot {
        request_id: String,
        snapshot: RemoteSnapshot,
        /// The host's trusted Fleet hubs now ([`RelayHello::trusted_hubs`]),
        /// so an enrolment or removal reaches a long-lived connection.
        /// `None` from an older relay.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        trusted_hubs: Option<Vec<NodeId>>,
        /// Names this snapshot as a later request's `basis`; only for a
        /// request with `delta`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        token: Option<String>,
    },
    /// A snapshot as the changes from the request's `basis`; only for a
    /// request with `delta` ([`FLEET_SNAPSHOT_DELTA_CAPABILITY`]).
    SnapshotDelta {
        request_id: String,
        basis: String,
        token: String,
        delta: Box<RemoteSnapshotDelta>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        trusted_hubs: Option<Vec<NodeId>>,
    },
    Transition {
        revision: u64,
        transition: Transition,
    },
    Keepalive {
        revision: u64,
        #[serde(with = "time::serde::rfc3339")]
        observed_at: OffsetDateTime,
        /// Optional durable mailbox invalidation. Keeping it on the existing
        /// keepalive frame is additive for mixed Fleet versions.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        mailbox_revision: Option<u64>,
    },
    Result {
        request_id: String,
        result: Box<FleetCommandResult>,
    },
    /// The answers to a [`RelayRequest::DecisionQueues`], each settling its
    /// own read's id. A reply over [`FLEET_MAX_FRAME_BYTES`] is sent as one
    /// `Result` or `Error` frame per read instead.
    DecisionQueues {
        results: Vec<DecisionQueueBatchResult>,
    },
    Error {
        request_id: String,
        code: String,
        message: String,
    },
    ResyncRequired {
        reason: String,
    },
}

/// The keys `send_keys` may press: what a choice dialog needs, nothing
/// that types text or reaches a shell.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FleetKey {
    Up,
    Down,
    Space,
    Enter,
    Escape,
    Tab,
}

impl FleetKey {
    /// The bytes a terminal sends for the key.
    #[must_use]
    pub fn bytes(self) -> &'static str {
        match self {
            Self::Up => "\u{1b}[A",
            Self::Down => "\u{1b}[B",
            Self::Space => " ",
            Self::Enter => "\r",
            Self::Escape => "\u{1b}",
            Self::Tab => "\t",
        }
    }
}

/// The most keys one `send_keys` presses.
pub const FLEET_MAX_KEYS: usize = 32;

/// Presses `keys` in order with a short pause between, so a TUI handles each
/// before the next arrives. False as soon as one cannot be sent.
pub fn press_keys(
    backend: &dyn crate::backend::PaneBackend,
    socket: Option<&str>,
    pane_id: &str,
    keys: &[FleetKey],
) -> bool {
    for (index, key) in keys.iter().enumerate() {
        if index > 0 {
            std::thread::sleep(std::time::Duration::from_millis(60));
        }
        if !backend.send_text_on(socket, pane_id, key.bytes()) {
            return false;
        }
    }
    true
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum FleetOperation {
    Connect,
    Disconnect,
    Refresh,
    Capture {
        pane: PaneKey,
        /// A paired device's capture: redacted at the source host
        /// ([`FLEET_DEVICE_REDACTION_CAPABILITY`], checked at dispatch).
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        device: bool,
    },
    CaptureWindow {
        window: WindowKey,
    },
    SendPrompt {
        pane: PaneKey,
        text: String,
        #[serde(default)]
        submit: bool,
        /// Who asked for it (`prompt_origin_v1`): a person via tend, a peer
        /// or automation. Anything else is recorded as tend.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        origin: Option<crate::PromptOrigin>,
        /// `send_prompt_state_gate_v1` (see the relay request). Only sent to
        /// a host that advertises it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        force: Option<bool>,
    },
    /// `fleet_keys_v1`: press navigation keys in a pane, so a choice dialog
    /// can be answered by moving to an option and confirming it. Only the
    /// keys in [`FleetKey`], at most [`FLEET_MAX_KEYS`] at a time.
    SendKeys {
        pane: PaneKey,
        keys: Vec<FleetKey>,
    },
    /// `fleet_worktrees_v1`: the host's receipted worktrees and what would
    /// stop a cleanup from taking each. Read-only.
    WorktreeInventory,
    /// `fleet_worktree_change_v1`: set aside, restore or delete worktrees
    /// the host listed (see `tend::worktree_change`). A control action.
    WorktreeChange {
        change: crate::worktree_change::ChangeRequest,
    },
    /// `fleet_servers_v1`: TCP listeners on the host associated with tend
    /// (see `tend::listener_inventory`). Read-only.
    ServerInventory,
    /// `fleet_decision_queue_v1`: the host's decision queue (questions to
    /// its operator, waiting agents, open review items). Read-only.
    DecisionQueue {
        limit: usize,
        /// External participants' cards left out or alone, for a paired
        /// device ([`FLEET_DECISION_EXTERNAL_FILTER_CAPABILITY`]).
        #[serde(
            default,
            skip_serializing_if = "crate::collaboration::ExternalCards::is_include"
        )]
        external: crate::collaboration::ExternalCards,
    },
    /// Read one review’s stored result from its source host. Requires control scope.
    ReviewEvidenceDiff {
        review_id: String,
    },
    ReviewSubmissionCheck {
        check: crate::decision::ReviewSubmissionCheck,
        /// A paired device asks: sent only to a relay that leaves external
        /// cards out of its decision reads at the source
        /// ([`FLEET_DECISION_EXTERNAL_FILTER_CAPABILITY`]), checked by the
        /// Fleet manager against the relay connected now; the relay
        /// redacts the receipt ([`FLEET_DEVICE_REDACTION_CAPABILITY`]).
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        device: bool,
    },
    StartRecovery {
        recovery: crate::collaboration::start_failed::StartRecovery,
        target: NodeId,
    },
    TaskFinish {
        request: crate::task_control::FinishRequest,
        target: NodeId,
    },
    /// `fleet_review_dispose_v1`: accept, return or withdraw one of the
    /// host's review items as the operator. A control action; the outcome
    /// is in `review_dispose`.
    ReviewDispose {
        dispose: FleetReviewDispose,
    },
    /// `fleet_decision_unanswerable_v1`: keep one of the host's
    /// unanswerable questions in the person's turn through its episode. A
    /// control action; the outcome is in `decision_keep`.
    DecisionKeep {
        keep: FleetDecisionKeep,
    },
    /// `fleet_close_unanswerable_v1`: close exactly these of the host's
    /// unanswerable questions, revalidated there. A control action; the
    /// outcome is in `decision_close_unanswerable`.
    DecisionOutside {
        action: crate::collaboration::outside::OnHost,
    },
    DecisionOlder {
        action: crate::collaboration::older::OnHost,
    },
    DecisionCloseUnanswerable {
        close: FleetCloseUnanswerable,
    },
    /// `fleet_decision_seen_v1`: record that the person saw one of the
    /// host's FYIs. A control action; the outcome is in `decision_seen`.
    DecisionSeen {
        seen: FleetDecisionSeen,
    },
    /// `fleet_decision_history_v1`: the host's decided review items and
    /// answered questions to its operator, newest first. Read-only.
    DecisionHistory {
        limit: usize,
        /// Also tend's own closures (`fleet_decision_history_closures_v1`).
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        include_closures: bool,
        /// Leave external participants' cards out, for a paired device
        /// ([`FLEET_DECISION_EXTERNAL_FILTER_CAPABILITY`]).
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        hide_external: bool,
    },
    CollaborationSend {
        pane: PaneKey,
        request: Box<NewRequest>,
        /// Only this agent session may receive it
        /// ([`FLEET_COLLABORATION_SESSION_CAPABILITY`]); `None` addresses
        /// whoever holds `pane`. Sent only to a host that advertises it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        session: Option<String>,
    },
    /// [`crate::owner_attestation::FLEET_FOLLOWUP_CAPABILITY`]: a paired
    /// device's follow-up, signed by this dashboard
    /// ([`crate::owner_attestation`]). Sent only to a host that lists the
    /// capability; the host's daemon verifies it.
    CollaborationFollowupAttested {
        pane: PaneKey,
        input: crate::owner_attestation::FollowupInput,
        attestation: crate::owner_attestation::Attestation,
    },
    /// [`crate::owner_attestation::FLEET_APPROVAL_CAPABILITY`]: a paired
    /// device's approval decision, signed by this dashboard. Sent only to a
    /// host that lists the capability; the host's daemon verifies it.
    DecisionApprovalAttested {
        input: crate::owner_attestation::ApprovalInput,
        attestation: crate::owner_attestation::Attestation,
    },
    /// [`crate::owner_attestation::person::FLEET_CAPABILITY`]: a person's
    /// Seen or "waiting outside" on that host's card, signed by this
    /// dashboard. Sent only to a host that lists the capability.
    PersonCleanupAttested {
        action: String,
        attestation: crate::owner_attestation::Attestation,
    },
    CollaborationMailbox {
        pane: PaneKey,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        operator_only: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        if_unchanged: Option<String>,
    },
    CollaborationGet {
        pane: PaneKey,
        request_id: String,
        /// Read without marking a reply read
        /// ([`FLEET_DEVICE_DECISIONS_CAPABILITY`]); never sent as `false`.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        peek: bool,
        /// A paired device's read: dispatched only to a relay that
        /// advertises [`FLEET_DEVICE_DECISIONS_CAPABILITY`] and
        /// [`FLEET_DEVICE_REDACTION_CAPABILITY`], which redacts it.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        device: bool,
    },
    CollaborationClaim {
        pane: PaneKey,
    },
    CollaborationUpdate {
        pane: PaneKey,
        request_id: String,
        body: String,
    },
    /// `fleet_sender_cancel_v1`: take back a request this node sent to the
    /// host, while it is unread, or a duplicate that never started
    /// ([`crate::collaboration::sender_cancel`]). A control action.
    CollaborationCancel {
        request_id: String,
        sender: crate::collaboration::sender_cancel::SenderCancel,
    },
    CollaborationReply {
        pane: PaneKey,
        request_id: String,
        status: RequestStatus,
        body: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[serde(deserialize_with = "crate::collaboration::deserialize_report_input")]
        report: Option<crate::collaboration::TaskReport>,
        /// A paired device's answer (an older host's unkeyed one):
        /// dispatched only to a relay that advertises
        /// [`FLEET_DEVICE_DECISIONS_CAPABILITY`], and carried on to the
        /// daemon, which decides it under its transaction lock.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        device: bool,
    },
    /// `fleet_decision_submission_v1`: answer a question addressed to the
    /// host's operator console as the person, checked and recorded in the
    /// host's own transaction. Only the dashboard sends it.
    DecisionAnswer {
        request_id: String,
        status: RequestStatus,
        body: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        generation: Option<u64>,
        submission: crate::decision::Submission,
        /// A paired device's answer: dispatched only to a relay that
        /// advertises [`FLEET_DEVICE_DECISIONS_CAPABILITY`], and carried on
        /// to the daemon, which decides it under its transaction lock.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        device: bool,
    },
    /// Run an allowlisted `tend work …` argv on the host and return its exit
    /// code and streams in the `command_*` result fields. See
    /// [`crate::work_control::validate_work_command`] for the allowlist.
    WorkCommand {
        args: Vec<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        stdin: Option<String>,
    },
}

/// One review decision sent to the host that holds the item. The relay
/// checks the option against the item there, records
/// [`crate::review::decision_note`] as the note and `by` as the operator
/// actor's label, and reports exactly what the host's store holds after.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FleetReviewDispose {
    pub id: String,
    pub disposition: crate::review::ReviewAction,
    /// Who decided, as the controller authenticated them (`web:<email>`).
    pub by: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub option: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    /// Sent only to a relay with [`FLEET_DECISION_SUBMISSION_CAPABILITY`]
    /// (an older one refuses the unknown field): the item's generation the
    /// person saw, checked in the host's own transaction.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub generation: Option<u64>,
    /// Likewise: the person's client key, recorded with the disposition.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub submission: Option<crate::decision::Submission>,
}

/// Keep sent to the host that holds the question. The host's daemon keeps
/// it exactly as its own Keep does; `actor`, `surface` and `controller` go
/// in its audit (`docs/proposals/FLEET_UNANSWERABLE.md`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FleetDecisionKeep {
    pub id: String,
    pub episode: String,
    /// Who kept it, as the controller authenticated them (`web:<email>`,
    /// `device:<id>`).
    pub actor: String,
    /// The surface the person used: one of the subject check's surfaces.
    pub surface: String,
    /// The controller's machine name (its Fleet alias, always `local`,
    /// only when the machine has none).
    pub controller: String,
    /// A paired device's ([`FLEET_DEVICE_DECISIONS_CAPABILITY`]): sent only
    /// to a relay that advertises it (an older one refuses the field), and
    /// the host reads an external participant's card as an unknown id.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub device: bool,
}

/// Seen sent to the host that holds the FYI. The host's daemon records it
/// exactly as its own Seen does, refusing a decision.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FleetDecisionSeen {
    pub id: String,
    /// Who saw it, as the controller authenticated them.
    pub actor: String,
    /// `mac`, `web`, `ios` or `cli`.
    pub surface: String,
    /// The controller's machine name.
    pub controller: String,
    /// A paired device's ([`FLEET_DEVICE_DECISIONS_CAPABILITY`]): sent only
    /// to a relay that advertises it (an older one refuses the field), and
    /// the host reads an external participant's card as an unknown id.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub device: bool,
}

/// Close all sent to the host that holds the questions. The host's daemon
/// revalidates every pair under its own locks and records the person's
/// real surface and `actor` on each closure.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FleetCloseUnanswerable {
    pub items: Vec<crate::collaboration::subject_check::CloseItem>,
    pub actor: String,
    pub surface: String,
    pub controller: String,
    /// A paired device's ([`FLEET_DEVICE_DECISIONS_CAPABILITY`]): sent only
    /// to a relay that advertises it (an older one refuses the field), and
    /// the host reads an external participant's card as an unknown id.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub device: bool,
}

/// How a [`FleetOperation::ReviewDispose`] ended on the host.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum FleetReviewOutcome {
    /// The item now holds this decision; `replay` when it already did.
    Recorded {
        item: Box<crate::review::ReviewItem>,
        replay: bool,
    },
    /// The host holds no item with that id.
    NotFound { message: String },
    /// The item was already decided another way; `item` as it is now,
    /// from a relay with [`FLEET_DECISION_SUBMISSION_CAPABILITY`].
    Conflict {
        message: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        item: Option<Box<crate::review::ReviewItem>>,
    },
    /// A decision for another `generation` of the item; nothing recorded.
    Changed { message: String, generation: u64 },
    /// Refused as asked: an option the item does not offer, a note too long.
    Invalid { message: String },
}

impl FleetOperation {
    /// Whether the operation requires a control-mode host, including reads
    /// that expose the contents of a reviewed checkout.
    #[must_use]
    pub fn is_control(&self) -> bool {
        if let Self::TaskFinish { request, .. } = self {
            return request.action != crate::task_control::FinishAction::Status;
        }
        matches!(
            self,
            Self::SendPrompt { .. }
                | Self::SendKeys { .. }
                | Self::WorktreeChange { .. }
                | Self::ReviewEvidenceDiff { .. }
                | Self::ReviewDispose { .. }
                | Self::StartRecovery { .. }
                | Self::DecisionKeep { .. }
                | Self::DecisionOutside { .. }
                | Self::DecisionOlder { .. }
                | Self::DecisionCloseUnanswerable { .. }
                | Self::DecisionSeen { .. }
                | Self::CollaborationSend { .. }
                | Self::CollaborationFollowupAttested { .. }
                | Self::DecisionApprovalAttested { .. }
                | Self::PersonCleanupAttested { .. }
                | Self::CollaborationGet { .. }
                | Self::CollaborationClaim { .. }
                | Self::CollaborationReply { .. }
                | Self::CollaborationUpdate { .. }
                | Self::CollaborationCancel { .. }
                | Self::DecisionAnswer { .. }
        )
    }

    pub fn requires_task_contract(&self) -> bool {
        match self {
            Self::CollaborationSend { request, .. } => {
                request.task_contract.is_some() || request.supersedes_request_id.is_some()
            }
            Self::CollaborationReply { report, .. } => report.is_some(),
            _ => false,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FleetCommandResult {
    pub accepted: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub capture: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub capture_raw_base64: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub send: Option<SendPromptOutcomeWire>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window_capture: Option<FleetWindowCapture>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub collaboration_request: Option<Box<CollaborationRequest>>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub collaboration_incoming: Vec<CollaborationRequest>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub collaboration_sent: Vec<CollaborationRequest>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub collaboration_read_token: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub collaboration_unchanged: bool,
    /// Exit code of a `work_command` child; absent for every other operation
    /// and in replies from a relay that predates the operation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command_exit_code: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command_stdout: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command_stderr: Option<String>,
    /// The host's receipted worktrees, for `worktree_inventory`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worktrees: Option<Vec<crate::worktree_inventory::WorktreeRow>>,
    /// How many receipts the host has in all; more than `worktrees` holds
    /// when the reply was cut to [`crate::worktree_inventory::FLEET_MAX_ROWS`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worktrees_total: Option<usize>,
    /// The answering host's node id, with `worktrees`, so a change request
    /// can name the host it listed them on.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worktrees_node: Option<String>,
    /// Per-worktree outcomes of a `worktree_change`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worktree_changes: Option<Vec<crate::worktree_change::ChangeOutcome>>,
    /// The host's listeners associated with tend, for `server_inventory`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub servers: Option<crate::listener_inventory::ListenerInventory>,
    /// The host's decision queue, for `decision_queue`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decision_queue: Option<Box<crate::decision_queue::PendingQueue>>,
    /// The validator of the queue read (`decision_queue`), sent back as
    /// `if_unchanged` on the next read of the same page.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decision_queue_token: Option<String>,
    /// The queue matched `if_unchanged`, so `decision_queue` was left out.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub decision_queue_unchanged: bool,
    /// The owning daemon's preview, status or confirmation receipt.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_finish: Option<serde_json::Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub review_submission_check: Option<Box<serde_json::Value>>,
    /// How a `review_dispose` ended.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub review_dispose: Option<FleetReviewOutcome>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub review_evidence_diff: Option<Box<crate::review_evidence::ReviewEvidenceDiff>>,
    /// The host's past decisions, for `decision_history`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decision_history: Option<Box<crate::decision_queue::DecisionHistory>>,
    /// What `decision_keep` kept.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decision_keep: Option<Box<crate::collaboration::subject_check::KeepOutcome>>,
    /// What `decision_close_unanswerable` closed and skipped.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decision_close_unanswerable: Option<Box<crate::collaboration::subject_check::CloseOutcome>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decision_older: Option<Box<[crate::collaboration::older::Receipt]>>,
    /// What `decision_seen` recorded.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decision_seen: Option<Box<crate::collaboration::fyi::SeenOutcome>>,
}

impl FleetCommandResult {
    #[must_use]
    pub fn review_submission_check(receipt: serde_json::Value) -> Self {
        Self {
            review_submission_check: Some(Box::new(receipt)),
            ..Self::accepted("review submission check")
        }
    }

    #[must_use]
    pub fn task_finish(answer: serde_json::Value) -> Self {
        Self {
            task_finish: Some(answer),
            ..Self::accepted("task finish")
        }
    }

    /// How a [`FleetOperation::PersonCleanupAttested`] ended: the Seen mark,
    /// or the waiting status recorded.
    #[must_use]
    pub fn person_cleanup(seen: Option<crate::collaboration::fyi::SeenOutcome>) -> Self {
        seen.map_or_else(
            || Self::accepted("waiting status recorded"),
            Self::decision_seen,
        )
    }

    #[must_use]
    pub fn accepted(message: impl Into<String>) -> Self {
        Self {
            decision_queue: None,
            decision_queue_token: None,
            decision_queue_unchanged: false,
            task_finish: None,
            review_submission_check: None,
            review_dispose: None,
            review_evidence_diff: None,
            decision_history: None,
            decision_keep: None,
            decision_seen: None,
            decision_close_unanswerable: None,
            decision_older: None,
            accepted: true,
            message: Some(message.into()),
            capture: None,
            capture_raw_base64: None,
            send: None,
            window_capture: None,
            collaboration_request: None,
            collaboration_incoming: Vec::new(),
            collaboration_sent: Vec::new(),
            collaboration_read_token: None,
            collaboration_unchanged: false,
            command_exit_code: None,
            command_stdout: None,
            command_stderr: None,
            worktrees: None,
            worktrees_total: None,
            worktrees_node: None,
            worktree_changes: None,
            servers: None,
        }
    }

    #[must_use]
    pub fn worktrees(inventory: crate::worktree_inventory::Inventory) -> Self {
        Self {
            worktrees: Some(inventory.rows),
            worktrees_total: Some(inventory.total),
            worktrees_node: crate::worktree_change::local_node(),
            ..Self::accepted("worktree inventory")
        }
    }

    #[must_use]
    pub fn decision_queue(queue: crate::decision_queue::PendingQueue) -> Self {
        Self {
            decision_queue: Some(Box::new(queue)),
            ..Self::accepted("decision queue")
        }
    }

    /// A conditional queue read (`if_unchanged`): the queue and its token,
    /// or only the token when it still matches what the controller holds.
    #[must_use]
    pub fn decision_queue_since(
        queue: crate::decision_queue::PendingQueue,
        if_unchanged: Option<&str>,
    ) -> Self {
        let token = crate::decision_queue::queue_token(&queue);
        match token {
            Some(token) if Some(token.as_str()) == if_unchanged => {
                Self::decision_queue_unchanged(token)
            }
            token => Self {
                decision_queue_token: token,
                ..Self::decision_queue(queue)
            },
        }
    }

    /// The queue is still the one `token` names: the token only.
    #[must_use]
    pub fn decision_queue_unchanged(token: String) -> Self {
        Self {
            decision_queue_token: Some(token),
            decision_queue_unchanged: true,
            ..Self::accepted("decision queue unchanged")
        }
    }

    #[must_use]
    pub fn decision_history(history: crate::decision_queue::DecisionHistory) -> Self {
        Self {
            decision_history: Some(Box::new(history)),
            ..Self::accepted("decision history")
        }
    }

    #[must_use]
    pub fn decision_seen(seen: crate::collaboration::fyi::SeenOutcome) -> Self {
        Self {
            decision_seen: Some(Box::new(seen)),
            ..Self::accepted("decision seen")
        }
    }

    #[must_use]
    pub fn decision_keep(kept: crate::collaboration::subject_check::KeepOutcome) -> Self {
        Self {
            decision_keep: Some(Box::new(kept)),
            ..Self::accepted("decision keep")
        }
    }

    #[must_use]
    pub fn decision_older(receipts: Vec<crate::collaboration::older::Receipt>) -> Self {
        Self {
            decision_older: Some(receipts.into_boxed_slice()),
            ..Self::accepted("Older batch")
        }
    }

    #[must_use]
    pub fn decision_close_unanswerable(
        outcome: crate::collaboration::subject_check::CloseOutcome,
    ) -> Self {
        Self {
            decision_close_unanswerable: Some(Box::new(outcome)),
            ..Self::accepted("decision close unanswerable")
        }
    }

    #[must_use]
    pub fn review_evidence_diff(evidence: crate::review_evidence::ReviewEvidenceDiff) -> Self {
        Self {
            review_evidence_diff: Some(Box::new(evidence)),
            ..Self::accepted("review evidence diff")
        }
    }

    #[must_use]
    pub fn review_dispose(outcome: FleetReviewOutcome) -> Self {
        Self {
            task_finish: None,
            review_submission_check: None,
            review_dispose: Some(outcome),
            ..Self::accepted("review dispose")
        }
    }

    #[must_use]
    pub fn servers(inventory: crate::listener_inventory::ListenerInventory) -> Self {
        Self {
            servers: Some(inventory),
            worktrees_node: crate::worktree_change::local_node(),
            ..Self::accepted("server inventory")
        }
    }

    #[must_use]
    pub fn worktree_changes(outcomes: Vec<crate::worktree_change::ChangeOutcome>) -> Self {
        Self {
            worktree_changes: Some(outcomes),
            ..Self::accepted("worktree change")
        }
    }

    #[must_use]
    pub fn capture(capture: Option<String>) -> Self {
        Self {
            decision_queue: None,
            decision_queue_token: None,
            decision_queue_unchanged: false,
            task_finish: None,
            review_submission_check: None,
            review_dispose: None,
            review_evidence_diff: None,
            decision_history: None,
            decision_keep: None,
            decision_seen: None,
            decision_close_unanswerable: None,
            decision_older: None,
            accepted: true,
            message: None,
            capture,
            capture_raw_base64: None,
            send: None,
            window_capture: None,
            collaboration_request: None,
            collaboration_incoming: Vec::new(),
            collaboration_sent: Vec::new(),
            collaboration_read_token: None,
            collaboration_unchanged: false,
            command_exit_code: None,
            command_stdout: None,
            command_stderr: None,
            worktrees: None,
            worktrees_total: None,
            worktrees_node: None,
            worktree_changes: None,
            servers: None,
        }
    }

    #[must_use]
    pub fn capture_with_raw(raw_capture: Option<String>) -> Self {
        let capture_raw_base64 = raw_capture.as_deref().map(raw_capture_base64);
        let capture = raw_capture.map(sanitize_capture_text);
        Self {
            decision_queue: None,
            decision_queue_token: None,
            decision_queue_unchanged: false,
            task_finish: None,
            review_submission_check: None,
            review_dispose: None,
            review_evidence_diff: None,
            decision_history: None,
            decision_keep: None,
            decision_seen: None,
            decision_close_unanswerable: None,
            decision_older: None,
            accepted: true,
            message: None,
            capture,
            capture_raw_base64,
            send: None,
            window_capture: None,
            collaboration_request: None,
            collaboration_incoming: Vec::new(),
            collaboration_sent: Vec::new(),
            collaboration_read_token: None,
            collaboration_unchanged: false,
            command_exit_code: None,
            command_stdout: None,
            command_stderr: None,
            worktrees: None,
            worktrees_total: None,
            worktrees_node: None,
            worktree_changes: None,
            servers: None,
        }
    }

    #[must_use]
    pub fn sent(outcome: SendPromptOutcome) -> Self {
        Self {
            decision_queue: None,
            decision_queue_token: None,
            decision_queue_unchanged: false,
            task_finish: None,
            review_submission_check: None,
            review_dispose: None,
            review_evidence_diff: None,
            decision_history: None,
            decision_keep: None,
            decision_seen: None,
            decision_close_unanswerable: None,
            decision_older: None,
            accepted: true,
            message: None,
            capture: None,
            capture_raw_base64: None,
            send: Some(outcome.into()),
            window_capture: None,
            collaboration_request: None,
            collaboration_incoming: Vec::new(),
            collaboration_sent: Vec::new(),
            collaboration_read_token: None,
            collaboration_unchanged: false,
            command_exit_code: None,
            command_stdout: None,
            command_stderr: None,
            worktrees: None,
            worktrees_total: None,
            worktrees_node: None,
            worktree_changes: None,
            servers: None,
        }
    }

    #[must_use]
    pub fn window_capture(capture: FleetWindowCapture) -> Self {
        Self {
            decision_queue: None,
            decision_queue_token: None,
            decision_queue_unchanged: false,
            task_finish: None,
            review_submission_check: None,
            review_dispose: None,
            review_evidence_diff: None,
            decision_history: None,
            decision_keep: None,
            decision_seen: None,
            decision_close_unanswerable: None,
            decision_older: None,
            accepted: true,
            message: None,
            capture: None,
            capture_raw_base64: None,
            send: None,
            window_capture: Some(capture),
            collaboration_request: None,
            collaboration_incoming: Vec::new(),
            collaboration_sent: Vec::new(),
            collaboration_read_token: None,
            collaboration_unchanged: false,
            command_exit_code: None,
            command_stdout: None,
            command_stderr: None,
            worktrees: None,
            worktrees_total: None,
            worktrees_node: None,
            worktree_changes: None,
            servers: None,
        }
    }

    #[must_use]
    pub fn collaboration_request(request: CollaborationRequest) -> Self {
        Self {
            decision_queue: None,
            decision_queue_token: None,
            decision_queue_unchanged: false,
            task_finish: None,
            review_submission_check: None,
            review_dispose: None,
            review_evidence_diff: None,
            decision_history: None,
            decision_keep: None,
            decision_seen: None,
            decision_close_unanswerable: None,
            decision_older: None,
            accepted: true,
            message: None,
            capture: None,
            capture_raw_base64: None,
            send: None,
            window_capture: None,
            collaboration_request: Some(Box::new(request)),
            collaboration_incoming: Vec::new(),
            collaboration_sent: Vec::new(),
            collaboration_read_token: None,
            collaboration_unchanged: false,
            command_exit_code: None,
            command_stdout: None,
            command_stderr: None,
            worktrees: None,
            worktrees_total: None,
            worktrees_node: None,
            worktree_changes: None,
            servers: None,
        }
    }

    #[must_use]
    pub fn collaboration_snapshot(snapshot: crate::collaboration::MailboxSnapshot) -> Self {
        let mut result = Self::collaboration_mailbox(snapshot.incoming, snapshot.sent);
        result.collaboration_read_token = snapshot.token;
        result.collaboration_unchanged = snapshot.unchanged;
        result
    }

    #[must_use]
    pub fn collaboration_mailbox(
        mut incoming: Vec<CollaborationRequest>,
        mut sent: Vec<CollaborationRequest>,
    ) -> Self {
        // Incoming combines the agent and human mailboxes. Limiting before
        // merging their chronology lets a busy agent hide newer human requests.
        let newest_first = |left: &CollaborationRequest, right: &CollaborationRequest| {
            (right.created_at, &right.id).cmp(&(left.created_at, &left.id))
        };
        incoming.sort_by(newest_first);
        sent.sort_by(newest_first);
        incoming.truncate(FLEET_MAILBOX_REQUEST_LIMIT);
        sent.truncate(FLEET_MAILBOX_REQUEST_LIMIT);
        Self {
            decision_queue: None,
            decision_queue_token: None,
            decision_queue_unchanged: false,
            task_finish: None,
            review_submission_check: None,
            review_dispose: None,
            review_evidence_diff: None,
            decision_history: None,
            decision_keep: None,
            decision_seen: None,
            decision_close_unanswerable: None,
            decision_older: None,
            accepted: true,
            message: None,
            capture: None,
            capture_raw_base64: None,
            send: None,
            window_capture: None,
            collaboration_request: None,
            collaboration_incoming: incoming,
            collaboration_sent: sent,
            collaboration_read_token: None,
            collaboration_unchanged: false,
            command_exit_code: None,
            command_stdout: None,
            command_stderr: None,
            worktrees: None,
            worktrees_total: None,
            worktrees_node: None,
            worktree_changes: None,
            servers: None,
        }
    }

    /// Reply for a finished `work_command` child.
    #[must_use]
    pub fn command(output: WorkCommandOutput) -> Self {
        Self {
            decision_queue: None,
            decision_queue_token: None,
            decision_queue_unchanged: false,
            task_finish: None,
            review_submission_check: None,
            review_dispose: None,
            review_evidence_diff: None,
            decision_history: None,
            decision_keep: None,
            decision_seen: None,
            decision_close_unanswerable: None,
            decision_older: None,
            accepted: true,
            message: None,
            capture: None,
            capture_raw_base64: None,
            send: None,
            window_capture: None,
            collaboration_request: None,
            collaboration_incoming: Vec::new(),
            collaboration_sent: Vec::new(),
            collaboration_read_token: None,
            collaboration_unchanged: false,
            command_exit_code: Some(output.exit_code),
            command_stdout: Some(output.stdout),
            command_stderr: Some(output.stderr),
            worktrees: None,
            worktrees_total: None,
            worktrees_node: None,
            worktree_changes: None,
            servers: None,
        }
    }

    /// The `work_command` child result this reply carries, if any.
    #[must_use]
    pub fn command_output(&self) -> Option<WorkCommandOutput> {
        Some(WorkCommandOutput {
            exit_code: self.command_exit_code?,
            stdout: self.command_stdout.clone().unwrap_or_default(),
            stderr: self.command_stderr.clone().unwrap_or_default(),
        })
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub struct SendPromptOutcomeWire {
    pub sent: bool,
    pub submitted: bool,
}

impl From<SendPromptOutcome> for SendPromptOutcomeWire {
    fn from(value: SendPromptOutcome) -> Self {
        Self {
            sent: value.sent,
            submitted: value.submitted,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FleetUpdate {
    pub host: String,
    pub state: FleetHostState,
    pub revision: Option<u64>,
    /// The broadcast receiver lagged and the client must reconcile the whole
    /// selected snapshot rather than infer anything from `host`.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub resync: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mailbox_revision: Option<u64>,
    /// Stamp of the host's content after this change (see
    /// [`FleetStore::host_revisions`]). A client that already holds this host
    /// at an equal or newer stamp can skip the update.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content_revision: Option<u64>,
    /// What a paired device reads of the host after this change, as a
    /// fingerprint, once a device has asked for them
    /// ([`FleetStore::listen_for_devices`]). In process only.
    #[serde(skip)]
    pub device_digest: Option<u64>,
}

/// What a device reads of a host, as a fingerprint: from the host without
/// its remote observation, and its agents.
pub type DeviceDigest = fn(&FleetHostSnapshot, &[Agent]) -> u64;
type DeviceView = (FleetHostSnapshot, Vec<Agent>);

/// Advertised when `fleet_snapshot` accepts a `hosts` filter, returns
/// `fleet_revisions`, and Fleet updates carry `content_revision`.
pub const FLEET_HOST_REVISIONS_CAPABILITY: &str = "fleet_host_revisions_v1";

/// Central cache. Remote snapshots remain isolated per node and are never
/// inserted into the local agent Store, preventing pane-id collisions and
/// local reconciler/GC activity from mutating remote truth.
pub struct FleetStore {
    hosts: RwLock<BTreeMap<String, FleetHostSnapshot>>,
    /// Per-host content stamp, written only while `hosts` is write-locked and
    /// read while it is read-locked, so a snapshot and its stamps agree.
    /// Stamps come from one store-wide counter seeded with the start time,
    /// so they keep increasing across a daemon restart.
    stamps: std::sync::Mutex<ContentStamps>,
    updates: broadcast::Sender<FleetUpdate>,
    /// Set by the device events stream: while one is open, each published
    /// change carries what a device sees of the host, worked out once for
    /// every listener, outside the hosts lock.
    device_digest: std::sync::OnceLock<DeviceDigest>,
    device_listeners: std::sync::atomic::AtomicUsize,
    /// Answers and questions a chat client would miss between snapshots
    /// ([`chat`]), written only while `hosts` is write-locked and read while
    /// it is read-locked, so a snapshot and its cursor agree. Off (and free)
    /// until the first [`Self::snapshot_with_chat`].
    chat: std::sync::Mutex<chat::ChatJournal>,
    chat_on: std::sync::atomic::AtomicBool,
}

struct ContentStamps {
    next: u64,
    hosts: BTreeMap<String, u64>,
}

impl ContentStamps {
    fn bump(&mut self, alias: &str) -> u64 {
        self.next += 1;
        self.hosts.insert(alias.to_string(), self.next);
        self.next
    }

    fn get(&self, alias: &str) -> Option<u64> {
        self.hosts.get(alias).copied()
    }
}

/// The controller is the operator's anchor and should not disappear below
/// alphabetically-earlier SSH aliases.
fn sorted_snapshot(mut hosts: Vec<FleetHostSnapshot>) -> FleetSnapshot {
    hosts.sort_by(|left, right| {
        right
            .local
            .cmp(&left.local)
            .then(left.alias.cmp(&right.alias))
    });
    FleetSnapshot {
        generated_at: OffsetDateTime::now_utc(),
        hosts,
    }
}

impl Default for FleetStore {
    fn default() -> Self {
        Self::new()
    }
}

impl FleetStore {
    #[must_use]
    pub fn new() -> Self {
        let (updates, _) = broadcast::channel(512);
        let seed = u64::try_from(OffsetDateTime::now_utc().unix_timestamp_nanos() / 1_000)
            .unwrap_or_default();
        Self {
            hosts: RwLock::new(BTreeMap::new()),
            stamps: std::sync::Mutex::new(ContentStamps {
                next: seed,
                hosts: BTreeMap::new(),
            }),
            updates,
            device_digest: std::sync::OnceLock::new(),
            device_listeners: std::sync::atomic::AtomicUsize::new(0),
            chat: std::sync::Mutex::new(chat::ChatJournal::new()),
            chat_on: std::sync::atomic::AtomicBool::new(false),
        }
    }

    fn chat(&self) -> std::sync::MutexGuard<'_, chat::ChatJournal> {
        self.chat
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Called with `hosts` write-locked, after `host` changed.
    fn chat_observe(&self, alias: &str, host: &FleetHostSnapshot) {
        if self.chat_on.load(std::sync::atomic::Ordering::Acquire) {
            self.chat().observe(alias, host);
        }
    }

    /// The whole snapshot with the chat journal read under the same lock:
    /// every event up to the returned cursor is reflected in the snapshot.
    /// The first call turns the journal on (what agents say now is its
    /// baseline); `since` is the cursor a client holds, `None` to start.
    pub async fn snapshot_with_chat(&self, since: Option<&str>) -> (FleetSnapshot, ChatRead) {
        let guard = self.hosts.read().await;
        let read = {
            let mut chat = self.chat();
            if !chat.enabled() {
                chat.enable(&guard);
                self.chat_on
                    .store(true, std::sync::atomic::Ordering::Release);
            }
            chat.read(since)
        };
        let hosts = guard.values().cloned().collect::<Vec<_>>();
        drop(guard);
        (sorted_snapshot(hosts), read)
    }

    /// A device stream opens: until [`Self::stop_listening_for_devices`],
    /// every published host change carries `digest` of it (the first
    /// digest given wins).
    pub fn listen_for_devices(&self, digest: DeviceDigest) {
        let _ = self.device_digest.set(digest);
        self.device_listeners
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    }

    pub fn stop_listening_for_devices(&self) {
        self.device_listeners
            .fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
    }

    /// While a device listens: the host without its remote observation and
    /// its agents, copied (under the lock) for a digest worked out after it.
    fn device_view(&self, host: &mut FleetHostSnapshot) -> Option<(DeviceDigest, DeviceView)> {
        if self
            .device_listeners
            .load(std::sync::atomic::Ordering::SeqCst)
            == 0
        {
            return None;
        }
        let digest = *self.device_digest.get()?;
        let remote = host.remote.take();
        let shell = host.clone();
        let agents = remote
            .as_ref()
            .map(|remote| remote.agents.clone())
            .unwrap_or_default();
        host.remote = remote;
        Some((digest, (shell, agents)))
    }

    pub async fn snapshot(&self) -> FleetSnapshot {
        self.snapshot_selected(None).await
    }

    /// Read one cached host without cloning and sorting the rest of the Fleet.
    pub async fn host_snapshot(&self, alias: &str) -> Option<FleetHostSnapshot> {
        self.hosts.read().await.get(alias).cloned()
    }

    pub async fn snapshot_selected(&self, selector: Option<&LabelSelector>) -> FleetSnapshot {
        self.snapshot_with_revisions(selector, None).await.0
    }

    /// The selected snapshot, optionally narrowed to `aliases`, with each
    /// returned host's content stamp read under the same lock.
    pub async fn snapshot_with_revisions(
        &self,
        selector: Option<&LabelSelector>,
        aliases: Option<&[String]>,
    ) -> (FleetSnapshot, BTreeMap<String, u64>) {
        let guard = self.hosts.read().await;
        let hosts = guard
            .values()
            .filter(|host| selector.is_none_or(|selector| selector.matches(&host.labels)))
            .filter(|host| aliases.is_none_or(|aliases| aliases.contains(&host.alias)))
            .cloned()
            .collect::<Vec<_>>();
        let revisions = {
            let stamps = self.stamps();
            hosts
                .iter()
                .filter_map(|host| {
                    stamps
                        .get(&host.alias)
                        .map(|stamp| (host.alias.clone(), stamp))
                })
                .collect::<BTreeMap<_, _>>()
        };
        drop(guard);
        (sorted_snapshot(hosts), revisions)
    }

    fn stamps(&self) -> std::sync::MutexGuard<'_, ContentStamps> {
        self.stamps
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    pub fn subscribe(&self) -> broadcast::Receiver<FleetUpdate> {
        self.updates.subscribe()
    }

    /// Reply waits need connection metadata, never a cloned topology/agent snapshot.
    pub(crate) async fn reply_wait_host(
        &self,
        alias: &str,
    ) -> Option<crate::fleet_wait::ReplyHost> {
        self.hosts
            .read()
            .await
            .get(alias)
            .map(|host| crate::fleet_wait::ReplyHost {
                local: host.local,
                mode: host.mode,
                state: host.state,
                generation: host.daemon_generation,
                event_driven: host
                    .capabilities
                    .iter()
                    .any(|c| c == FLEET_MAILBOX_WATCH_CAPABILITY),
            })
    }

    /// Return whether the current cached host matches `selector`. A missing
    /// host never matches. Fleet streams use this after receiving an update
    /// so selector-scoped watchers are not woken by unrelated hosts.
    pub async fn host_matches_selector(
        &self,
        alias: &str,
        selector: Option<&LabelSelector>,
    ) -> bool {
        self.hosts
            .read()
            .await
            .get(alias)
            .is_some_and(|host| selector.is_none_or(|selector| selector.matches(&host.labels)))
    }

    pub async fn upsert_host(&self, host: FleetHostSnapshot) {
        let alias = host.alias.clone();
        let state = host.state;
        let revision = host.remote.as_ref().map(|remote| remote.revision);
        let mut hosts = self.hosts.write().await;
        hosts.insert(alias.clone(), host);
        if let Some(host) = hosts.get(&alias) {
            self.chat_observe(&alias, host);
        }
        // Under the lock: a stream that opens after it sees this host in
        // its first look; one open before it gets the digest.
        let view = hosts
            .get_mut(&alias)
            .and_then(|host| self.device_view(host));
        let content_revision = self.stamps().bump(&alias);
        drop(hosts);
        let device_digest = view.map(|(digest, (shell, agents))| digest(&shell, &agents));
        let _ = self.updates.send(FleetUpdate {
            host: alias,
            state,
            revision,
            resync: false,
            mailbox_revision: None,
            content_revision: Some(content_revision),
            device_digest,
        });
    }

    pub async fn mutate_host(&self, alias: &str, mutate: impl FnOnce(&mut FleetHostSnapshot)) {
        let mut hosts = self.hosts.write().await;
        let Some(host) = hosts.get_mut(alias) else {
            return;
        };
        mutate(host);
        self.chat_observe(alias, host);
        let update = FleetUpdate {
            host: alias.to_string(),
            state: host.state,
            revision: host.remote.as_ref().map(|remote| remote.revision),
            resync: false,
            mailbox_revision: None,
            content_revision: Some(self.stamps().bump(alias)),
            device_digest: None,
        };
        let view = self.device_view(host);
        drop(hosts);
        let mut update = update;
        update.device_digest = view.map(|(digest, (shell, agents))| digest(&shell, &agents));
        let _ = self.updates.send(update);
    }

    /// Update controller-only bookkeeping (last-seen timestamps) without
    /// waking snapshot consumers whose UI-visible topology did not change.
    pub async fn mutate_host_silent(
        &self,
        alias: &str,
        mutate: impl FnOnce(&mut FleetHostSnapshot),
    ) {
        let mut hosts = self.hosts.write().await;
        let Some(host) = hosts.get_mut(alias) else {
            return;
        };
        let before = (host.state, host.mode, host.error.clone());
        mutate(host);
        self.chat_observe(alias, host);
        // Bookkeeping only: a state or error flip (a same-payload snapshot
        // bringing a degraded host back online) is visible and published.
        if before == (host.state, host.mode, host.error.clone()) {
            return;
        }
        let update = FleetUpdate {
            host: alias.to_string(),
            state: host.state,
            revision: host.remote.as_ref().map(|remote| remote.revision),
            resync: false,
            mailbox_revision: None,
            content_revision: Some(self.stamps().bump(alias)),
            device_digest: None,
        };
        let view = self.device_view(host);
        drop(hosts);
        let mut update = update;
        update.device_digest = view.map(|(digest, (shell, agents))| digest(&shell, &agents));
        let _ = self.updates.send(update);
    }

    /// Publish a content-free mailbox invalidation without rebuilding or
    /// mutating the host topology snapshot.
    pub async fn notify_mailbox(&self, alias: &str, mailbox_revision: u64) {
        let hosts = self.hosts.read().await;
        let Some(host) = hosts.get(alias) else { return };
        let update = FleetUpdate {
            host: alias.to_string(),
            state: host.state,
            revision: host.remote.as_ref().map(|remote| remote.revision),
            resync: false,
            mailbox_revision: Some(mailbox_revision),
            content_revision: self.stamps().get(alias),
            device_digest: None,
        };
        drop(hosts);
        let _ = self.updates.send(update);
    }

    pub async fn apply_transition(&self, alias: &str, revision: u64, transition: Transition) {
        self.mutate_host(alias, |host| {
            let Some(remote) = host.remote.as_mut() else {
                host.state = FleetHostState::Degraded;
                host.error = Some("transition arrived before initial snapshot".into());
                return;
            };
            if revision <= remote.revision {
                return;
            }
            if revision != remote.revision.saturating_add(1) {
                host.state = FleetHostState::Degraded;
                host.error = Some(format!(
                    "remote event gap: expected {}, received {revision}",
                    remote.revision.saturating_add(1)
                ));
            }
            // The record replaces the old one whole, its own list (or its
            // lack of one) with it.
            let incoming = transition.agent.as_ref();
            if let Some(existing) = remote.agents.iter_mut().find(|agent| {
                agent.kind == incoming.kind && agent.session_id == incoming.session_id
            }) {
                *existing = incoming.clone();
            } else {
                remote.agents.push(incoming.clone());
            }
            remote.revision = revision;
            remote.observed_at = OffsetDateTime::now_utc();
            host.last_seen_at = Some(remote.observed_at);
            host.received_at = Some(OffsetDateTime::now_utc());
        })
        .await;
    }
}

struct FleetDispatch {
    host: String,
    expected_node: Option<NodeId>,
    operation: FleetOperation,
    answer_by: std::time::Instant,
    reply: oneshot::Sender<Result<FleetCommandResult, String>>,
}

#[derive(Clone)]
pub struct FleetRuntime {
    pub store: Arc<FleetStore>,
    commands: mpsc::Sender<FleetDispatch>,
    pub(crate) reply_waits: Arc<crate::fleet_wait::ReplyWaits>,
}

impl FleetRuntime {
    #[must_use]
    pub fn new(store: Arc<FleetStore>) -> (Self, FleetCommandReceiver) {
        let (commands, receiver) = mpsc::channel(128);
        (
            Self {
                store,
                commands,
                reply_waits: Arc::default(),
            },
            FleetCommandReceiver(receiver),
        )
    }

    pub async fn execute(
        &self,
        host: impl Into<String>,
        operation: FleetOperation,
        timeout: Duration,
    ) -> Result<FleetCommandResult, String> {
        self.dispatch(host.into(), None, operation, timeout).await
    }

    /// Send only if the host's active relay belongs to the observed node.
    pub async fn execute_on_node(
        &self,
        host: impl Into<String>,
        expected_node: NodeId,
        operation: FleetOperation,
        timeout: Duration,
    ) -> Result<FleetCommandResult, String> {
        self.dispatch(host.into(), Some(expected_node), operation, timeout)
            .await
    }

    async fn dispatch(
        &self,
        host: String,
        expected_node: Option<NodeId>,
        operation: FleetOperation,
        timeout: Duration,
    ) -> Result<FleetCommandResult, String> {
        let (reply, response) = oneshot::channel();
        let answer_by = std::time::Instant::now() + timeout;
        self.commands
            .send(FleetDispatch {
                host,
                expected_node,
                operation,
                answer_by,
                reply,
            })
            .await
            .map_err(|_| "fleet manager is not running".to_string())?;
        tokio::time::timeout(timeout, response)
            .await
            .map_err(|_| format!("fleet command timed out after {timeout:?}"))?
            .map_err(|_| "fleet manager dropped the command".to_string())?
    }
}

pub struct FleetCommandEnvelope {
    pub host: String,
    pub expected_node: Option<NodeId>,
    pub operation: FleetOperation,
    /// When the caller stops waiting for `reply`.
    pub answer_by: std::time::Instant,
    pub reply: oneshot::Sender<Result<FleetCommandResult, String>>,
}

pub struct FleetCommandReceiver(mpsc::Receiver<FleetDispatch>);

impl FleetCommandReceiver {
    pub async fn recv(&mut self) -> Option<FleetCommandEnvelope> {
        self.0.recv().await.map(|dispatch| FleetCommandEnvelope {
            host: dispatch.host,
            expected_node: dispatch.expected_node,
            operation: dispatch.operation,
            answer_by: dispatch.answer_by,
            reply: dispatch.reply,
        })
    }
}

/// Kubernetes-style label selector. Supported requirements are equality,
/// inequality, set membership, non-membership, existence, and non-existence.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LabelSelector(Vec<LabelRequirement>);

#[derive(Debug, Clone, PartialEq, Eq)]
enum LabelRequirement {
    Exists(String),
    NotExists(String),
    Eq(String, String),
    NotEq(String, String),
    In(String, HashSet<String>),
    NotIn(String, HashSet<String>),
}

impl LabelSelector {
    #[must_use]
    pub fn all() -> Self {
        Self(Vec::new())
    }

    #[must_use]
    pub fn matches(&self, labels: &BTreeMap<String, String>) -> bool {
        self.0.iter().all(|requirement| match requirement {
            LabelRequirement::Exists(key) => labels.contains_key(key),
            LabelRequirement::NotExists(key) => !labels.contains_key(key),
            LabelRequirement::Eq(key, value) => labels.get(key) == Some(value),
            LabelRequirement::NotEq(key, value) => labels.get(key) != Some(value),
            LabelRequirement::In(key, values) => {
                labels.get(key).is_some_and(|value| values.contains(value))
            }
            LabelRequirement::NotIn(key, values) => {
                labels.get(key).is_none_or(|value| !values.contains(value))
            }
        })
    }
}

impl FromStr for LabelSelector {
    type Err = String;

    fn from_str(input: &str) -> Result<Self, Self::Err> {
        let input = input.trim();
        if input.is_empty() {
            return Ok(Self::all());
        }
        split_selector(input)?
            .into_iter()
            .map(parse_requirement)
            .collect::<Result<Vec<_>, _>>()
            .map(Self)
    }
}

fn split_selector(input: &str) -> Result<Vec<&str>, String> {
    let mut depth = 0_u32;
    let mut start = 0;
    let mut parts = Vec::new();
    for (index, ch) in input.char_indices() {
        match ch {
            '(' => depth = depth.saturating_add(1),
            ')' => {
                if depth == 0 {
                    return Err("label selector has an unmatched ')'".into());
                }
                depth -= 1;
            }
            ',' if depth == 0 => {
                let part = input[start..index].trim();
                if part.is_empty() {
                    return Err("label selector contains an empty requirement".into());
                }
                parts.push(part);
                start = index + 1;
            }
            _ => {}
        }
    }
    if depth != 0 {
        return Err("label selector has an unmatched '('".into());
    }
    let tail = input[start..].trim();
    if tail.is_empty() {
        return Err("label selector contains an empty requirement".into());
    }
    parts.push(tail);
    Ok(parts)
}

fn parse_requirement(input: &str) -> Result<LabelRequirement, String> {
    let input = input.trim();
    if let Some(key) = input.strip_prefix('!') {
        validate_label_key(key.trim())?;
        return Ok(LabelRequirement::NotExists(key.trim().to_string()));
    }
    for (operator, is_not) in [(" notin ", true), (" in ", false)] {
        if let Some((key, values)) = input.split_once(operator) {
            let key = key.trim();
            validate_label_key(key)?;
            let values = values.trim();
            let inner = values
                .strip_prefix('(')
                .and_then(|value| value.strip_suffix(')'))
                .ok_or_else(|| format!("selector '{input}' requires parenthesized values"))?;
            let parsed = inner
                .split(',')
                .map(str::trim)
                .map(|value| {
                    validate_label_value(value)?;
                    Ok(value.to_string())
                })
                .collect::<Result<HashSet<_>, String>>()?;
            if parsed.is_empty() {
                return Err(format!("selector '{input}' has no values"));
            }
            return Ok(if is_not {
                LabelRequirement::NotIn(key.to_string(), parsed)
            } else {
                LabelRequirement::In(key.to_string(), parsed)
            });
        }
    }
    if let Some((key, value)) = input.split_once("!=") {
        let (key, value) = (key.trim(), value.trim());
        validate_label_key(key)?;
        validate_label_value(value)?;
        return Ok(LabelRequirement::NotEq(key.to_string(), value.to_string()));
    }
    let equality = input.split_once("==").or_else(|| input.split_once('='));
    if let Some((key, value)) = equality {
        let (key, value) = (key.trim(), value.trim());
        validate_label_key(key)?;
        validate_label_value(value)?;
        return Ok(LabelRequirement::Eq(key.to_string(), value.to_string()));
    }
    validate_label_key(input)?;
    Ok(LabelRequirement::Exists(input.to_string()))
}

/// Validate the Kubernetes label-key shape: optional DNS prefix plus a
/// 63-character name with alphanumeric endpoints and `-_.` in the middle.
pub fn validate_label_key(key: &str) -> Result<(), String> {
    if key.is_empty() {
        return Err("label key cannot be empty".into());
    }
    let (prefix, name) = key
        .rsplit_once('/')
        .map_or((None, key), |(prefix, name)| (Some(prefix), name));
    if let Some(prefix) = prefix {
        if prefix.len() > 253 || !valid_dns_subdomain(prefix) {
            return Err(format!("invalid label DNS prefix '{prefix}'"));
        }
    }
    validate_label_name(name, false)
        .map_err(|message| format!("invalid label key '{key}': {message}"))
}

pub fn validate_label_value(value: &str) -> Result<(), String> {
    validate_label_name(value, true)
        .map_err(|message| format!("invalid label value '{value}': {message}"))
}

fn validate_label_name(value: &str, allow_empty: bool) -> Result<(), String> {
    if value.is_empty() {
        return allow_empty
            .then_some(())
            .ok_or_else(|| "name cannot be empty".into());
    }
    if value.len() > 63 {
        return Err("must be at most 63 bytes".into());
    }
    let valid_edge = |byte: u8| byte.is_ascii_alphanumeric();
    let bytes = value.as_bytes();
    if !valid_edge(bytes[0]) || !valid_edge(bytes[bytes.len() - 1]) {
        return Err("must begin and end with an alphanumeric character".into());
    }
    if !bytes
        .iter()
        .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
    {
        return Err("may contain only alphanumeric characters, '-', '_' or '.'".into());
    }
    Ok(())
}

fn valid_dns_subdomain(value: &str) -> bool {
    !value.is_empty()
        && value.split('.').all(|part| {
            !part.is_empty()
                && part.len() <= 63
                && part.as_bytes()[0].is_ascii_alphanumeric()
                && part.as_bytes()[part.len() - 1].is_ascii_alphanumeric()
                && part
                    .bytes()
                    .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
        })
}

#[cfg(test)]
mod tests {

    #[test]
    fn a_structural_agent_keeps_only_the_counts_of_its_background_work() {
        let row = structural_agent(&serde_json::json!({
            "background": {"shells": 1, "scheduled": 0, "command": "text"},
        }));
        assert_eq!(
            row,
            serde_json::json!({"background": {"shells": 1, "scheduled": 0}})
        );
    }

    #[test]
    fn a_structural_agent_keeps_only_the_known_parts_of_its_last_input() {
        let agent = |input: serde_json::Value| {
            structural_agent(&serde_json::json!({
                "state": "idle", "last_prompt": "text", "last_input": input,
            }))
        };
        let known = serde_json::json!({
            "tokens": 5, "at": "2026-12-25T01:00:00Z", "cache_ttl_secs": 300,
        });
        let mut newer = known.clone();
        newer["prompt"] = "text".into();
        assert_eq!(
            agent(newer),
            serde_json::json!({"state": "idle", "last_input": known})
        );
        assert!(agent("text".into())["last_input"].is_null());
    }

    /// A host classifies each agent record it sends, inside the record: a
    /// newer record never takes an older record's list (the snapshot's list
    /// stays with the snapshot's record), and one without a list of its own
    /// reads without free text.
    #[tokio::test]
    async fn each_agent_record_carries_its_own_public_fields() {
        async fn public(store: &FleetStore) -> serde_json::Value {
            let mut value = serde_json::to_value(store.snapshot_selected(None).await).unwrap();
            public_remote_agents(&mut value);
            value["hosts"][0]["remote"]["agents"][0].clone()
        }
        let store = FleetStore::new();
        let mut host: FleetHostSnapshot = serde_json::from_value(serde_json::json!({
            "alias": "mini", "local": false, "ssh_target": "mini", "labels": {}, "annotations": {},
            "mode": "observe", "state": "online",
            "capabilities": [FLEET_AGENT_PUBLIC_VIEW_CAPABILITY],
        }))
        .unwrap();
        let record = |pending: &str, response: &str, omit: Option<&[&str]>| -> Agent {
            let mut agent: Agent = serde_json::from_value(serde_json::json!({
                "kind": "claude_code", "agent_session_id": "s1", "pane": "%1", "state": "working",
                "started_at": "2026-12-14T00:00:00Z", "last_activity_at": "2026-12-14T00:00:00Z",
                "state_entered_at": "2026-12-14T00:00:00Z",
                "pending_command": pending, "last_response": response,
            }))
            .unwrap();
            agent.public_omit = omit.map(|fields| fields.iter().map(|f| (*f).to_owned()).collect());
            agent
        };
        let snapshot_record = record(
            "tend msg wait dispatch-x",
            "done",
            Some(&["pending_command"]),
        );
        host.remote = Some(
            serde_json::from_value(serde_json::json!({
                "revision": 1, "observed_at": "2026-12-14T00:00:00Z",
                "agents": [snapshot_record], "panes": [], "sessions": [], "backends": [],
            }))
            .unwrap(),
        );
        store.upsert_host(host).await;
        let transition = |agent: Agent| Transition {
            from: crate::AgentState::Idle,
            to: crate::AgentState::Working,
            agent: std::sync::Arc::new(agent),
        };
        let row = public(&store).await;
        assert!(row.get("pending_command").is_none(), "{row}");
        assert_eq!(row["last_response"], "done");
        assert!(row.get("public_omit").is_none(), "{row}");
        // A newer record that names an external row in another field and
        // came without a list: the snapshot's list does not apply to it.
        store
            .apply_transition(
                "mini",
                2,
                transition(record("cargo test", "see dispatch-x", None)),
            )
            .await;
        let row = public(&store).await;
        assert!(
            row.get("pending_command").is_none() && row.get("last_response").is_none(),
            "{row}"
        );
        assert_eq!(row["state"], "working");
        // A record with its own list: exactly that list applies.
        store
            .apply_transition(
                "mini",
                3,
                transition(record(
                    "cargo test",
                    "see dispatch-x",
                    Some(&["last_response"]),
                )),
            )
            .await;
        let row = public(&store).await;
        assert!(row.get("last_response").is_none(), "{row}");
        assert_eq!(row["pending_command"], "cargo test");
        assert!(row.get("public_omit").is_none(), "{row}");
    }
    use super::*;

    #[test]
    fn owned_tasks_are_accepted_tasks_from_the_last_week() {
        let now = OffsetDateTime::parse(
            "2026-12-02T00:00:00Z",
            &time::format_description::well_known::Rfc3339,
        )
        .unwrap();
        let record =
            |work: &str, stage: &str, updated: &str, task: bool| -> crate::work::WorkRecord {
                let mut value = serde_json::json!({
                    "identity": {"workspace_id": "app", "work_id": work},
                    "metadata": {"stage": stage, "updated_at": updated},
                    "created_at": "2026-11-01T00:00:00Z",
                });
                if task {
                    value["plan"] = serde_json::json!({"checkout": {
                        "mode": "worktree", "selected": "/w", "path": "/w/.tend/t",
                    }});
                }
                serde_json::from_value(value).unwrap()
            };
        let records = [
            record("accepted", "done", "2026-12-01T00:00:00Z", true),
            record("old", "done", "2026-11-20T00:00:00Z", true),
            record("running", "in_progress", "2026-12-01T00:00:00Z", true),
            record("not-a-task", "done", "2026-12-01T00:00:00Z", false),
        ];
        let tasks = accepted_tasks(&records, now);
        assert_eq!(tasks, [crate::work::WorkIdentity::new("app", "accepted")]);
    }

    #[test]
    fn this_machine_has_a_name_without_hostname_variables() {
        // tendd under launchd sees no `$HOSTNAME`, and macOS has no
        // `/etc/hostname`: the operating system still names the machine.
        let name = os_hostname().expect("the OS names this machine");
        assert!(!name.trim().is_empty());
        assert!(local_hostname().is_some());
    }
    use crate::SessionKey;
    use tempfile::tempdir;
    use tokio::io::{AsyncWriteExt, BufReader};

    fn host(alias: &str, local: bool, labels: BTreeMap<String, String>) -> FleetHostSnapshot {
        FleetHostSnapshot {
            alias: alias.into(),
            local,
            ssh_target: alias.into(),
            labels,
            annotations: BTreeMap::new(),
            mode: if local {
                HostAccessMode::Control
            } else {
                HostAccessMode::Observe
            },
            state: FleetHostState::Online,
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

    /// An older relay knows `decision_history` as `{request_id, limit}`: a
    /// request without closures must still be exactly that, and one with
    /// them is only sent to a relay that says it can take it.
    #[test]
    fn decision_history_without_closures_is_the_request_older_relays_know() {
        let plain = serde_json::to_value(RelayRequest::DecisionHistory {
            request_id: "r".into(),
            limit: 5,
            include_closures: false,
            hide_external: false,
        })
        .unwrap();
        assert!(plain.get("include_closures").is_none(), "{plain}");
        let with = serde_json::to_value(RelayRequest::DecisionHistory {
            request_id: "r".into(),
            limit: 5,
            include_closures: true,
            hide_external: false,
        })
        .unwrap();
        assert_eq!(with["include_closures"], true);
        let old: RelayRequest = serde_json::from_value(serde_json::json!({
            "kind": plain["kind"], "request_id": "r", "limit": 5
        }))
        .unwrap();
        assert!(matches!(
            old,
            RelayRequest::DecisionHistory {
                include_closures: false,
                ..
            }
        ));
        assert!(FLEET_CAPABILITIES.contains(&FLEET_DECISION_HISTORY_CLOSURES_CAPABILITY));
    }

    /// The shared list is copied into the controller's own host entry and
    /// into test hellos, none of which hold a decision stream.
    #[test]
    fn decision_events_are_not_a_default_capability() {
        assert!(!FLEET_CAPABILITIES.contains(&FLEET_DECISION_EVENTS_CAPABILITY));
    }

    #[tokio::test]
    async fn content_revisions_stamp_visible_changes_only() {
        let store = FleetStore::new();
        let mut updates = store.subscribe();
        store
            .upsert_host(host("local", true, BTreeMap::new()))
            .await;
        store
            .upsert_host(host("remote", false, BTreeMap::new()))
            .await;
        let first = updates.recv().await.unwrap().content_revision.unwrap();
        let second = updates.recv().await.unwrap().content_revision.unwrap();
        assert!(second > first);

        // The snapshot and its stamps agree, and the host filter narrows both.
        let (all, revisions) = store.snapshot_with_revisions(None, None).await;
        assert_eq!(all.hosts.len(), 2);
        assert_eq!(revisions["local"], first);
        assert_eq!(revisions["remote"], second);
        let only = ["remote".to_string()];
        let (one, revisions) = store.snapshot_with_revisions(None, Some(&only)).await;
        assert_eq!(one.hosts.len(), 1);
        assert_eq!(one.hosts[0].alias, "remote");
        assert_eq!(revisions.len(), 1);

        // Bookkeeping neither publishes nor moves the stamp.
        store
            .mutate_host_silent("remote", |host| host.latency_ms = Some(3))
            .await;
        assert!(updates.try_recv().is_err());
        assert_eq!(
            store.snapshot_with_revisions(None, None).await.1["remote"],
            second
        );

        // A silent state flip is visible, so it is published and stamped.
        store
            .mutate_host_silent("remote", |host| host.state = FleetHostState::Degraded)
            .await;
        let flip = updates.recv().await.unwrap();
        assert_eq!(flip.host, "remote");
        let third = flip.content_revision.unwrap();
        assert!(third > second);

        store.mutate_host("local", |_| {}).await;
        let fourth = updates.recv().await.unwrap().content_revision.unwrap();
        assert!(fourth > third);

        // A mailbox notice reports the current stamp without moving it.
        store.notify_mailbox("local", 9).await;
        let mailbox = updates.recv().await.unwrap();
        assert_eq!(mailbox.mailbox_revision, Some(9));
        assert_eq!(mailbox.content_revision, Some(fourth));

        // A restarted daemon's stamps continue above the old ones (they are
        // seeded with the start time in microseconds).
        tokio::time::sleep(std::time::Duration::from_millis(2)).await;
        let restarted = FleetStore::new();
        restarted
            .upsert_host(host("local", true, BTreeMap::new()))
            .await;
        assert!(restarted.snapshot_with_revisions(None, None).await.1["local"] > fourth);
    }

    #[tokio::test]
    async fn single_host_snapshot_is_scoped_and_owned() {
        let store = FleetStore::new();
        store
            .upsert_host(host("local", true, BTreeMap::new()))
            .await;
        store
            .upsert_host(host("remote", false, BTreeMap::new()))
            .await;
        assert!(store.host_snapshot("missing").await.is_none());
        let mut snapshot = store.host_snapshot("remote").await.unwrap();
        snapshot.alias = "edited".into();
        assert_eq!(store.host_snapshot("remote").await.unwrap().alias, "remote");
        assert_eq!(store.snapshot().await.hosts.len(), 2);
    }

    #[test]
    fn node_id_is_stable_and_owner_scoped() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("tend/host-id");
        let first = load_or_create_node_id(&path).unwrap();
        let second = load_or_create_node_id(&path).unwrap();
        assert_eq!(first, second);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                std::fs::metadata(path).unwrap().permissions().mode() & 0o777,
                0o600
            );
        }
    }

    #[test]
    fn selector_supports_kubernetes_operators() {
        let labels = BTreeMap::from([
            ("environment".into(), "production".into()),
            ("tier".into(), "worker".into()),
            ("accelerator".into(), "gpu".into()),
        ]);
        assert!("environment=production,tier in (worker,api),accelerator"
            .parse::<LabelSelector>()
            .unwrap()
            .matches(&labels));
        assert!("environment!=qa,!draining,tier notin (frontend)"
            .parse::<LabelSelector>()
            .unwrap()
            .matches(&labels));
        assert!(!"environment=qa"
            .parse::<LabelSelector>()
            .unwrap()
            .matches(&labels));
    }

    #[test]
    fn selector_rejects_invalid_keys_and_parentheses() {
        assert!("UPPER/key=value".parse::<LabelSelector>().is_err());
        assert!("tier in worker".parse::<LabelSelector>().is_err());
        assert!("tier in (worker,api".parse::<LabelSelector>().is_err());
        assert!("a,,b".parse::<LabelSelector>().is_err());
    }

    #[tokio::test]
    async fn bounded_line_rejects_an_unterminated_oversized_frame() {
        let (mut writer, reader) = tokio::io::duplex(64);
        let sender = tokio::spawn(async move {
            writer.write_all(b"123456789").await.unwrap();
            writer.shutdown().await.unwrap();
        });
        let mut reader = BufReader::new(reader);
        let mut line = String::new();
        let error = read_bounded_line(&mut reader, &mut line, 8)
            .await
            .unwrap_err();
        assert!(error.to_string().contains("exceeds 8 bytes"));
        sender.await.unwrap();
    }

    /// Polls a resumable read until it waits for more input, then drops it.
    async fn cancel_read<R: AsyncBufRead + Unpin>(reader: &mut R, bytes: &mut Vec<u8>) {
        let mut line = String::new();
        let read = read_bounded_line_resumable(reader, bytes, &mut line, 8);
        assert!(tokio::time::timeout(Duration::from_millis(5), read)
            .await
            .is_err());
        assert!(line.is_empty());
    }

    #[tokio::test]
    async fn resumable_line_keeps_a_fragment_across_cancelled_reads() {
        let (mut writer, reader) = tokio::io::duplex(64);
        let mut reader = BufReader::new(reader);
        let mut bytes = Vec::new();
        // The cuts also split the two bytes of `é`.
        writer.write_all(b"ab\xc3").await.unwrap();
        cancel_read(&mut reader, &mut bytes).await;
        assert_eq!(bytes, b"ab\xc3");
        writer.write_all(b"\xa9c").await.unwrap();
        cancel_read(&mut reader, &mut bytes).await;
        writer.write_all(b"d\nnext\n").await.unwrap();

        let mut line = String::new();
        for expected in ["abécd\n", "next\n"] {
            let read = read_bounded_line_resumable(&mut reader, &mut bytes, &mut line, 8)
                .await
                .unwrap();
            assert_eq!((read, line.as_str()), (expected.len(), expected));
            assert!(bytes.is_empty());
        }
    }

    #[tokio::test]
    async fn resumable_line_counts_earlier_fragments_against_the_limit() {
        let (mut writer, reader) = tokio::io::duplex(64);
        let mut reader = BufReader::new(reader);
        let mut bytes = Vec::new();
        writer.write_all(b"12345").await.unwrap();
        cancel_read(&mut reader, &mut bytes).await;
        writer.write_all(b"678\n").await.unwrap();
        let error = read_bounded_line_resumable(&mut reader, &mut bytes, &mut String::new(), 8)
            .await
            .unwrap_err();
        assert!(error.to_string().contains("exceeds 8 bytes"));
        assert_eq!(bytes, b"12345");
    }

    #[tokio::test]
    async fn bounded_drain_discards_excess_but_reaches_eof() {
        let (mut writer, mut reader) = tokio::io::duplex(64);
        let sender = tokio::spawn(async move {
            writer.write_all(b"abcdefgh").await.unwrap();
            writer.shutdown().await.unwrap();
        });
        assert_eq!(drain_bounded(&mut reader, 4).await.unwrap(), b"abcd");
        sender.await.unwrap();
    }

    #[test]
    fn terminal_sanitizer_removes_csi_osc_and_c0_controls() {
        assert_eq!(
            sanitize_terminal_text("ok\u{1b}[31mred\u{1b}[0m\u{1b}]0;bad\u{7}\u{0}done"),
            "okreddone"
        );
    }

    #[test]
    fn raw_capture_is_bounded_encoded_and_kept_separate_from_safe_text() {
        let raw = "ok\u{1b}[31mred\u{1b}[0m\r\n";
        let result = FleetCommandResult::capture_with_raw(Some(raw.into()));
        assert_eq!(result.capture.as_deref(), Some("okred\n"));
        assert_eq!(
            BASE64_STANDARD
                .decode(result.capture_raw_base64.unwrap())
                .unwrap(),
            raw.as_bytes()
        );
        assert!(sanitize_raw_capture_base64("not-base64".into()).is_none());
    }

    #[test]
    fn merged_fleet_mailboxes_keep_newer_human_requests_before_limiting() {
        let endpoint = serde_json::json!({"agent_kind":"codex","agent_session_id":"agent",
            "pane":"%1","room":{"host":"rmux","window_id":"@1"},"state":"idle"});
        let template: CollaborationRequest = serde_json::from_value(serde_json::json!({
            "id":"base","from":endpoint,"to":endpoint,"kind":"question",
            "work_mode":"read_only","body":"full instructions","expects_reply":true,
            "status":"queued","created_at":"2026-10-29T00:00:00Z"
        }))
        .unwrap();
        let mut incoming: Vec<_> = (0..FLEET_MAILBOX_REQUEST_LIMIT)
            .map(|index| {
                let mut row = template.clone();
                row.id = format!("agent-{index:02}");
                row.created_at += time::Duration::seconds(i64::try_from(index).unwrap());
                row
            })
            .collect();
        let mut human = template;
        human.id = "new-human-request".into();
        human.to.console = true;
        human.created_at += time::Duration::hours(1);
        incoming.push(human.clone());
        let result = FleetCommandResult::collaboration_mailbox(incoming, Vec::new());
        assert_eq!(
            result.collaboration_incoming.len(),
            FLEET_MAILBOX_REQUEST_LIMIT
        );
        assert_eq!(result.collaboration_incoming[0], human);
        assert!(result
            .collaboration_incoming
            .iter()
            .all(|r| r.id != "agent-00"));
    }

    /// `force` is additive: an older relay frame decodes as ungated, and an
    /// ungated request is encoded exactly as before.
    #[test]
    fn send_prompt_force_is_additive_on_the_wire() {
        let pane = PaneKey {
            window: WindowKey {
                session: SessionKey {
                    endpoint: crate::BackendEndpoint {
                        host: HostKind::Tmux,
                        socket: "default".into(),
                    },
                    session_id: "$1".into(),
                },
                window_id: "@1".into(),
            },
            pane_id: "%1".into(),
        };
        let legacy = RelayRequest::SendPrompt {
            request_id: "r".into(),
            pane: pane.clone(),
            text: "hi".into(),
            submit: true,
            origin: None,
            force: None,
        };
        let encoded = serde_json::to_value(&legacy).unwrap();
        assert!(encoded.get("force").is_none());
        let decoded: RelayRequest = serde_json::from_value(encoded).unwrap();
        assert!(matches!(
            decoded,
            RelayRequest::SendPrompt { force: None, .. }
        ));
        let gated = RelayRequest::SendPrompt {
            request_id: "r".into(),
            pane,
            text: "hi".into(),
            submit: true,
            origin: None,
            force: Some(false),
        };
        assert_eq!(serde_json::to_value(&gated).unwrap()["force"], false);
        assert!(FLEET_CAPABILITIES.contains(&FLEET_SEND_PROMPT_GATE_CAPABILITY));
    }

    #[test]
    fn collaboration_relay_requests_round_trip_with_exact_pane_identity() {
        let pane = PaneKey {
            window: WindowKey {
                session: SessionKey {
                    endpoint: crate::BackendEndpoint {
                        host: HostKind::Tmux,
                        socket: "remote-default".into(),
                    },
                    session_id: "$7".into(),
                },
                window_id: "@8".into(),
            },
            pane_id: "%9".into(),
        };
        let request = RelayRequest::CollaborationSend {
            request_id: "relay-1".into(),
            pane: pane.clone(),
            request: Box::new(NewRequest {
                fyi: false,
                allow_path_overlap: false,
                decision: None,
                user_authorized: false,
                task_contract: None,
                supersedes_request_id: None,
                dispatch_id: None,
                source_node_id: None,
                delegation_parent: None,
                human_action: None,
                initiator: None,
                kind: crate::collaboration::RequestKind::Review,
                body: "review this change".into(),
                expects_reply: true,
                notify: None,
                work_mode: crate::collaboration::WorkMode::ReadOnly,
                thread_id: None,
                parent_request_id: None,
                workspace_id: None,
                work_id: None,
                run_id: None,
                paths: Vec::new(),
                artifacts: Vec::new(),
                links: Vec::new(),
                withdraw_reply_wakes: Vec::new(),
                recipient_slot: None,
                external_expires_at: None,
            }),
            session: None,
        };
        let encoded = serde_json::to_string(&request).unwrap();
        assert!(
            serde_json::from_str::<serde_json::Value>(&encoded).unwrap()["session"].is_null(),
            "an unpinned send is the frame an older relay knows"
        );
        let decoded: RelayRequest = serde_json::from_str(&encoded).unwrap();
        assert_eq!(decoded.request_id(), "relay-1");
        match decoded {
            RelayRequest::CollaborationSend {
                pane: decoded_pane,
                request,
                ..
            } => {
                assert_eq!(decoded_pane, pane);
                assert_eq!(request.kind, crate::collaboration::RequestKind::Review);
                assert_eq!(request.body, "review this change");
            }
            _ => panic!("wrong relay request variant"),
        }

        let get = RelayRequest::CollaborationGet {
            request_id: "relay-2".into(),
            pane: pane.clone(),
            collaboration_request_id: "collab-42".into(),
            peek: false,
            device: false,
        };
        let encoded = serde_json::to_string(&get).unwrap();
        assert!(encoded.contains("\"kind\":\"collaboration_get\""));
        let decoded: RelayRequest = serde_json::from_str(&encoded).unwrap();
        assert_eq!(decoded.request_id(), "relay-2");
        match decoded {
            RelayRequest::CollaborationGet {
                pane: decoded_pane,
                collaboration_request_id,
                ..
            } => {
                assert_eq!(decoded_pane, pane);
                assert_eq!(collaboration_request_id, "collab-42");
            }
            _ => panic!("wrong relay request variant"),
        }
    }

    #[tokio::test]
    async fn fleet_store_keeps_local_first_and_applies_selectors() {
        let store = FleetStore::new();
        store
            .upsert_host(host(
                "alpha",
                false,
                BTreeMap::from([("environment".into(), "production".into())]),
            ))
            .await;
        store
            .upsert_host(host(
                LOCAL_HOST_ALIAS,
                true,
                BTreeMap::from([("tend.io/local".into(), "true".into())]),
            ))
            .await;
        let all = store.snapshot().await;
        assert_eq!(all.hosts[0].alias, LOCAL_HOST_ALIAS);
        let selector = "tend.io/local=true".parse::<LabelSelector>().unwrap();
        let selected = store.snapshot_selected(Some(&selector)).await;
        assert_eq!(selected.hosts.len(), 1);
        assert!(selected.hosts[0].local);
    }

    #[test]
    fn work_command_relay_frames_round_trip_and_stay_additive() {
        let request = RelayRequest::WorkCommand {
            request_id: "relay-3".into(),
            args: ["work", "pipeline", "set", "--from-json", "-"]
                .iter()
                .map(ToString::to_string)
                .collect(),
            stdin: Some("{\"name\":\"solo\"}".into()),
        };
        let encoded = serde_json::to_string(&request).unwrap();
        assert!(encoded.contains("\"kind\":\"work_command\""));
        let decoded: RelayRequest = serde_json::from_str(&encoded).unwrap();
        assert_eq!(decoded.request_id(), "relay-3");
        match decoded {
            RelayRequest::WorkCommand { args, stdin, .. } => {
                assert_eq!(args[1], "pipeline");
                assert_eq!(stdin.as_deref(), Some("{\"name\":\"solo\"}"));
            }
            _ => panic!("wrong relay request variant"),
        }

        let operation: FleetOperation =
            serde_json::from_str(r#"{"kind":"work_command","args":["work","options","--json"]}"#)
                .unwrap();
        match operation {
            FleetOperation::WorkCommand { args, stdin } => {
                assert_eq!(args, ["work", "options", "--json"]);
                assert_eq!(stdin, None);
            }
            _ => panic!("wrong fleet operation variant"),
        }

        let output = WorkCommandOutput {
            exit_code: 2,
            stdout: "{}".into(),
            stderr: "warn\n".into(),
        };
        let result = FleetCommandResult::command(output.clone());
        let encoded = serde_json::to_value(&result).unwrap();
        assert_eq!(encoded["accepted"], true);
        assert_eq!(encoded["command_exit_code"], 2);
        assert_eq!(encoded["command_stdout"], "{}");
        assert_eq!(encoded["command_stderr"], "warn\n");
        let decoded: FleetCommandResult = serde_json::from_value(encoded).unwrap();
        assert_eq!(decoded.command_output(), Some(output));

        // A relay that predates the operation answers without the fields, and
        // replies for other operations never carry them.
        let legacy: FleetCommandResult =
            serde_json::from_str(r#"{"accepted":true,"message":"pong"}"#).unwrap();
        assert_eq!(legacy.command_output(), None);
        assert!(
            !serde_json::to_string(&FleetCommandResult::accepted("pong"))
                .unwrap()
                .contains("command_")
        );
        assert!(FLEET_CAPABILITIES.contains(&FLEET_WORK_COMMAND_CAPABILITY));
    }
}

#[cfg(test)]
mod fleet_key_tests {
    use super::*;
    use crate::SessionKey;

    #[test]
    fn send_keys_takes_only_the_listed_keys() {
        let operation: FleetOperation = serde_json::from_value(serde_json::json!({
            "kind": "send_keys",
            "pane": serde_json::to_value(PaneKey {
                window: WindowKey {
                    session: SessionKey {
                        endpoint: crate::BackendEndpoint {
                            host: HostKind::Tmux,
                            socket: "default".into(),
                        },
                        session_id: "$1".into(),
                    },
                    window_id: "@1".into(),
                },
                pane_id: "%1".into(),
            })
            .unwrap(),
            "keys": ["down", "down", "enter"],
        }))
        .unwrap();
        match operation {
            FleetOperation::SendKeys { keys, .. } => {
                assert_eq!(keys, vec![FleetKey::Down, FleetKey::Down, FleetKey::Enter]);
            }
            other => panic!("unexpected {other:?}"),
        }
        assert!(serde_json::from_value::<FleetKey>(serde_json::json!("rm -rf")).is_err());
        assert_eq!(
            serde_json::from_value::<FleetKey>(serde_json::json!("space")).unwrap(),
            FleetKey::Space
        );
        assert_eq!(FleetKey::Space.bytes(), " ");
        let inventory: FleetOperation =
            serde_json::from_value(serde_json::json!({"kind": "worktree_inventory"})).unwrap();
        assert!(matches!(inventory, FleetOperation::WorktreeInventory));
        let request = RelayRequest::WorktreeInventory {
            request_id: "r1".into(),
        };
        let wire = serde_json::to_string(&request).unwrap();
        let back: RelayRequest = serde_json::from_str(&wire).unwrap();
        assert_eq!(back.request_id(), "r1");
        let change: FleetOperation = serde_json::from_value(serde_json::json!({
            "kind": "worktree_change",
            "change": {"op_id": "op", "action": "set_aside",
                       "items": [{"id": "r", "generation": 2, "head": "abc", "branch": null}],
                       "expected_node": "n"}
        }))
        .unwrap();
        let FleetOperation::WorktreeChange { change } = change else {
            panic!("not a worktree change");
        };
        assert_eq!(change.items[0].generation, 2);
        let request = RelayRequest::WorktreeChange {
            request_id: "r2".into(),
            change,
        };
        let wire = serde_json::to_string(&request).unwrap();
        let back: RelayRequest = serde_json::from_str(&wire).unwrap();
        assert_eq!(back.request_id(), "r2");
        // A reply without the field (an older relay) still reads.
        let result: FleetCommandResult =
            serde_json::from_value(serde_json::json!({"accepted": true})).unwrap();
        assert!(result.worktrees.is_none());
        assert!(result.worktree_changes.is_none());
        assert!(result.servers.is_none());
        let servers: FleetOperation =
            serde_json::from_value(serde_json::json!({"kind": "server_inventory"})).unwrap();
        assert!(matches!(servers, FleetOperation::ServerInventory));
        let request = RelayRequest::ServerInventory {
            request_id: "r3".into(),
        };
        let back: RelayRequest =
            serde_json::from_str(&serde_json::to_string(&request).unwrap()).unwrap();
        assert_eq!(back.request_id(), "r3");
        assert_eq!(FleetKey::Up.bytes(), "\u{1b}[A");
        assert_eq!(FleetKey::Enter.bytes(), "\r");
    }
}

#[cfg(test)]
mod decision_queue_validator_tests {
    use super::*;
    use crate::decision_queue::{assemble_queue, queue_token};

    #[test]
    fn an_unchanged_queue_is_answered_with_its_token_only() {
        let queue = assemble_queue(&[], &[], Vec::new(), 100);
        let full = FleetCommandResult::decision_queue_since(queue.clone(), None);
        let token = full.decision_queue_token.clone().expect("a token");
        assert!(full.decision_queue.is_some() && !full.decision_queue_unchanged);

        let again = FleetCommandResult::decision_queue_since(queue.clone(), Some(&token));
        assert!(again.accepted && again.decision_queue_unchanged);
        assert!(
            again.decision_queue.is_none(),
            "an unchanged queue is not resent"
        );
        assert_eq!(again.decision_queue_token.as_deref(), Some(token.as_str()));
        let wire = serde_json::to_string(&again).unwrap();
        assert!(wire.len() < 200, "an unchanged reply stays tiny: {wire}");

        let mut changed = queue;
        changed.unavailable.push("reviews".into());
        let fresh = FleetCommandResult::decision_queue_since(changed.clone(), Some(&token));
        assert!(!fresh.decision_queue_unchanged && fresh.decision_queue.is_some());
        assert_ne!(fresh.decision_queue_token, Some(token));
        assert_eq!(fresh.decision_queue_token, queue_token(&changed));
    }

    #[test]
    fn decision_queue_requests_stay_readable_both_ways() {
        // An older controller sends no token; an older relay reads a new
        // request and ignores the token (and sends the whole queue).
        let old: RelayRequest = serde_json::from_value(serde_json::json!({
            "kind": "decision_queue", "request_id": "r1", "limit": 100,
        }))
        .unwrap();
        assert!(matches!(
            old,
            RelayRequest::DecisionQueue {
                if_unchanged: None,
                limit: 100,
                ..
            }
        ));
        let new = RelayRequest::DecisionQueue {
            request_id: "r2".into(),
            limit: 100,
            if_unchanged: Some("dq1:abc".into()),
            external: crate::collaboration::ExternalCards::Include,
        };
        let value = serde_json::to_value(&new).unwrap();
        assert_eq!(value["if_unchanged"], "dq1:abc");
        let plain = serde_json::to_value(RelayRequest::DecisionQueue {
            request_id: "r3".into(),
            limit: 100,
            if_unchanged: None,
            external: crate::collaboration::ExternalCards::Include,
        })
        .unwrap();
        assert!(plain.get("if_unchanged").is_none());
        assert!(plain.get("external").is_none(), "{plain}");
        let hidden = serde_json::to_value(RelayRequest::DecisionQueue {
            request_id: "r4".into(),
            limit: 100,
            if_unchanged: None,
            external: crate::collaboration::ExternalCards::Hide,
        })
        .unwrap();
        assert_eq!(hidden["external"], "hide");
        // An older relay's own type has no `external`; ours reads a request
        // without it as the whole queue.
        let old: RelayRequest = serde_json::from_value(serde_json::json!({
            "kind": "decision_queue", "request_id": "r5", "limit": 100
        }))
        .unwrap();
        assert!(matches!(
            old,
            RelayRequest::DecisionQueue {
                external: crate::collaboration::ExternalCards::Include,
                ..
            }
        ));
        assert!(FLEET_CAPABILITIES.contains(&FLEET_DECISION_EXTERNAL_FILTER_CAPABILITY));
        // The operator's ordinary read is its own word on the wire, and its
        // own capability.
        let ordinary = serde_json::to_value(RelayRequest::DecisionQueue {
            request_id: "r6".into(),
            limit: 100,
            if_unchanged: None,
            external: crate::collaboration::ExternalCards::Ordinary,
        })
        .unwrap();
        assert_eq!(ordinary["external"], "ordinary");
        assert!(FLEET_CAPABILITIES.contains(&FLEET_DECISION_ORDINARY_CAPABILITY));
    }
}

#[cfg(test)]
mod decision_batch_tests {
    use super::*;
    use crate::collaboration::ExternalCards::{self, Hide, Include, Only, Ordinary};
    use serde_json::json;

    fn read(request_id: &str, external: ExternalCards) -> DecisionQueueBatchRead {
        DecisionQueueBatchRead {
            request_id: request_id.into(),
            limit: 100,
            external,
            if_unchanged: None,
        }
    }

    #[test]
    fn a_batch_request_round_trips_with_its_optional_tokens() {
        assert!(FLEET_CAPABILITIES.contains(&FLEET_DECISION_BATCH_CAPABILITY));
        let wire = json!({
            "kind": "decision_queues",
            "request_id": "r1",
            "reads": [
                {"request_id": "r1", "limit": 100, "external": "ordinary"},
                {"request_id": "r2", "limit": 100, "external": "only", "if_unchanged": "dq1:abc"},
            ],
        });
        let request: RelayRequest = serde_json::from_value(wire.clone()).unwrap();
        assert_eq!(request.request_id(), "r1");
        assert_eq!(serde_json::to_value(&request).unwrap(), wire);
        let RelayRequest::DecisionQueues { request_id, reads } = request else {
            panic!("a batch request");
        };
        assert_eq!(reads[0].if_unchanged, None);
        assert_eq!(reads[1].if_unchanged.as_deref(), Some("dq1:abc"));
        validate_decision_batch(&request_id, &reads).unwrap();

        // A read that names no filter is refused, not read as `include`.
        serde_json::from_value::<DecisionQueueBatchRead>(json!({"request_id": "r1", "limit": 100}))
            .unwrap_err();
    }

    #[test]
    fn a_batch_reply_keeps_each_reads_own_outcome() {
        let frame = RelayFrame::DecisionQueues {
            results: vec![
                DecisionQueueBatchResult {
                    request_id: "r1".into(),
                    external: Hide,
                    result: Ok(Box::new(FleetCommandResult::decision_queue_unchanged(
                        "dq1:abc".into(),
                    ))),
                },
                DecisionQueueBatchResult {
                    request_id: "r2".into(),
                    external: Only,
                    result: Err("store busy".into()),
                },
            ],
        };
        let wire = serde_json::to_value(&frame).unwrap();
        assert_eq!(wire["kind"], "decision_queues");
        assert_eq!(
            wire["results"][0]["result"]["Ok"]["decision_queue_token"],
            "dq1:abc"
        );
        assert_eq!(
            wire["results"][1],
            json!({"request_id": "r2", "external": "only", "result": {"Err": "store busy"}})
        );
        let RelayFrame::DecisionQueues { results } = serde_json::from_value(wire).unwrap() else {
            panic!("a batch reply");
        };
        assert_eq!(results[0].request_id, "r1");
        assert_eq!(results[0].external, Hide);
        assert!(results[0].result.as_ref().unwrap().decision_queue_unchanged);
        assert_eq!(results[1].request_id, "r2");
        assert_eq!(results[1].external, Only);
        assert_eq!(results[1].result.as_ref().unwrap_err(), "store busy");
    }

    #[test]
    fn a_batch_is_two_or_three_distinct_filtered_reads_under_the_first_id() {
        let three = [read("r1", Hide), read("r2", Ordinary), read("r3", Only)];
        validate_decision_batch("r1", &three[..2]).unwrap();
        validate_decision_batch("r1", &three).unwrap();

        let mut other_limit = three.clone();
        other_limit[2].limit = 50;
        let four = [three.as_slice(), &[read("r4", Hide)]].concat();
        for (request_id, reads, why) in [
            ("r1", vec![], "2 or 3 reads"),
            ("r1", three[..1].to_vec(), "2 or 3 reads"),
            ("r1", four, "2 or 3 reads"),
            ("r2", three.to_vec(), "first read's request id"),
            ("", vec![read("", Hide), read("r2", Only)], "empty"),
            ("r1", vec![read("r1", Hide), read("", Only)], "empty"),
            ("r1", vec![read("r1", Hide), read("r1", Only)], "unique"),
            ("r1", vec![read("r1", Hide), read("r2", Hide)], "distinct"),
            ("a", vec![read("a", Include), read("b", Hide)], "include"),
            ("a", vec![read("a", Hide), read("b", Include)], "include"),
            ("r1", other_limit.to_vec(), "one limit"),
        ] {
            let error = validate_decision_batch(request_id, &reads).unwrap_err();
            assert!(error.contains(why), "{why}: {error}");
        }
    }
}
